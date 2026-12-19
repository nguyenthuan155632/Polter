//! Upload destinations, collision-free naming, probed-folder leases and streaming writes.

use crate::error::TransferError;
use crate::paths::{
    self, climbs_out, id_is_wellformed, is_writable, lstat_kind, resolve_canonical_path,
    safe_rel_path, tame_filename, unescape_percent, FileKind,
};
use std::collections::HashMap;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

/// Most remembered top-level directory reservations.
pub const FOLDER_HOLD_LIMIT: usize = 4096;
/// Lifetime of an unused directory reservation, in seconds.
pub const FOLDER_HOLD_LIFE: f64 = 60.0 * 60.0;
/// Most remembered probed folders.
pub const SEEN_FOLDER_LIMIT: usize = 64;
/// Lifetime of a probed folder without active uploads, in seconds.
pub const SEEN_FOLDER_LIFE: f64 = 15.0 * 60.0;
/// Age after which files in the clipboard staging folder are deleted, in seconds.
pub const CLIPBOARD_FILE_LIFE: f64 = 24.0 * 60.0 * 60.0;
/// Longest accepted destination folder path, in UTF-8 bytes.
pub const MAX_DESTINATION_PATH_BYTES: usize = 2048;
/// Writes are batched up to this many bytes.
pub const UPLOAD_WRITE_THRESHOLD: usize = 65536;

#[derive(Clone)]
struct FolderHold {
    resolved: String,
    touched_at: f64,
}

#[derive(Clone)]
struct SeenFolder {
    good_until: f64,
    lease_count: i64,
}

#[derive(Default)]
struct Ledger {
    folder_holds: HashMap<String, FolderHold>,
    seen_folders: HashMap<String, SeenFolder>,
}

/// Seconds on a wall clock; only differences matter.
pub type Clock = fn() -> f64;

fn wall_clock() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// File-system side of transfers: upload targets, folder allowlist, clipboard staging.
/// Cheap to clone; clones share state. Safe to use from any thread.
#[derive(Clone)]
pub struct PlatformTransfer {
    cache: Arc<Mutex<Ledger>>,
    clipboard_dir: PathBuf,
    clock: Clock,
}

impl Default for PlatformTransfer {
    fn default() -> Self {
        Self::new()
    }
}

/// Name of the clipboard staging folder inside the temporary directory.
pub fn clipboard_dir_name() -> String {
    format!("{}Clipboard", polter_brand::APP_NAME)
}

/// One upload request, as the upload route receives it.
#[derive(Clone, Debug)]
pub struct UploadRequest<'a> {
    /// `X-Filename` (percent-encoded name).
    pub filename: &'a str,
    /// Lower-cased `X-Destination`: `downloads`, `desktop`, `clipboard` or `folder`.
    pub destination: &'a str,
    /// `X-Relative-Path` (percent-encoded), if any.
    pub relative_path: Option<&'a str>,
    /// `X-Transfer-Id`, if any.
    pub transfer_id: Option<&'a str>,
    /// Whether `X-Entry-Type` is `directory`.
    pub is_directory: bool,
    /// `X-Destination-Path` (percent-encoded) for the `folder` destination.
    pub destination_path: Option<&'a str>,
    /// Folder to use instead of the destination's folder.
    pub base_directory_override: Option<&'a Path>,
    /// Whether a `folder` destination takes a lease that keeps the folder allowed.
    pub lease_folder: bool,
}

impl<'a> UploadRequest<'a> {
    /// A file upload of `filename` to `destination` with every option unset.
    pub fn new(filename: &'a str, destination: &'a str) -> Self {
        Self {
            filename,
            destination,
            relative_path: None,
            transfer_id: None,
            is_directory: false,
            destination_path: None,
            base_directory_override: None,
            lease_folder: true,
        }
    }
}

/// Where an upload goes: the created file (or directory) and its stored relative path.
#[derive(Debug)]
pub struct UploadTarget {
    /// Path of the created file or directory.
    pub path: PathBuf,
    /// Exclusive write handle; `None` for directory entries.
    pub file: Option<File>,
    /// Path relative to the destination folder, as reported to the viewer.
    pub relative_path: String,
    /// Lease on a probed folder, held until the upload finishes.
    pub lease: Option<FolderLease>,
}

/// Keeps a probed folder allowed while an upload into it runs. Released once, on
/// [`FolderLease::release`] or drop.
pub struct FolderLease {
    cache: Arc<Mutex<Ledger>>,
    canonical: String,
    released: AtomicBool,
    clock: Clock,
}

impl std::fmt::Debug for FolderLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FolderLease")
            .field("folder", &self.canonical)
            .finish()
    }
}

impl FolderLease {
    /// Releases the lease; later calls do nothing.
    pub fn release(&self) {
        if self.released.swap(true, Ordering::SeqCst) {
            return;
        }
        let done_at = (self.clock)();
        let mut state = lock(&self.cache);
        if let Some(entry) = state.seen_folders.get_mut(&self.canonical) {
            entry.lease_count = (entry.lease_count - 1).max(0);
            entry.good_until = done_at + SEEN_FOLDER_LIFE;
        }
    }
}

impl Drop for FolderLease {
    fn drop(&mut self) {
        self.release();
    }
}

/// A staged clipboard file resolved inside the clipboard folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PastedFile {
    /// Absolute path of the file or directory.
    pub path: PathBuf,
    /// Whether the leaf is a regular file (otherwise a directory).
    pub is_plain_file: bool,
}

fn lock(cache: &Mutex<Ledger>) -> MutexGuard<'_, Ledger> {
    cache.lock().unwrap_or_else(|e| e.into_inner())
}

fn invalid_folder() -> TransferError {
    TransferError::new("The destination folder is not valid.", 400)
}

impl PlatformTransfer {
    /// Creates the transfer state with the default clipboard staging folder.
    pub fn new() -> Self {
        Self::with_clipboard_dir(paths::scratch_folder().join(clipboard_dir_name()))
    }

    /// Creates the transfer state with a custom clipboard staging folder.
    pub fn with_clipboard_dir(dir: PathBuf) -> Self {
        Self {
            cache: Arc::new(Mutex::new(Ledger::default())),
            clipboard_dir: dir,
            clock: wall_clock,
        }
    }

    /// Replaces the clock (seconds) used for reservation and allowlist expiry.
    pub fn set_clock(&mut self, clock: Clock) {
        self.clock = clock;
    }

    /// Folder where clipboard uploads are staged.
    pub fn clipboard_dir(&self) -> &Path {
        &self.clipboard_dir
    }

    /// Registers a directory returned by a recent drop-target probe; returns its canonical path.
    pub fn note_probe_folder(&self, given_path: &str) -> Option<String> {
        if given_path.is_empty() || !given_path.starts_with('/') || climbs_out(given_path) {
            return None;
        }
        if lstat_kind(Path::new(given_path)) != Some(FileKind::Dir) {
            return None;
        }
        let canonical = resolve_canonical_path(given_path);
        if lstat_kind(Path::new(&canonical)) != Some(FileKind::Dir)
            || !is_writable(Path::new(&canonical))
        {
            return None;
        }
        let now = (self.clock)();
        let expiry = now + SEEN_FOLDER_LIFE;
        let mut state = lock(&self.cache);
        if state.seen_folders.len() >= SEEN_FOLDER_LIMIT {
            state
                .seen_folders
                .retain(|_, v| !(v.lease_count == 0 && v.good_until <= now));
        }
        while state.seen_folders.len() >= SEEN_FOLDER_LIMIT {
            let oldest = state
                .seen_folders
                .iter()
                .filter(|(_, v)| v.lease_count == 0 && v.good_until < f64::INFINITY)
                .min_by(|a, b| a.1.good_until.total_cmp(&b.1.good_until))
                .map(|(k, _)| k.clone());
            let Some(key) = oldest else { break };
            state.seen_folders.remove(&key);
        }
        let entry = state
            .seen_folders
            .entry(canonical.clone())
            .or_insert(SeenFolder {
                good_until: expiry,
                lease_count: 0,
            });
        entry.good_until = expiry;
        Some(canonical)
    }

    /// Validates a `folder` destination: a real, writable directory on the live probe allowlist.
    pub fn check_folder_dest(
        &self,
        given_path: &str,
        decode: bool,
    ) -> Result<PathBuf, TransferError> {
        self.vet_folder_dest(given_path, decode, false)
            .map(|(path, _)| path)
    }

    fn vet_folder_dest(
        &self,
        given_path: &str,
        decode: bool,
        obtain_lease: bool,
    ) -> Result<(PathBuf, Option<FolderLease>), TransferError> {
        let decoded = if decode {
            unescape_percent(given_path).ok_or_else(invalid_folder)?
        } else {
            given_path.to_string()
        };
        if decoded.is_empty()
            || decoded.len() > MAX_DESTINATION_PATH_BYTES
            || !decoded.starts_with('/')
            || decoded.contains('\\')
            || climbs_out(&decoded)
            || !decoded.bytes().all(|b| b >= 0x20 && b != 0x7F)
        {
            return Err(invalid_folder());
        }
        let trimmed = if decoded.ends_with('/') && decoded.chars().count() > 1 {
            &decoded[..decoded.len() - 1]
        } else {
            decoded.as_str()
        };
        // Reject symlinks directly at the requested path.
        if lstat_kind(Path::new(trimmed)) != Some(FileKind::Dir) {
            return Err(invalid_folder());
        }
        let canonical = resolve_canonical_path(trimmed);
        if lstat_kind(Path::new(&canonical)) != Some(FileKind::Dir)
            || !is_writable(Path::new(&canonical))
        {
            return Err(TransferError::new(
                "No write access to the destination folder.",
                403,
            ));
        }

        let now = (self.clock)();
        let was_seen = {
            let mut state = lock(&self.cache);
            match state.seen_folders.get_mut(&canonical) {
                Some(entry) if entry.lease_count > 0 || entry.good_until > now => {
                    entry.good_until = now + SEEN_FOLDER_LIFE;
                    if obtain_lease {
                        entry.lease_count += 1;
                    }
                    true
                }
                _ => false,
            }
        };
        if !was_seen {
            return Err(TransferError::new(
                "Files cannot be saved to that folder.",
                403,
            ));
        }
        let path = PathBuf::from(&canonical);
        if !obtain_lease {
            return Ok((path, None));
        }
        let lease = FolderLease {
            cache: self.cache.clone(),
            canonical,
            released: AtomicBool::new(false),
            clock: self.clock,
        };
        Ok((path, Some(lease)))
    }

    /// Resolves staged clipboard file names (relative to the staging folder), skipping unsafe
    /// or missing ones and symlinks. Fails with 400 when none are valid.
    pub fn pasted_files(&self, filenames: &[String]) -> Result<Vec<PastedFile>, TransferError> {
        let dir = &self.clipboard_dir;
        let none_valid = || TransferError::new("None of the clipboard files are usable.", 400);
        if lstat_kind(dir) != Some(FileKind::Dir) {
            return Err(none_valid());
        }
        let mut items = Vec::new();
        for raw in filenames {
            let Some(segments) = safe_rel_path(raw, false) else {
                continue;
            };
            let mut cur = dir.clone();
            let mut valid = true;
            let mut leaf_plain_file = false;
            for (idx, seg) in segments.iter().enumerate() {
                cur.push(seg);
                let mode = match lstat_kind(&cur) {
                    Some(m) if m != FileKind::Symlink => m,
                    _ => {
                        valid = false;
                        break;
                    }
                };
                if idx + 1 < segments.len() {
                    if mode != FileKind::Dir {
                        valid = false;
                        break;
                    }
                } else if mode == FileKind::File {
                    leaf_plain_file = true;
                } else if mode != FileKind::Dir {
                    valid = false;
                    break;
                }
            }
            if valid {
                items.push(PastedFile {
                    path: cur,
                    is_plain_file: leaf_plain_file,
                });
            }
        }
        if items.is_empty() {
            return Err(none_valid());
        }
        Ok(items)
    }

    fn claim_top_folder(
        &self,
        anchor_dir: &Path,
        destination: &str,
        transfer_id: &str,
        asked_top: &str,
    ) -> Result<String, TransferError> {
        let key = format!(
            "{destination}\u{1F}{}\u{1F}{transfer_id}\u{1F}{asked_top}",
            anchor_dir.display()
        );
        let now = (self.clock)();
        let mut state = lock(&self.cache);
        if let Some(existing) = state.folder_holds.get_mut(&key) {
            if now - existing.touched_at <= FOLDER_HOLD_LIFE {
                existing.touched_at = now;
                return Ok(existing.resolved.clone());
            }
            state.folder_holds.remove(&key);
        }
        let reserve_error =
            || TransferError::new("The destination folder could not be reserved.", 500);
        let try_hold = |name: &str| -> Result<bool, TransferError> {
            let candidate = anchor_dir.join(name);
            let mut builder = DirBuilder::new();
            #[cfg(unix)]
            builder.mode(0o755);
            match builder.create(&candidate) {
                Ok(()) => Ok(true),
                Err(e) if e.raw_os_error() == Some(EEXIST) => Ok(false),
                Err(_) => Err(reserve_error()),
            }
        };
        let store = |state: &mut Ledger, resolved: String| -> String {
            if state.folder_holds.len() >= FOLDER_HOLD_LIMIT {
                let cutoff = now - FOLDER_HOLD_LIFE;
                state.folder_holds.retain(|_, v| v.touched_at >= cutoff);
            }
            while state.folder_holds.len() >= FOLDER_HOLD_LIMIT {
                let oldest = state
                    .folder_holds
                    .iter()
                    .filter(|(_, v)| v.touched_at < f64::INFINITY)
                    .min_by(|a, b| a.1.touched_at.total_cmp(&b.1.touched_at))
                    .map(|(k, _)| k.clone());
                let Some(oldest) = oldest else { break };
                state.folder_holds.remove(&oldest);
            }
            state.folder_holds.insert(
                key.clone(),
                FolderHold {
                    resolved: resolved.clone(),
                    touched_at: now,
                },
            );
            resolved
        };
        if try_hold(asked_top)? {
            return Ok(store(&mut state, asked_top.to_string()));
        }
        for i in 1..=999 {
            let candidate = format!("{asked_top} ({i})");
            if try_hold(&candidate)? {
                return Ok(store(&mut state, candidate));
            }
        }
        Err(reserve_error())
    }

    /// Creates an upload target without taking a folder lease.
    /// Returns the path, the exclusive write handle (none for directories) and the stored path.
    pub fn open_upload_file(
        &self,
        request: &UploadRequest<'_>,
    ) -> Result<(PathBuf, Option<File>, String), TransferError> {
        let mut req = request.clone();
        req.lease_folder = false;
        let target = self.open_leased_upload(&req)?;
        Ok((target.path, target.file, target.relative_path))
    }

    /// Creates an upload target: validates names, picks the destination folder, reserves a
    /// collision-free top-level folder per transfer id and opens a new file exclusively.
    pub fn open_leased_upload(
        &self,
        req: &UploadRequest<'_>,
    ) -> Result<UploadTarget, TransferError> {
        if let Some(id) = req.transfer_id {
            if !id.is_empty() && !id_is_wellformed(id) {
                return Err(TransferError::new("The transfer ID is not valid.", 400));
            }
        }

        let mut folder_parts: Vec<String>;
        let leaf_part: String;
        match req.relative_path {
            Some(raw) if !raw.is_empty() => {
                let mut parsed = safe_rel_path(raw, true)
                    .ok_or_else(|| TransferError::new("The relative path is not valid.", 400))?;
                if req.is_directory {
                    leaf_part = parsed.last().cloned().unwrap_or_default();
                    folder_parts = parsed;
                } else {
                    leaf_part = parsed.pop().unwrap_or_default();
                    folder_parts = parsed;
                }
            }
            _ => {
                let sanitized = tame_filename(req.filename);
                if req.is_directory {
                    folder_parts = vec![sanitized.clone()];
                } else {
                    folder_parts = Vec::new();
                }
                leaf_part = sanitized;
            }
        }

        let anchor_dir: PathBuf;
        let mut lease: Option<FolderLease> = None;
        if let Some(over) = req.base_directory_override {
            anchor_dir = over.to_path_buf();
        } else {
            match req.destination {
                "folder" => {
                    let dest = match req.destination_path {
                        Some(p) if !p.is_empty() => p,
                        _ => {
                            return Err(TransferError::new("No destination folder was given.", 400))
                        }
                    };
                    let (path, l) =
                        self.vet_folder_dest(dest, true, req.lease_folder && !req.is_directory)?;
                    anchor_dir = path;
                    lease = l;
                }
                "desktop" => anchor_dir = paths::desktop_folder(),
                "clipboard" => {
                    anchor_dir = self.clipboard_dir.clone();
                    std::fs::create_dir_all(&anchor_dir).map_err(|e| TransferError::from_io(&e))?;
                    if lstat_kind(&anchor_dir) != Some(FileKind::Dir) {
                        return Err(TransferError::new(
                            "The clipboard folder is not valid.",
                            500,
                        ));
                    }
                    self.sweep_clipboard_files();
                }
                _ => anchor_dir = paths::downloads_folder(),
            }
        }

        // The lease is released on every error path when `lease` drops.
        if req.destination == "clipboard" {
            if let Some(id) = req.transfer_id {
                if !id.is_empty() {
                    folder_parts.insert(0, id.to_string());
                }
            }
        } else if let Some(id) = req.transfer_id {
            if !id.is_empty() && !folder_parts.is_empty() {
                folder_parts[0] =
                    self.claim_top_folder(&anchor_dir, req.destination, id, &folder_parts[0])?;
            }
        }

        let dest_dir = make_safe_subfolders(&anchor_dir, &folder_parts)?;
        if req.is_directory {
            drop(lease);
            return Ok(UploadTarget {
                path: dest_dir,
                file: None,
                relative_path: folder_parts.join("/"),
                lease: None,
            });
        }
        let (path, file) = create_fresh_file(&dest_dir, &leaf_part)?;
        let last = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut stored = folder_parts;
        stored.push(last);
        Ok(UploadTarget {
            path,
            file: Some(file),
            relative_path: stored.join("/"),
            lease,
        })
    }

    /// Deletes top-level entries of the clipboard staging folder older than 24 hours.
    pub fn sweep_clipboard_files(&self) {
        let Ok(entries) = std::fs::read_dir(&self.clipboard_dir) else {
            return;
        };
        let cutoff = SystemTime::now()
            .checked_sub(std::time::Duration::from_secs_f64(CLIPBOARD_FILE_LIFE))
            .unwrap_or(UNIX_EPOCH);
        for entry in entries.flatten() {
            if entry.file_name().as_encoded_bytes().first() == Some(&b'.') {
                continue;
            }
            let path = entry.path();
            let mtime = std::fs::symlink_metadata(&path)
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            if mtime < cutoff {
                let _ = match std::fs::symlink_metadata(&path) {
                    Ok(m) if m.is_dir() => std::fs::remove_dir_all(&path),
                    _ => std::fs::remove_file(&path),
                };
            }
        }
    }
}

fn make_safe_subfolders(root: &Path, segments: &[String]) -> Result<PathBuf, TransferError> {
    let mut cur = root.to_path_buf();
    for seg in segments {
        cur.push(seg);
        match lstat_kind(&cur) {
            Some(FileKind::Dir) => {}
            Some(_) => {
                return Err(TransferError::new(
                    "The destination path is not valid.",
                    400,
                ))
            }
            None => {
                if std::fs::create_dir(&cur).is_err() && lstat_kind(&cur) != Some(FileKind::Dir) {
                    return Err(TransferError::new(
                        "A subfolder could not be created in the destination.",
                        500,
                    ));
                }
            }
        }
    }
    Ok(cur)
}

/// "File exists": `EEXIST`, and on Windows `ERROR_FILE_EXISTS` and `ERROR_ALREADY_EXISTS`.
#[cfg(unix)]
const EEXIST: i32 = libc::EEXIST;
#[cfg(windows)]
const EEXIST: i32 = 80;
#[cfg(windows)]
const ALREADY_EXISTS: i32 = 183;
/// "Bad file descriptor": `EBADF`, `ERROR_INVALID_HANDLE` on Windows.
#[cfg(unix)]
const EBADF: i32 = libc::EBADF;
#[cfg(windows)]
const EBADF: i32 = 6;

fn exists(e: &std::io::Error) -> bool {
    #[cfg(windows)]
    if e.raw_os_error() == Some(ALREADY_EXISTS) {
        return true;
    }
    e.raw_os_error() == Some(EEXIST)
}

fn try_open_exclusive(candidate: &Path) -> Result<Option<File>, TransferError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o644);
    match options.open(candidate) {
        Ok(f) => Ok(Some(f)),
        Err(e) if exists(&e) => Ok(None),
        Err(e) => Err(TransferError::from_io(&e)),
    }
}

/// Opens `directory/filename` exclusively, else `stem (n).ext` for n in 1...999, else a
/// UUID-prefixed name.
fn create_fresh_file(directory: &Path, filename: &str) -> Result<(PathBuf, File), TransferError> {
    let initial = directory.join(filename);
    if let Some(f) = try_open_exclusive(&initial)? {
        return Ok((initial, f));
    }
    let ext = paths::file_url_path_extension(directory, filename);
    let stem: String = if ext.is_empty() {
        filename.to_string()
    } else {
        let keep = filename
            .chars()
            .count()
            .saturating_sub(ext.chars().count() + 1);
        filename.chars().take(keep).collect()
    };
    for i in 1..=999 {
        let candidate_name = if ext.is_empty() {
            format!("{stem} ({i})")
        } else {
            format!("{stem} ({i}).{ext}")
        };
        let next = directory.join(candidate_name);
        if let Some(f) = try_open_exclusive(&next)? {
            return Ok((next, f));
        }
    }
    let fallback = directory.join(format!("{}-{filename}", paths::new_uuid_string()));
    match try_open_exclusive(&fallback)? {
        Some(f) => Ok((fallback, f)),
        None => Err(TransferError::from_io(&std::io::Error::from_raw_os_error(
            EEXIST,
        ))),
    }
}

/// Streams an upload body into its target file, batching writes into 64 KiB blocks.
/// Dropping it before [`UploadWriter::finish`] closes and deletes the partial file.
pub struct UploadWriter {
    file: Option<File>,
    path: PathBuf,
    pending: Vec<u8>,
    written_len: i64,
}

impl UploadWriter {
    /// Wraps the handle and path of an [`UploadTarget`].
    pub fn new(file: File, path: PathBuf) -> Self {
        Self {
            file: Some(file),
            path,
            pending: Vec::new(),
            written_len: 0,
        }
    }

    /// Bytes written to disk so far.
    pub fn written_len(&self) -> i64 {
        self.written_len
    }

    /// Path of the file being written.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn write_all(&mut self, data: &[u8]) -> Result<(), TransferError> {
        let Some(file) = self.file.as_mut() else {
            return Err(TransferError::from_io(&std::io::Error::from_raw_os_error(
                EBADF,
            )));
        };
        file.write_all(data).map_err(|e| TransferError::from_io(&e))
    }

    /// Adds one body chunk; writes when 64 KiB are buffered (large chunks go straight through).
    /// On error the caller drops the writer, which removes the file.
    pub fn write_chunk(&mut self, chunk: &[u8]) -> Result<(), TransferError> {
        if self.pending.is_empty() && chunk.len() >= UPLOAD_WRITE_THRESHOLD {
            self.write_all(chunk)?;
            self.written_len += chunk.len() as i64;
            return Ok(());
        }
        self.pending.extend_from_slice(chunk);
        if self.pending.len() < UPLOAD_WRITE_THRESHOLD {
            return Ok(());
        }
        let batch = std::mem::take(&mut self.pending);
        self.write_all(&batch)?;
        self.written_len += batch.len() as i64;
        Ok(())
    }

    /// Writes the buffered tail and closes the file; returns the total size.
    /// On error the file is removed.
    pub fn finish(mut self) -> Result<i64, TransferError> {
        let tail = std::mem::take(&mut self.pending);
        if !tail.is_empty() {
            self.write_all(&tail)?;
        }
        if let Some(file) = self.file.take() {
            if let Err(err) = close_file(file) {
                let _ = std::fs::remove_file(&self.path);
                return Err(TransferError::from_io(&err));
            }
        }
        self.written_len += tail.len() as i64;
        let total = self.written_len;
        self.path = PathBuf::new();
        Ok(total)
    }

    /// Closes and deletes the partial file.
    pub fn abort(mut self) {
        self.discard();
    }

    fn discard(&mut self) {
        if self.path.as_os_str().is_empty() {
            return;
        }
        self.file = None;
        let _ = std::fs::remove_file(&self.path);
        self.path = PathBuf::new();
    }
}

impl Drop for UploadWriter {
    fn drop(&mut self) {
        self.discard();
    }
}

/// Closes a written file, reporting a failed close (a delayed write error on some file
/// systems).
#[cfg(unix)]
fn close_file(file: File) -> std::io::Result<()> {
    let fd = std::os::fd::IntoRawFd::into_raw_fd(file);
    // SAFETY: `fd` was just released from the File and is closed exactly once here.
    if unsafe { libc::close(fd) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Closes a written file. Windows reports no error on close, so the data is flushed first and
/// a failed flush is the error.
#[cfg(windows)]
fn close_file(file: File) -> std::io::Result<()> {
    file.sync_all()
}

#[cfg(test)]
#[path = "upload_tests.rs"]
mod tests;
