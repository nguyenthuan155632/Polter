//! Transfer id and relative path validation, file name sanitizing and path helpers.
//!
//! Path semantics (last component, extension, symlink resolution) follow Foundation's file
//! URLs, so they are computed with Foundation where its rules are not trivial.

use objc2::rc::autoreleasepool;
use objc2_foundation::{
    NSFileManager, NSSearchPathDirectory, NSSearchPathDomainMask, NSString, NSURL, NSUUID,
};
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// Largest clipboard text or HTML accepted or reported, in UTF-8 bytes.
pub const CLIPBOARD_TEXT_LIMIT: usize = 2 * 1024 * 1024;
/// Deepest relative upload path, in segments.
pub const REL_DEPTH_LIMIT: usize = 32;
/// Longest relative upload path, in UTF-8 bytes after decoding.
pub const REL_PATH_LIMIT: usize = 1024;
/// Longest relative path segment, in UTF-8 bytes.
pub const SEGMENT_LIMIT: usize = 255;
/// Longest transfer id, in bytes.
pub const ID_LIMIT: usize = 48;

/// Decodes `%XX` escapes. `None` when an escape is malformed or the result is not UTF-8.
pub fn unescape_percent(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = hex_value(*bytes.get(i + 1)?)?;
            let lo = hex_value(*bytes.get(i + 2)?)?;
            out.push(hi << 4 | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Whether `id` is 1 to 48 bytes of `[A-Za-z0-9_-]`.
pub fn id_is_wellformed(id: &str) -> bool {
    if id.is_empty() || id.len() > ID_LIMIT {
        return false;
    }
    id.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Splits a relative upload path into safe segments, or `None` if it is unsafe.
///
/// Rejects empty, absolute, trailing-slash, backslash, control-character, over-long and
/// over-deep paths, and empty, `.`, `..`, over-long or colon-containing segments.
pub fn safe_rel_path(raw: &str, decode: bool) -> Option<Vec<String>> {
    let path = if decode {
        unescape_percent(raw)?
    } else {
        raw.to_string()
    };
    if path.is_empty() || path.len() > REL_PATH_LIMIT {
        return None;
    }
    if path.starts_with('/') || path.ends_with('/') || path.contains('\\') {
        return None;
    }
    if path.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return None;
    }
    let path_pieces: Vec<&str> = path.split('/').collect();
    if path_pieces.is_empty() || path_pieces.len() > REL_DEPTH_LIMIT {
        return None;
    }
    let mut segments = Vec::with_capacity(path_pieces.len());
    for seg in path_pieces {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.len() > SEGMENT_LIMIT
            || seg.contains(':')
        {
            return None;
        }
        segments.push(seg.to_string());
    }
    Some(segments)
}

/// Turns an upload's `X-Filename` into a single safe file name.
///
/// Percent-decodes when possible, keeps the last path component (as a file URL would),
/// replaces `/` and `:` with `_`, trims whitespace, and falls back to `file-<unix seconds>`.
pub fn tame_filename(raw: &str) -> String {
    let decoded = unescape_percent(raw).unwrap_or_else(|| raw.to_string());
    let base = file_url_last_path_component(&decoded).replace(['/', ':'], "_");
    let base = base.trim();
    if base.is_empty() || base == "." || base == ".." {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        return format!("file-{secs}");
    }
    base.to_string()
}

/// Last path component of a file URL made from `path`: relative paths resolve against the
/// working directory and `~` expands to a home directory.
pub(crate) fn file_url_last_path_component(path: &str) -> String {
    autoreleasepool(|_| {
        let full = if path.is_empty() {
            match std::env::current_dir() {
                Ok(cwd) => cwd.to_string_lossy().into_owned(),
                Err(_) => return String::new(),
            }
        } else if path.starts_with('~') {
            NSString::from_str(path)
                .stringByExpandingTildeInPath()
                .to_string()
        } else {
            path.to_string()
        };
        let url = NSURL::fileURLWithPath(&NSString::from_str(&full));
        url.lastPathComponent()
            .map(|s| s.to_string())
            .unwrap_or_default()
    })
}

/// Extension of `dir/filename` as a file URL reports it (empty when there is none).
pub(crate) fn file_url_path_extension(dir: &Path, filename: &str) -> String {
    autoreleasepool(|_| {
        let base = NSURL::fileURLWithPath(&NSString::from_str(&dir.to_string_lossy()));
        base.URLByAppendingPathComponent(&NSString::from_str(filename))
            .and_then(|u| u.pathExtension())
            .map(|s| s.to_string())
            .unwrap_or_default()
    })
}

/// Resolves symlinks and standardizes `path` the way a file URL does (also dropping a
/// `/private` prefix when the shorter path names the same file).
pub fn resolve_canonical_path(path: &str) -> String {
    autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(path));
        url.URLByResolvingSymlinksInPath()
            .and_then(|u| u.URLByStandardizingPath())
            .and_then(|u| u.path())
            .map(|s| s.to_string())
            .unwrap_or_else(|| path.to_string())
    })
}

/// File type seen by `lstat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileKind {
    Dir,
    File,
    Symlink,
    Other,
}

/// `lstat` file type of `path`, or `None` when it does not exist.
pub(crate) fn lstat_kind(path: &Path) -> Option<FileKind> {
    let ft = std::fs::symlink_metadata(path).ok()?.file_type();
    Some(if ft.is_dir() {
        FileKind::Dir
    } else if ft.is_file() {
        FileKind::File
    } else if ft.is_symlink() {
        FileKind::Symlink
    } else {
        FileKind::Other
    })
}

/// Whether any `/`-separated component of `path` is `..`.
pub(crate) fn climbs_out(path: &str) -> bool {
    path.split('/').any(|c| c == "..")
}

/// Whether the current user may write to `path` (`access(W_OK)`).
pub(crate) fn is_writable(path: &Path) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c` is a valid NUL-terminated path string.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

/// The per-user temporary directory.
pub fn scratch_folder() -> PathBuf {
    autoreleasepool(|_| PathBuf::from(objc2_foundation::NSTemporaryDirectory().to_string()))
}

fn user_directory(dir: NSSearchPathDirectory, fallback: &str) -> PathBuf {
    autoreleasepool(|_| {
        let urls = NSFileManager::defaultManager()
            .URLsForDirectory_inDomains(dir, NSSearchPathDomainMask::UserDomainMask);
        urls.firstObject()
            .and_then(|u| u.path())
            .map(|p| PathBuf::from(p.to_string()))
            .unwrap_or_else(|| {
                PathBuf::from(objc2_foundation::NSHomeDirectory().to_string()).join(fallback)
            })
    })
}

/// The user's Downloads folder.
pub fn downloads_folder() -> PathBuf {
    user_directory(NSSearchPathDirectory::DownloadsDirectory, "Downloads")
}

/// The user's Desktop folder.
pub fn desktop_folder() -> PathBuf {
    user_directory(NSSearchPathDirectory::DesktopDirectory, "Desktop")
}

/// A new random UUID in upper-case canonical form.
pub(crate) fn new_uuid_string() -> String {
    autoreleasepool(|_| NSUUID::new().UUIDString().to_string())
}

#[cfg(test)]
#[path = "paths_tests.rs"]
mod tests;
