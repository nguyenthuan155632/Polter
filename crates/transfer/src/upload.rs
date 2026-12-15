//! Upload destinations, collision-free naming, probed-folder leases and streaming writes.

use crate::error::TransferError;
use crate::paths::{
    self, has_parent_traversal_component, is_valid_transfer_id, is_writable, lstat_kind,
    parse_safe_relative_path, percent_decode, resolve_canonical_path, sanitize_filename, FileKind,
};
use std::collections::HashMap;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

/// Most remembered top-level directory reservations.
pub const MAX_DIR_RESERVATIONS: usize = 4096;
/// Lifetime of an unused directory reservation, in seconds.
pub const DIR_RESERVATION_TTL: f64 = 60.0 * 60.0;
/// Most remembered probed folders.
pub const MAX_PROBED_FOLDERS: usize = 64;
/// Lifetime of a probed folder without active uploads, in seconds.
pub const PROBED_FOLDER_TTL: f64 = 15.0 * 60.0;
/// Age after which files in the clipboard staging folder are deleted, in seconds.
pub const CLIPBOARD_FILE_TTL: f64 = 24.0 * 60.0 * 60.0;
/// Longest accepted destination folder path, in UTF-8 bytes.
pub const MAX_DESTINATION_PATH_BYTES: usize = 2048;
/// Writes are batched up to this many bytes.
pub const UPLOAD_WRITE_THRESHOLD: usize = 65536;

#[derive(Clone)]
struct DirReservationEntry {
    resolved: String,
    last_used: f64,
}

#[derive(Clone)]
struct ProbedFolderEntry {
    expires_at: f64,
    active_count: i64,
}

#[derive(Default)]
struct CacheState {
    dir_reservations: HashMap<String, DirReservationEntry>,
    probed_folders: HashMap<String, ProbedFolderEntry>,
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
    cache: Arc<Mutex<CacheState>>,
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
    pub acquire_folder_lease: bool,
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
            acquire_folder_lease: true,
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
    cache: Arc<Mutex<CacheState>>,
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
        let finish_time = (self.clock)();
        let mut state = lock(&self.cache);
        if let Some(entry) = state.probed_folders.get_mut(&self.canonical) {
            entry.active_count = (entry.active_count - 1).max(0);
            entry.expires_at = finish_time + PROBED_FOLDER_TTL;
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
pub struct ResolvedClipboardFile {
    /// Absolute path of the file or directory.
    pub path: PathBuf,
    /// Whether the leaf is a regular file (otherwise a directory).
    pub is_regular_file: bool,
}

fn lock(cache: &Mutex<CacheState>) -> MutexGuard<'_, CacheState> {
    cache.lock().unwrap_or_else(|e| e.into_inner())
}

fn invalid_folder() -> TransferError {
    TransferError::new("Invalid destination folder.", 400)
}

impl PlatformTransfer {
    /// Creates the transfer state with the default clipboard staging folder.
    pub fn new() -> Self {
        Self::with_clipboard_dir(paths::temporary_directory().join(clipboard_dir_name()))
    }

    /// Creates the transfer state with a custom clipboard staging folder.
    pub fn with_clipboard_dir(dir: PathBuf) -> Self {
        Self {
            cache: Arc::new(Mutex::new(CacheState::default())),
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
    pub fn register_probed_folder(&self, raw_path: &str) -> Option<String> {
        if raw_path.is_empty()
            || !raw_path.starts_with('/')
            || has_parent_traversal_component(raw_path)
        {
            return None;
        }
        if lstat_kind(Path::new(raw_path)) != Some(FileKind::Dir) {
            return None;
        }
        let canonical = resolve_canonical_path(raw_path);
        if lstat_kind(Path::new(&canonical)) != Some(FileKind::Dir)
            || !is_writable(Path::new(&canonical))
        {
            return None;
        }
        let now = (self.clock)();
        let expiry = now + PROBED_FOLDER_TTL;
        let mut state = lock(&self.cache);
        if state.probed_folders.len() >= MAX_PROBED_FOLDERS {
            state
                .probed_folders
                .retain(|_, v| !(v.active_count == 0 && v.expires_at <= now));
        }
        while state.probed_folders.len() >= MAX_PROBED_FOLDERS {
            let oldest = state
                .probed_folders
                .iter()
                .filter(|(_, v)| v.active_count == 0 && v.expires_at < f64::INFINITY)
                .min_by(|a, b| a.1.expires_at.total_cmp(&b.1.expires_at))
                .map(|(k, _)| k.clone());
            let Some(key) = oldest else { break };
            state.probed_folders.remove(&key);
        }
        let entry = state
            .probed_folders
            .entry(canonical.clone())
            .or_insert(ProbedFolderEntry {
                expires_at: expiry,
                active_count: 0,
            });
        entry.expires_at = expiry;
        Some(canonical)
    }

    /// Validates a `folder` destination: a real, writable directory on the live probe allowlist.
    pub fn validate_folder_destination(
        &self,
        raw_path: &str,
        decode: bool,
    ) -> Result<PathBuf, TransferError> {
        self.validate_and_optionally_lease_folder_destination(raw_path, decode, false)
            .map(|(path, _)| path)
    }

    fn validate_and_optionally_lease_folder_destination(
        &self,
        raw_path: &str,
        decode: bool,
        acquire_lease: bool,
    ) -> Result<(PathBuf, Option<FolderLease>), TransferError> {
        let decoded = if decode {
            percent_decode(raw_path).ok_or_else(invalid_folder)?
        } else {
            raw_path.to_string()
        };
        if decoded.is_empty()
            || decoded.len() > MAX_DESTINATION_PATH_BYTES
            || !decoded.starts_with('/')
            || decoded.contains('\\')
            || has_parent_traversal_component(&decoded)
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
                "Destination folder is not writable.",
                403,
            ));
        }

        let now = (self.clock)();
        let is_probed = {
            let mut state = lock(&self.cache);
            match state.probed_folders.get_mut(&canonical) {
                Some(entry) if entry.active_count > 0 || entry.expires_at > now => {
                    entry.expires_at = now + PROBED_FOLDER_TTL;
                    if acquire_lease {
                        entry.active_count += 1;
                    }
                    true
                }
                _ => false,
            }
        };
        if !is_probed {
            return Err(TransferError::new(
                "Destination folder is not permitted.",
                403,
            ));
        }
        let path = PathBuf::from(&canonical);
        if !acquire_lease {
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
    pub fn resolve_clipboard_files(
        &self,
        filenames: &[String],
    ) -> Result<Vec<ResolvedClipboardFile>, TransferError> {
        let dir = &self.clipboard_dir;
        let none_valid = || TransferError::new("No valid clipboard files.", 400);
        if lstat_kind(dir) != Some(FileKind::Dir) {
            return Err(none_valid());
        }
        let mut items = Vec::new();
        for raw in filenames {
            let Some(segments) = parse_safe_relative_path(raw, false) else {
                continue;
            };
            let mut cur = dir.clone();
            let mut valid = true;
            let mut leaf_is_regular_file = false;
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
                    leaf_is_regular_file = true;
                } else if mode != FileKind::Dir {
                    valid = false;
                    break;
                }
            }
            if valid {
                items.push(ResolvedClipboardFile {
                    path: cur,
                    is_regular_file: leaf_is_regular_file,
                });
            }
        }
        if items.is_empty() {
            return Err(none_valid());
        }
        Ok(items)
    }

    fn resolve_or_reserve_top_dir(
        &self,
        base_dir: &Path,
        destination: &str,
        transfer_id: &str,
        requested_top_dir: &str,
    ) -> Result<String, TransferError> {
        let key = format!("{destination}\u{1F}{transfer_id}\u{1F}{requested_top_dir}");
        let now = (self.clock)();
        let mut state = lock(&self.cache);
        if let Some(existing) = state.dir_reservations.get_mut(&key) {
            if now - existing.last_used <= DIR_RESERVATION_TTL {
                existing.last_used = now;
                return Ok(existing.resolved.clone());
            }
            state.dir_reservations.remove(&key);
        }
        let reserve_error = || TransferError::new("Could not reserve destination directory.", 500);
        let try_reserve = |name: &str| -> Result<bool, TransferError> {
            let candidate = base_dir.join(name);
            match DirBuilder::new().mode(0o755).create(&candidate) {
                Ok(()) => Ok(true),
                Err(e) if e.raw_os_error() == Some(libc::EEXIST) => Ok(false),
                Err(_) => Err(reserve_error()),
            }
        };
        let store = |state: &mut CacheState, resolved: String| -> String {
            if state.dir_reservations.len() >= MAX_DIR_RESERVATIONS {
                let cutoff = now - DIR_RESERVATION_TTL;
                state.dir_reservations.retain(|_, v| v.last_used >= cutoff);
            }
            while state.dir_reservations.len() >= MAX_DIR_RESERVATIONS {
                let oldest = state
                    .dir_reservations
                    .iter()
                    .filter(|(_, v)| v.last_used < f64::INFINITY)
                    .min_by(|a, b| a.1.last_used.total_cmp(&b.1.last_used))
                    .map(|(k, _)| k.clone());
                let Some(oldest) = oldest else { break };
                state.dir_reservations.remove(&oldest);
            }
            state.dir_reservations.insert(
                key.clone(),
                DirReservationEntry {
                    resolved: resolved.clone(),
                    last_used: now,
                },
            );
            resolved
        };
        if try_reserve(requested_top_dir)? {
            return Ok(store(&mut state, requested_top_dir.to_string()));
        }
        for i in 1..=999 {
            let candidate = format!("{requested_top_dir} ({i})");
            if try_reserve(&candidate)? {
                return Ok(store(&mut state, candidate));
            }
        }
        Err(reserve_error())
    }

    /// Creates an upload target without taking a folder lease.
    /// Returns the path, the exclusive write handle (none for directories) and the stored path.
    pub fn create_upload_file(
        &self,
        request: &UploadRequest<'_>,
    ) -> Result<(PathBuf, Option<File>, String), TransferError> {
        let mut req = request.clone();
        req.acquire_folder_lease = false;
        let target = self.create_upload_file_with_lease(&req)?;
        Ok((target.path, target.file, target.relative_path))
    }

    /// Creates an upload target: validates names, picks the destination folder, reserves a
    /// collision-free top-level folder per transfer id and opens a new file exclusively.
    pub fn create_upload_file_with_lease(
        &self,
        req: &UploadRequest<'_>,
    ) -> Result<UploadTarget, TransferError> {
        if let Some(id) = req.transfer_id {
            if !id.is_empty() && !is_valid_transfer_id(id) {
                return Err(TransferError::new("Invalid transfer ID.", 400));
            }
        }

        let mut dir_segments: Vec<String>;
        let leaf_name: String;
        match req.relative_path {
            Some(raw) if !raw.is_empty() => {
                let mut parsed = parse_safe_relative_path(raw, true)
                    .ok_or_else(|| TransferError::new("Invalid relative path.", 400))?;
                if req.is_directory {
                    leaf_name = parsed.last().cloned().unwrap_or_default();
                    dir_segments = parsed;
                } else {
                    leaf_name = parsed.pop().unwrap_or_default();
                    dir_segments = parsed;
                }
            }
            _ => {
                let sanitized = sanitize_filename(req.filename);
                if req.is_directory {
                    dir_segments = vec![sanitized.clone()];
                } else {
                    dir_segments = Vec::new();
                }
                leaf_name = sanitized;
            }
        }

        let base_dir: PathBuf;
        let mut lease: Option<FolderLease> = None;
        if let Some(over) = req.base_directory_override {
            base_dir = over.to_path_buf();
        } else {
            match req.destination {
                "folder" => {
                    let dest = match req.destination_path {
                        Some(p) if !p.is_empty() => p,
                        _ => return Err(TransferError::new("Missing destination folder.", 400)),
                    };
                    let (path, l) = self.validate_and_optionally_lease_folder_destination(
                        dest,
                        true,
                        req.acquire_folder_lease && !req.is_directory,
                    )?;
                    base_dir = path;
                    lease = l;
                }
                "desktop" => base_dir = paths::desktop_directory(),
                "clipboard" => {
                    base_dir = self.clipboard_dir.clone();
                    std::fs::create_dir_all(&base_dir).map_err(|e| TransferError::from_io(&e))?;
                    if lstat_kind(&base_dir) != Some(FileKind::Dir) {
                        return Err(TransferError::new("Invalid clipboard directory.", 500));
                    }
                    self.prune_old_clipboard_files();
                }
                _ => base_dir = paths::downloads_directory(),
            }
        }

        // The lease is released on every error path when `lease` drops.
        if req.destination == "clipboard" {
            if let Some(id) = req.transfer_id {
                if !id.is_empty() {
                    dir_segments.insert(0, id.to_string());
                }
            }
        } else if let Some(id) = req.transfer_id {
            if !id.is_empty() && !dir_segments.is_empty() {
                dir_segments[0] = self.resolve_or_reserve_top_dir(
                    &base_dir,
                    req.destination,
                    id,
                    &dir_segments[0],
                )?;
            }
        }

        let target_dir = ensure_safe_subdirectories(&base_dir, &dir_segments)?;
        if req.is_directory {
            drop(lease);
            return Ok(UploadTarget {
                path: target_dir,
                file: None,
                relative_path: dir_segments.join("/"),
                lease: None,
            });
        }
        let (path, file) = create_exclusive_file(&target_dir, &leaf_name)?;
        let last = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut stored = dir_segments;
        stored.push(last);
        Ok(UploadTarget {
            path,
            file: Some(file),
            relative_path: stored.join("/"),
            lease,
        })
    }

    /// Deletes top-level entries of the clipboard staging folder older than 24 hours.
    pub fn prune_old_clipboard_files(&self) {
        let Ok(entries) = std::fs::read_dir(&self.clipboard_dir) else {
            return;
        };
        let cutoff = SystemTime::now()
            .checked_sub(std::time::Duration::from_secs_f64(CLIPBOARD_FILE_TTL))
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

fn ensure_safe_subdirectories(root: &Path, segments: &[String]) -> Result<PathBuf, TransferError> {
    let mut cur = root.to_path_buf();
    for seg in segments {
        cur.push(seg);
        match lstat_kind(&cur) {
            Some(FileKind::Dir) => {}
            Some(_) => return Err(TransferError::new("Invalid destination directory.", 400)),
            None => {
                if std::fs::create_dir(&cur).is_err() && lstat_kind(&cur) != Some(FileKind::Dir) {
                    return Err(TransferError::new(
                        "Could not create destination subdirectory.",
                        500,
                    ));
                }
            }
        }
    }
    Ok(cur)
}

fn try_open_exclusive(candidate: &Path) -> Result<Option<File>, TransferError> {
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(candidate)
    {
        Ok(f) => Ok(Some(f)),
        Err(e) if e.raw_os_error() == Some(libc::EEXIST) => Ok(None),
        Err(e) => Err(TransferError::from_io(&e)),
    }
}

/// Opens `directory/filename` exclusively, else `stem (n).ext` for n in 1...999, else a
/// UUID-prefixed name.
fn create_exclusive_file(
    directory: &Path,
    filename: &str,
) -> Result<(PathBuf, File), TransferError> {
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
        let next_name = if ext.is_empty() {
            format!("{stem} ({i})")
        } else {
            format!("{stem} ({i}).{ext}")
        };
        let next = directory.join(next_name);
        if let Some(f) = try_open_exclusive(&next)? {
            return Ok((next, f));
        }
    }
    let fallback = directory.join(format!("{}-{filename}", paths::new_uuid_string()));
    match try_open_exclusive(&fallback)? {
        Some(f) => Ok((fallback, f)),
        None => Err(TransferError::from_io(&std::io::Error::from_raw_os_error(
            libc::EEXIST,
        ))),
    }
}

/// Streams an upload body into its target file, batching writes into 64 KiB blocks.
/// Dropping it before [`UploadWriter::finish`] closes and deletes the partial file.
pub struct UploadWriter {
    file: Option<File>,
    path: PathBuf,
    pending: Vec<u8>,
    bytes_written: i64,
}

impl UploadWriter {
    /// Wraps the handle and path of an [`UploadTarget`].
    pub fn new(file: File, path: PathBuf) -> Self {
        Self {
            file: Some(file),
            path,
            pending: Vec::new(),
            bytes_written: 0,
        }
    }

    /// Bytes written to disk so far.
    pub fn bytes_written(&self) -> i64 {
        self.bytes_written
    }

    /// Path of the file being written.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn write_all(&mut self, data: &[u8]) -> Result<(), TransferError> {
        let Some(file) = self.file.as_mut() else {
            return Err(TransferError::from_io(&std::io::Error::from_raw_os_error(
                libc::EBADF,
            )));
        };
        file.write_all(data).map_err(|e| TransferError::from_io(&e))
    }

    /// Adds one body chunk; writes when 64 KiB are buffered (large chunks go straight through).
    /// On error the caller drops the writer, which removes the file.
    pub fn write_chunk(&mut self, chunk: &[u8]) -> Result<(), TransferError> {
        if self.pending.is_empty() && chunk.len() >= UPLOAD_WRITE_THRESHOLD {
            self.write_all(chunk)?;
            self.bytes_written += chunk.len() as i64;
            return Ok(());
        }
        self.pending.extend_from_slice(chunk);
        if self.pending.len() < UPLOAD_WRITE_THRESHOLD {
            return Ok(());
        }
        let batch = std::mem::take(&mut self.pending);
        self.write_all(&batch)?;
        self.bytes_written += batch.len() as i64;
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
            let fd = std::os::fd::IntoRawFd::into_raw_fd(file);
            // SAFETY: `fd` was just released from the File and is closed exactly once here.
            if unsafe { libc::close(fd) } != 0 {
                let err = std::io::Error::last_os_error();
                let _ = std::fs::remove_file(&self.path);
                return Err(TransferError::from_io(&err));
            }
        }
        self.bytes_written += tail.len() as i64;
        let total = self.bytes_written;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = paths::temporary_directory().join(format!(
            "polter-transfer-{tag}-{}",
            paths::new_uuid_string()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn read(path: &Path) -> Vec<u8> {
        let mut v = Vec::new();
        File::open(path).unwrap().read_to_end(&mut v).unwrap();
        v
    }

    fn upload(
        transfer: &PlatformTransfer,
        base: &Path,
        req: UploadRequest<'_>,
        body: &[u8],
    ) -> Result<(PathBuf, String, i64), TransferError> {
        let req = UploadRequest {
            base_directory_override: Some(base),
            ..req
        };
        let target = transfer.create_upload_file_with_lease(&req)?;
        match target.file {
            Some(file) => {
                let mut w = UploadWriter::new(file, target.path.clone());
                w.write_chunk(body)?;
                let size = w.finish()?;
                Ok((target.path, target.relative_path, size))
            }
            None => Ok((target.path, target.relative_path, 0)),
        }
    }

    // Port of testRelativePathAndTransferIdUploadHeaders (file-system half).
    #[test]
    fn relative_path_and_transfer_id_upload() {
        let root = temp_root("relpath");
        let _c = Cleanup(root.clone());
        let transfer = PlatformTransfer::with_clipboard_dir(root.join("clip"));
        let body = b"nested folder payload";
        let mut req = UploadRequest::new("file.txt", "clipboard");
        req.relative_path = Some("My%20Folder/sub/file.txt");
        req.transfer_id = Some("job_42-abc");
        let (path, rel, size) = upload(&transfer, &root, req, body).unwrap();
        assert_eq!(path.file_name().unwrap(), "file.txt");
        assert_eq!(rel, "job_42-abc/My Folder/sub/file.txt");
        assert_eq!(size, body.len() as i64);
        assert_eq!(read(&root.join("job_42-abc/My Folder/sub/file.txt")), body);

        let mut bad = UploadRequest::new("evil.txt", "downloads");
        bad.relative_path = Some("../evil.txt");
        let err = upload(&transfer, &root, bad, body).unwrap_err();
        assert_eq!(err.status, 400);
        assert_eq!(err.message, "Invalid relative path.");
    }

    // Port of testDirectoryEntryUploadAndFolderCollisionReservation (file-system half).
    #[test]
    fn directory_entry_upload_and_folder_collision_reservation() {
        let root = temp_root("collide");
        let _c = Cleanup(root.clone());
        let transfer = PlatformTransfer::with_clipboard_dir(root.join("clip"));
        let body1 = b"drop 1 file";
        let body2 = b"drop 2 file";

        let mut r = UploadRequest::new("a.txt", "downloads");
        r.relative_path = Some("Project/a.txt");
        r.transfer_id = Some("drop-1");
        let (_, rel, _) = upload(&transfer, &root, r, body1).unwrap();
        assert_eq!(rel, "Project/a.txt");

        let mut r = UploadRequest::new("empty", "downloads");
        r.is_directory = true;
        r.relative_path = Some("Project/empty");
        r.transfer_id = Some("drop-1");
        let (path, rel, size) = upload(&transfer, &root, r, b"").unwrap();
        assert_eq!(path.file_name().unwrap(), "empty");
        assert_eq!(rel, "Project/empty");
        assert_eq!(size, 0);
        assert!(root.join("Project/empty").is_dir());

        let mut r = UploadRequest::new("a.txt", "downloads");
        r.relative_path = Some("Project/a.txt");
        r.transfer_id = Some("drop-2");
        let (_, rel, _) = upload(&transfer, &root, r, body2).unwrap();
        assert_eq!(rel, "Project (1)/a.txt");

        let mut r = UploadRequest::new("empty", "downloads");
        r.is_directory = true;
        r.relative_path = Some("Project/empty");
        r.transfer_id = Some("drop-2");
        let (_, rel, _) = upload(&transfer, &root, r, b"").unwrap();
        assert_eq!(rel, "Project (1)/empty");
        assert!(root.join("Project (1)/empty").is_dir());
        assert_eq!(read(&root.join("Project/a.txt")), body1);
        assert_eq!(read(&root.join("Project (1)/a.txt")), body2);
    }

    #[test]
    fn file_name_collisions_number_before_extension() {
        let root = temp_root("names");
        let _c = Cleanup(root.clone());
        let transfer = PlatformTransfer::with_clipboard_dir(root.join("clip"));
        let names: Vec<String> = (0..3)
            .map(|_| {
                let (p, rel, _) = upload(
                    &transfer,
                    &root,
                    UploadRequest::new("report.pdf", "downloads"),
                    b"x",
                )
                .unwrap();
                assert_eq!(p.file_name().unwrap().to_string_lossy(), rel);
                rel
            })
            .collect();
        assert_eq!(names, ["report.pdf", "report (1).pdf", "report (2).pdf"]);

        let names: Vec<String> = (0..2)
            .map(|_| {
                upload(
                    &transfer,
                    &root,
                    UploadRequest::new("README", "downloads"),
                    b"x",
                )
                .unwrap()
                .1
            })
            .collect();
        assert_eq!(names, ["README", "README (1)"]);

        let names: Vec<String> = (0..2)
            .map(|_| {
                upload(
                    &transfer,
                    &root,
                    UploadRequest::new(".bashrc", "downloads"),
                    b"x",
                )
                .unwrap()
                .1
            })
            .collect();
        assert_eq!(names, [".bashrc", ".bashrc (1)"]);

        let names: Vec<String> = (0..2)
            .map(|_| {
                upload(
                    &transfer,
                    &root,
                    UploadRequest::new("a.tar.gz", "downloads"),
                    b"x",
                )
                .unwrap()
                .1
            })
            .collect();
        assert_eq!(names, ["a.tar.gz", "a.tar (1).gz"]);

        let (_, rel, _) = upload(
            &transfer,
            &root,
            UploadRequest::new("sub%2Fevil%3A.txt", "downloads"),
            b"x",
        )
        .unwrap();
        assert_eq!(rel, "evil_.txt");
    }

    #[test]
    fn exhausted_collisions_fall_back_to_uuid_prefix() {
        let root = temp_root("uuid");
        let _c = Cleanup(root.clone());
        File::create(root.join("n.txt")).unwrap();
        for i in 1..=999 {
            File::create(root.join(format!("n ({i}).txt"))).unwrap();
        }
        let (path, _) = create_exclusive_file(&root, "n.txt").unwrap();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(name.len(), 36 + 1 + "n.txt".len());
        assert!(name.ends_with("-n.txt"));
    }

    #[test]
    fn directory_upload_without_relative_path_uses_sanitized_name() {
        let root = temp_root("dirname");
        let _c = Cleanup(root.clone());
        let transfer = PlatformTransfer::with_clipboard_dir(root.join("clip"));
        let mut r = UploadRequest::new("Photos", "downloads");
        r.is_directory = true;
        let (path, rel, _) = upload(&transfer, &root, r, b"").unwrap();
        assert_eq!(rel, "Photos");
        assert!(path.is_dir());
    }

    #[test]
    fn invalid_transfer_id_is_rejected() {
        let root = temp_root("tid");
        let _c = Cleanup(root.clone());
        let transfer = PlatformTransfer::with_clipboard_dir(root.join("clip"));
        let mut r = UploadRequest::new("a.txt", "downloads");
        r.transfer_id = Some("a.b");
        let err = upload(&transfer, &root, r, b"x").unwrap_err();
        assert_eq!(err, TransferError::new("Invalid transfer ID.", 400));
        let mut r = UploadRequest::new("a.txt", "downloads");
        r.transfer_id = Some("");
        assert!(upload(&transfer, &root, r, b"x").is_ok());
    }

    #[test]
    fn same_transfer_id_reuses_reserved_top_directory() {
        let root = temp_root("reuse");
        let _c = Cleanup(root.clone());
        std::fs::create_dir(root.join("Album")).unwrap();
        let transfer = PlatformTransfer::with_clipboard_dir(root.join("clip"));
        for leaf in ["Album/1.jpg", "Album/2.jpg"] {
            let mut r = UploadRequest::new("x", "desktop");
            r.relative_path = Some(leaf);
            r.transfer_id = Some("t1");
            let (_, rel, _) = upload(&transfer, &root, r, b"x").unwrap();
            assert!(rel.starts_with("Album (1)/"), "{rel}");
        }
        // Reservations are keyed by destination too.
        let mut r = UploadRequest::new("x", "downloads");
        r.relative_path = Some("Album/3.jpg");
        r.transfer_id = Some("t1");
        let (_, rel, _) = upload(&transfer, &root, r, b"x").unwrap();
        assert_eq!(rel, "Album (2)/3.jpg");
    }

    #[test]
    fn subdirectory_through_a_file_or_symlink_is_rejected() {
        let root = temp_root("subdir");
        let _c = Cleanup(root.clone());
        File::create(root.join("plain")).unwrap();
        std::os::unix::fs::symlink(&root, root.join("link")).unwrap();
        let transfer = PlatformTransfer::with_clipboard_dir(root.join("clip"));
        for rel in ["plain/a.txt", "link/a.txt"] {
            let mut r = UploadRequest::new("a.txt", "downloads");
            r.relative_path = Some(rel);
            let err = upload(&transfer, &root, r, b"x").unwrap_err();
            assert_eq!(
                err,
                TransferError::new("Invalid destination directory.", 400)
            );
        }
    }

    #[test]
    fn writer_batches_and_finishes() {
        let root = temp_root("writer");
        let _c = Cleanup(root.clone());
        let path = root.join("w.bin");
        let file = File::create(&path).unwrap();
        let mut w = UploadWriter::new(file, path.clone());
        w.write_chunk(&[1u8; 1000]).unwrap();
        assert_eq!(w.bytes_written(), 0);
        w.write_chunk(&[2u8; 70000]).unwrap();
        assert_eq!(w.bytes_written(), 71000);
        w.write_chunk(&[3u8; 70000]).unwrap();
        assert_eq!(w.bytes_written(), 141000);
        w.write_chunk(&[4u8; 10]).unwrap();
        assert_eq!(w.finish().unwrap(), 141010);
        let data = read(&path);
        assert_eq!(data.len(), 141010);
        assert_eq!(data[0], 1);
        assert_eq!(data[141009], 4);
    }

    #[test]
    fn dropped_writer_removes_partial_file() {
        let root = temp_root("abort");
        let _c = Cleanup(root.clone());
        let path = root.join("partial.bin");
        let mut w = UploadWriter::new(File::create(&path).unwrap(), path.clone());
        w.write_chunk(&[0u8; 100_000]).unwrap();
        drop(w);
        assert!(!path.exists());
        let w = UploadWriter::new(File::create(&path).unwrap(), path.clone());
        w.abort();
        assert!(!path.exists());
    }

    // Port of testValidateFolderDestinationRequiresLiveProbeAndRejectsUnprobedHomeTraversalAndSymlinks.
    #[test]
    fn validate_folder_destination_requires_live_probe() {
        let root = temp_root("drop-test");
        let _c = Cleanup(root.clone());
        let projects = root.join("Projects");
        let unprobed = root.join("Unprobed");
        let symlink = root.join("link-to-projects");
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::create_dir_all(&unprobed).unwrap();
        std::os::unix::fs::symlink(&projects, &symlink).unwrap();
        let s = |p: &Path| p.to_string_lossy().into_owned();

        let transfer = PlatformTransfer::new();
        let home = objc2_foundation::NSHomeDirectory().to_string();
        assert_eq!(
            transfer
                .validate_folder_destination(&home, false)
                .unwrap_err()
                .status,
            403
        );
        assert_eq!(
            transfer
                .validate_folder_destination(&s(&projects), false)
                .unwrap_err()
                .status,
            403
        );
        assert!(transfer
            .validate_folder_destination(&s(&unprobed), false)
            .is_err());

        assert!(transfer.register_probed_folder(&s(&projects)).is_some());
        let resolved = transfer
            .validate_folder_destination(&s(&projects), false)
            .unwrap();
        assert_eq!(
            resolved,
            PathBuf::from(resolve_canonical_path(&s(&projects)))
        );
        assert!(transfer
            .validate_folder_destination(&s(&unprobed), false)
            .is_err());

        assert!(transfer
            .validate_folder_destination(&format!("{}/Projects/../Projects", s(&root)), false)
            .is_err());
        assert!(transfer
            .validate_folder_destination("relative/path", false)
            .is_err());
        assert!(transfer
            .validate_folder_destination(&s(&symlink), false)
            .is_err());
        assert!(transfer
            .validate_folder_destination(&format!("{}/does-not-exist", s(&root)), false)
            .is_err());
    }

    #[test]
    fn validate_folder_destination_statuses_and_trailing_slash() {
        let root = temp_root("dest-status");
        let _c = Cleanup(root.clone());
        let transfer = PlatformTransfer::new();
        let p = root.to_string_lossy().into_owned();
        assert!(transfer.register_probed_folder(&p).is_some());
        assert!(transfer
            .validate_folder_destination(&format!("{p}/"), false)
            .is_ok());
        assert_eq!(
            transfer
                .validate_folder_destination("%zz", true)
                .unwrap_err(),
            TransferError::new("Invalid destination folder.", 400)
        );
        assert_eq!(
            transfer
                .validate_folder_destination(&format!("{p}\\x"), false)
                .unwrap_err()
                .status,
            400
        );
        assert_eq!(
            transfer
                .validate_folder_destination(&format!("{p}\u{1}"), false)
                .unwrap_err()
                .status,
            400
        );
        let long = format!("/{}", "a".repeat(2048));
        assert_eq!(
            transfer
                .validate_folder_destination(&long, false)
                .unwrap_err()
                .status,
            400
        );
        assert!(transfer.register_probed_folder("relative").is_none());
        assert!(transfer
            .register_probed_folder(&format!("{p}/../x"))
            .is_none());
        assert!(transfer.register_probed_folder("").is_none());
    }

    // Port of testCreateUploadFileToProbedFolderWritesIntoExactDirectory.
    #[test]
    fn create_upload_file_to_probed_folder_writes_into_exact_directory() {
        let target = temp_root("folder-upload");
        let _c = Cleanup(target.clone());
        let transfer = PlatformTransfer::new();
        let encoded = target
            .to_string_lossy()
            .replace('%', "%25")
            .replace(' ', "%20");

        let req = UploadRequest::new("note.txt", "folder");
        assert!(transfer.create_upload_file(&req).is_err());

        assert!(transfer
            .register_probed_folder(&target.to_string_lossy())
            .is_some());
        let mut req = UploadRequest::new("report.pdf", "folder");
        req.destination_path = Some(&encoded);
        let (path, file, rel) = transfer.create_upload_file(&req).unwrap();
        let mut file = file.unwrap();
        file.write_all(b"hello").unwrap();
        drop(file);
        assert_eq!(
            resolve_canonical_path(&path.parent().unwrap().to_string_lossy()),
            resolve_canonical_path(&target.to_string_lossy())
        );
        assert_eq!(rel, "report.pdf");
        assert_eq!(read(&path), b"hello");
    }

    #[test]
    fn missing_destination_folder_is_400() {
        let transfer = PlatformTransfer::new();
        let mut req = UploadRequest::new("note.txt", "folder");
        assert_eq!(
            transfer.create_upload_file(&req).unwrap_err(),
            TransferError::new("Missing destination folder.", 400)
        );
        req.destination_path = Some("");
        assert_eq!(transfer.create_upload_file(&req).unwrap_err().status, 400);
    }

    static FAKE_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1000);
    fn fake_clock() -> f64 {
        FAKE_NOW.load(Ordering::SeqCst) as f64
    }

    #[test]
    fn probed_folder_expires_unless_leased() {
        let root = temp_root("lease");
        let _c = Cleanup(root.clone());
        let mut transfer = PlatformTransfer::new();
        transfer.set_clock(fake_clock);
        let p = root.to_string_lossy().into_owned();
        FAKE_NOW.store(1000, Ordering::SeqCst);
        transfer.register_probed_folder(&p).unwrap();

        let mut req = UploadRequest::new("a.txt", "folder");
        req.destination_path = Some(&p);
        let target = transfer.create_upload_file_with_lease(&req).unwrap();
        assert!(target.lease.is_some());

        // Past the TTL, an active lease keeps the folder allowed.
        FAKE_NOW.store(1000 + 16 * 60, Ordering::SeqCst);
        assert!(transfer.validate_folder_destination(&p, false).is_ok());
        drop(target);

        // Released at t=1960: allowed until 1960 + 900.
        FAKE_NOW.store(1960 + 899, Ordering::SeqCst);
        assert!(transfer.validate_folder_destination(&p, false).is_ok());
        FAKE_NOW.store(1960 + 899 + 901, Ordering::SeqCst);
        assert_eq!(
            transfer.validate_folder_destination(&p, false).unwrap_err(),
            TransferError::new("Destination folder is not permitted.", 403)
        );

        // Directory entries never take a lease.
        transfer.register_probed_folder(&p).unwrap();
        let mut req = UploadRequest::new("sub", "folder");
        req.destination_path = Some(&p);
        req.is_directory = true;
        let target = transfer.create_upload_file_with_lease(&req).unwrap();
        assert!(target.lease.is_none());
        assert!(target.file.is_none());
    }

    #[test]
    fn lease_release_is_idempotent() {
        let root = temp_root("lease2");
        let _c = Cleanup(root.clone());
        let transfer = PlatformTransfer::new();
        let p = root.to_string_lossy().into_owned();
        transfer.register_probed_folder(&p).unwrap();
        let mut req = UploadRequest::new("a.txt", "folder");
        req.destination_path = Some(&p);
        let t1 = transfer.create_upload_file_with_lease(&req).unwrap();
        let t2 = transfer.create_upload_file_with_lease(&req).unwrap();
        let canonical = resolve_canonical_path(&p);
        let count = || lock(&transfer.cache).probed_folders[&canonical].active_count;
        assert_eq!(count(), 2);
        let l1 = t1.lease.unwrap();
        l1.release();
        l1.release();
        drop(l1);
        assert_eq!(count(), 1);
        drop(t2);
        assert_eq!(count(), 0);
    }

    #[test]
    fn resolve_clipboard_files_skips_unsafe_and_symlinks() {
        let root = temp_root("clipres");
        let _c = Cleanup(root.clone());
        let clip = root.join("clip");
        let transfer = PlatformTransfer::with_clipboard_dir(clip.clone());
        assert_eq!(
            transfer
                .resolve_clipboard_files(&["a.txt".into()])
                .unwrap_err(),
            TransferError::new("No valid clipboard files.", 400)
        );
        std::fs::create_dir_all(clip.join("t1/dir")).unwrap();
        std::fs::write(clip.join("t1/a.png"), b"x").unwrap();
        std::fs::write(clip.join("t1/dir/b.txt"), b"x").unwrap();
        std::os::unix::fs::symlink(clip.join("t1/a.png"), clip.join("t1/link.png")).unwrap();
        let names: Vec<String> = [
            "t1/a.png",
            "t1/dir",
            "t1/dir/b.txt",
            "t1/link.png",
            "t1/missing",
            "../etc",
            "t1/a.png/x",
            "t1%2Fa.png",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let items = transfer.resolve_clipboard_files(&names).unwrap();
        assert_eq!(
            items,
            vec![
                ResolvedClipboardFile {
                    path: clip.join("t1/a.png"),
                    is_regular_file: true
                },
                ResolvedClipboardFile {
                    path: clip.join("t1/dir"),
                    is_regular_file: false
                },
                ResolvedClipboardFile {
                    path: clip.join("t1/dir/b.txt"),
                    is_regular_file: true
                },
            ]
        );
    }

    #[test]
    fn clipboard_destination_creates_staging_and_prunes_old_entries() {
        let root = temp_root("clipdest");
        let _c = Cleanup(root.clone());
        let clip = root.join("clip");
        std::fs::create_dir_all(clip.join("old")).unwrap();
        std::fs::write(clip.join(".hidden"), b"x").unwrap();
        let old = SystemTime::now() - std::time::Duration::from_secs(25 * 3600);
        File::options()
            .write(true)
            .open(clip.join(".hidden"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let dir_handle = File::open(clip.join("old")).unwrap();
        dir_handle.set_modified(old).unwrap();
        let transfer = PlatformTransfer::with_clipboard_dir(clip.clone());
        let mut req = UploadRequest::new("shot.png", "clipboard");
        req.transfer_id = Some("tx");
        let (path, file, rel) = transfer.create_upload_file(&req).unwrap();
        assert!(file.is_some());
        assert_eq!(rel, "tx/shot.png");
        assert_eq!(path, clip.join("tx/shot.png"));
        assert!(!clip.join("old").exists());
        assert!(clip.join(".hidden").exists());
    }
}
