//! Transfer id and relative path validation, file name sanitizing and path helpers.
//!
//! Path semantics (last component, extension, symlink resolution) follow Foundation's file
//! URLs: on macOS they are computed with Foundation, on Linux with the same rules in Rust. On
//! Windows names also pass the Win32 rules of `polter-win-system` (reserved device names,
//! trailing dots and spaces, alternate data streams).

#[cfg(unix)]
use std::ffi::CString;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Largest clipboard text or HTML accepted or reported, in UTF-8 bytes.
pub const CLIPBOARD_TEXT_LIMIT: usize = 2 * 1024 * 1024;
/// Deepest relative upload path, in segments.
pub const REL_DEPTH_LIMIT: usize = 32;
/// Longest relative upload path, in UTF-8 bytes after decoding.
pub const REL_PATH_LIMIT: usize = 1024;
/// Longest relative path segment, in UTF-8 bytes.
pub const SEGMENT_LIMIT: usize = 255;
/// Length a file name too long for a directory entry is cut to, in bytes: short of
/// [`SEGMENT_LIMIT`], as a name that is already taken gets a counter or an identifier added.
const LEAF_LIMIT: usize = 200;
/// Longest extension, with its dot, that is kept when a name is cut.
const LEAF_EXTENSION_LIMIT: usize = 16;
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
    if path.chars().any(char::is_control) {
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
    #[cfg(target_os = "windows")]
    polter_win_system::paths::safe_rel_path(&path)?;
    Some(segments)
}

/// Turns an upload's `X-Filename` into a single safe file name.
///
/// Percent-decodes when possible, keeps the last path component (as a file URL would),
/// replaces `/`, `:` and control characters with `_`, trims whitespace, and falls back to
/// `file-<unix seconds>`.
#[cfg(target_os = "windows")]
pub fn tame_filename(raw: &str) -> String {
    polter_win_system::paths::tame_filename(&tame_filename_unix(raw))
}

/// Turns an upload's `X-Filename` into a single safe file name.
///
/// Percent-decodes when possible, keeps the last path component (as a file URL would),
/// replaces `/`, `:` and control characters with `_`, trims whitespace, and falls back to
/// `file-<unix seconds>`.
#[cfg(not(target_os = "windows"))]
pub fn tame_filename(raw: &str) -> String {
    tame_filename_unix(raw)
}

fn tame_filename_unix(raw: &str) -> String {
    let decoded = unescape_percent(raw).unwrap_or_else(|| raw.to_string());
    let base: String = file_url_last_path_component(&decoded)
        .chars()
        .map(|c| {
            if c == '/' || c == ':' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let base = base.trim();
    if base.is_empty() || base == "." || base == ".." {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        return format!("file-{secs}");
    }
    fit_leaf_name(base)
}

/// `name` as it is when a directory entry holds it, else cut to [`LEAF_LIMIT`] bytes: the stem
/// is shortened and a short extension is kept.
fn fit_leaf_name(name: &str) -> String {
    if name.len() <= SEGMENT_LIMIT {
        return name.to_string();
    }
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 && name.len() - dot <= LEAF_EXTENSION_LIMIT => name.split_at(dot),
        _ => (name, ""),
    };
    let mut end = LEAF_LIMIT - extension.len();
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{extension}", stem[..end].trim_end())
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

/// Whether the current user may write to `path`: not read-only. Access lists are not
/// evaluated; a denied write fails later with its own error.
#[cfg(target_os = "windows")]
pub(crate) fn is_writable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| !m.permissions().readonly())
}

/// Whether the current user may write to `path` (`access(W_OK)`).
#[cfg(unix)]
pub(crate) fn is_writable(path: &Path) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c` is a valid NUL-terminated path string.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

#[cfg(target_os = "macos")]
#[path = "paths_mac.rs"]
mod os;
#[cfg(target_os = "linux")]
#[path = "paths_linux.rs"]
mod os;
#[cfg(target_os = "windows")]
#[path = "paths_windows.rs"]
mod os;

pub use os::{desktop_folder, downloads_folder, resolve_canonical_path, scratch_folder};
pub(crate) use os::{file_url_last_path_component, file_url_path_extension, new_uuid_string};

#[cfg(test)]
#[path = "paths_tests.rs"]
mod tests;
