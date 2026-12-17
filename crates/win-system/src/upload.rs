//! Streaming upload writes with the semantics of `polter-transfer`: a new file is created
//! exclusively (never overwriting), collisions get ` (n)` names, the body is written in 64 KiB
//! batches, and a writer dropped before [`UploadWriter::finish`] deletes its partial file.
//!
//! Collisions are found by the file system itself (`CREATE_NEW`), so names that differ only in
//! case collide as they do on NTFS. Long paths work because the standard library adds the
//! `\\?\` prefix when a path passes the old 260-character limit.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS};
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

use crate::paths::{is_safe_segment, split_extension};

/// Writes are batched up to this many bytes.
pub const UPLOAD_WRITE_THRESHOLD: usize = 64 * 1024;

/// A transfer failure: message shown to the viewer plus the HTTP status code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferError {
    /// User-facing message.
    pub message: String,
    /// HTTP status the route answers with.
    pub status: u16,
}

impl TransferError {
    /// An error with an explicit status.
    pub fn new(message: impl Into<String>, status: u16) -> Self {
        Self {
            message: message.into(),
            status,
        }
    }

    /// A status-500 error from an OS error, with the system's own wording.
    pub fn from_io(err: &std::io::Error) -> Self {
        Self::new(
            format!(
                "The operation couldn\u{2019}t be completed. {}",
                system_message(err)
            ),
            500,
        )
    }
}

impl std::fmt::Display for TransferError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TransferError {}

/// The system's text for an error, without the "(os error N)" tail the standard library adds.
fn system_message(err: &std::io::Error) -> String {
    let text = err.to_string();
    match text.rfind(" (os error ") {
        Some(i) => text[..i].trim_end_matches(['.', ' ']).to_string() + ".",
        None => text,
    }
}

fn exists_error(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::AlreadyExists
        || e.raw_os_error() == Some(ERROR_FILE_EXISTS as i32)
        || e.raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32)
}

/// Opens a new file; `None` when the name is taken (in any letter case).
fn try_open_exclusive(candidate: &Path) -> Result<Option<File>, TransferError> {
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        // Others may read the file while it arrives, but not write or delete it.
        .share_mode(FILE_SHARE_READ)
        .open(candidate)
    {
        Ok(f) => Ok(Some(f)),
        Err(e) if exists_error(&e) => Ok(None),
        Err(e) => Err(TransferError::from_io(&e)),
    }
}

/// Opens `directory/filename` exclusively, else `stem (n).ext` for n in 1..=999, else a name
/// with a random prefix. `filename` must already be a safe name.
pub fn create_fresh_file(
    directory: &Path,
    filename: &str,
) -> Result<(PathBuf, File), TransferError> {
    if !is_safe_segment(filename) {
        return Err(TransferError::new("The file name is not valid.", 400));
    }
    let initial = directory.join(filename);
    if let Some(f) = try_open_exclusive(&initial)? {
        return Ok((initial, f));
    }
    let (stem, ext) = split_extension(filename);
    for i in 1..=999 {
        let name = if ext.is_empty() {
            format!("{stem} ({i})")
        } else {
            format!("{stem} ({i}).{ext}")
        };
        let next = directory.join(name);
        if let Some(f) = try_open_exclusive(&next)? {
            return Ok((next, f));
        }
    }
    let mut id = [0u8; 8];
    crate::random::fill_random(&mut id);
    let prefix: String = id.iter().map(|b| format!("{b:02X}")).collect();
    let fallback = directory.join(format!("{prefix}-{filename}"));
    match try_open_exclusive(&fallback)? {
        Some(f) => Ok((fallback, f)),
        None => Err(TransferError::new(
            "A file with this name already exists.",
            409,
        )),
    }
}

/// Creates each segment under `root` as a folder (existing folders are reused). A segment that
/// exists as a file, a link or a junction fails with 400, so a transfer cannot be redirected out
/// of `root`.
pub fn make_safe_subfolders(root: &Path, segments: &[String]) -> Result<PathBuf, TransferError> {
    let mut cur = root.to_path_buf();
    for seg in segments {
        if !is_safe_segment(seg) {
            return Err(TransferError::new(
                "The destination path is not valid.",
                400,
            ));
        }
        cur.push(seg);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {}
            Ok(_) => {
                return Err(TransferError::new(
                    "The destination path is not valid.",
                    400,
                ))
            }
            Err(_) => {
                if let Err(e) = std::fs::create_dir(&cur) {
                    let is_dir = std::fs::symlink_metadata(&cur)
                        .map(|m| m.is_dir() && !m.file_type().is_symlink())
                        .unwrap_or(false);
                    if !is_dir {
                        return Err(TransferError::new(
                            format!(
                                "A subfolder could not be created in the destination ({}).",
                                system_message(&e)
                            ),
                            500,
                        ));
                    }
                }
            }
        }
    }
    Ok(cur)
}

/// Streams an upload body into its file, batching writes into 64 KiB blocks. Dropping it
/// before [`UploadWriter::finish`] closes and deletes the partial file.
pub struct UploadWriter {
    file: Option<File>,
    path: PathBuf,
    pending: Vec<u8>,
    written_len: i64,
}

impl UploadWriter {
    /// Wraps a file opened by [`create_fresh_file`].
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
            return Err(TransferError::new("The file is already closed.", 500));
        };
        file.write_all(data).map_err(|e| TransferError::from_io(&e))
    }

    /// Adds one body chunk; writes when 64 KiB are buffered (large chunks go straight through).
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

    /// Writes the buffered tail, flushes and closes the file; returns the total size. On error
    /// the file is removed.
    pub fn finish(mut self) -> Result<i64, TransferError> {
        let tail = std::mem::take(&mut self.pending);
        if !tail.is_empty() {
            self.write_all(&tail)?;
        }
        if let Some(file) = self.file.take() {
            if let Err(e) = file.sync_all() {
                drop(file);
                let _ = std::fs::remove_file(&self.path);
                self.path = PathBuf::new();
                return Err(TransferError::from_io(&e));
            }
        }
        self.written_len += tail.len() as i64;
        self.path = PathBuf::new();
        Ok(self.written_len)
    }

    /// Closes and deletes the partial file.
    pub fn abort(mut self) {
        self.discard();
    }

    fn discard(&mut self) {
        if self.path.as_os_str().is_empty() {
            return;
        }
        // The handle must be closed before the file can be deleted.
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

    fn temp(name: &str) -> PathBuf {
        let mut id = [0u8; 6];
        crate::random::fill_random(&mut id);
        let dir = std::env::temp_dir().join(format!(
            "polter-up-{name}-{}",
            id.iter().map(|b| format!("{b:02x}")).collect::<String>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn collisions_are_case_insensitive_and_numbered() {
        let dir = temp("coll");
        let (a, _f) = create_fresh_file(&dir, "Report.pdf").unwrap();
        let (b, _g) = create_fresh_file(&dir, "report.PDF").unwrap();
        let (c, _h) = create_fresh_file(&dir, "REPORT.pdf").unwrap();
        assert_eq!(a.file_name().unwrap(), "Report.pdf");
        assert_eq!(b.file_name().unwrap(), "report (1).PDF");
        assert_eq!(c.file_name().unwrap(), "REPORT (2).pdf");
        let (d, _i) = create_fresh_file(&dir, ".env").unwrap();
        let (e, _j) = create_fresh_file(&dir, ".ENV").unwrap();
        assert_eq!(d.file_name().unwrap(), ".env");
        assert_eq!(e.file_name().unwrap(), ".ENV (1)");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unsafe_names_never_reach_the_disk() {
        let dir = temp("unsafe");
        for name in [
            "CON", "nul.txt", "a.", "a ", "x:stream", "..", "a\\b", "COM1.log",
        ] {
            assert_eq!(
                create_fresh_file(&dir, name).unwrap_err().status,
                400,
                "{name}"
            );
        }
        assert_eq!(
            make_safe_subfolders(&dir, &["ok".into(), "AUX".into()])
                .unwrap_err()
                .status,
            400
        );
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            1,
            "only `ok` was created"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn subfolders_reuse_existing_and_refuse_files() {
        let dir = temp("sub");
        let p = make_safe_subfolders(&dir, &["Ảnh".into(), "2024".into()]).unwrap();
        assert!(p.is_dir());
        let q = make_safe_subfolders(&dir, &["ẢNH".into(), "2024".into()]).unwrap();
        assert!(q.is_dir());
        std::fs::write(dir.join("file"), b"x").unwrap();
        assert_eq!(
            make_safe_subfolders(&dir, &["file".into(), "x".into()])
                .unwrap_err()
                .status,
            400
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn long_paths_work() {
        let dir = temp("long");
        let segs: Vec<String> = (0..6).map(|i| format!("{i}-{}", "ư".repeat(60))).collect();
        let deep = make_safe_subfolders(&dir, &segs).unwrap();
        assert!(deep.as_os_str().len() > 300);
        let (path, file) = create_fresh_file(&deep, &format!("{}.bin", "ổ".repeat(200))).unwrap();
        let mut w = UploadWriter::new(file, path.clone());
        w.write_chunk(b"long").unwrap();
        assert_eq!(w.finish().unwrap(), 4);
        assert_eq!(std::fs::read(&path).unwrap(), b"long");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn streaming_batches_finish_and_abort() {
        let dir = temp("stream");
        let (path, file) = create_fresh_file(&dir, "data.bin").unwrap();
        let mut w = UploadWriter::new(file, path.clone());
        let mut expect = Vec::new();
        for i in 0..100u32 {
            let chunk: Vec<u8> = (0..(i * 997 % 5000)).map(|j| (i + j) as u8).collect();
            w.write_chunk(&chunk).unwrap();
            expect.extend_from_slice(&chunk);
            assert!(w.written_len() as usize <= expect.len());
        }
        w.write_chunk(&vec![7u8; 200_000]).unwrap();
        expect.extend_from_slice(&vec![7u8; 200_000]);
        assert_eq!(w.finish().unwrap() as usize, expect.len());
        assert_eq!(std::fs::read(&path).unwrap(), expect);

        // A file being written is readable by others but cannot be replaced.
        let (p2, f2) = create_fresh_file(&dir, "partial.bin").unwrap();
        let mut w2 = UploadWriter::new(f2, p2.clone());
        w2.write_chunk(&vec![1u8; 100_000]).unwrap();
        assert!(std::fs::read(&p2).is_ok());
        assert!(std::fs::write(&p2, b"other").is_err());
        drop(w2);
        assert!(!p2.exists());
        let (p3, f3) = create_fresh_file(&dir, "aborted.bin").unwrap();
        UploadWriter::new(f3, p3.clone()).abort();
        assert!(!p3.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn errors_read_like_the_system() {
        let e = std::io::Error::from_raw_os_error(5);
        let t = TransferError::from_io(&e);
        assert_eq!(t.status, 500);
        assert!(t
            .message
            .starts_with("The operation couldn\u{2019}t be completed. "));
        assert!(!t.message.contains("os error"));
    }
}
