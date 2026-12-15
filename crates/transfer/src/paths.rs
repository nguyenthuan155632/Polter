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
pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 2 * 1024 * 1024;
/// Deepest relative upload path, in segments.
pub const MAX_RELATIVE_PATH_DEPTH: usize = 32;
/// Longest relative upload path, in UTF-8 bytes after decoding.
pub const MAX_RELATIVE_PATH_BYTES: usize = 1024;
/// Longest relative path segment, in UTF-8 bytes.
pub const MAX_SEGMENT_BYTES: usize = 255;
/// Longest transfer id, in bytes.
pub const MAX_TRANSFER_ID_LENGTH: usize = 48;

/// Decodes `%XX` escapes. `None` when an escape is malformed or the result is not UTF-8.
pub fn percent_decode(raw: &str) -> Option<String> {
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
pub fn is_valid_transfer_id(id: &str) -> bool {
    if id.is_empty() || id.len() > MAX_TRANSFER_ID_LENGTH {
        return false;
    }
    id.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Splits a relative upload path into safe segments, or `None` if it is unsafe.
///
/// Rejects empty, absolute, trailing-slash, backslash, control-character, over-long and
/// over-deep paths, and empty, `.`, `..`, over-long or colon-containing segments.
pub fn parse_safe_relative_path(raw: &str, decode: bool) -> Option<Vec<String>> {
    let path = if decode {
        percent_decode(raw)?
    } else {
        raw.to_string()
    };
    if path.is_empty() || path.len() > MAX_RELATIVE_PATH_BYTES {
        return None;
    }
    if path.starts_with('/') || path.ends_with('/') || path.contains('\\') {
        return None;
    }
    if path.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return None;
    }
    let raw_segments: Vec<&str> = path.split('/').collect();
    if raw_segments.is_empty() || raw_segments.len() > MAX_RELATIVE_PATH_DEPTH {
        return None;
    }
    let mut segments = Vec::with_capacity(raw_segments.len());
    for seg in raw_segments {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.len() > MAX_SEGMENT_BYTES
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
pub fn sanitize_filename(raw: &str) -> String {
    let decoded = percent_decode(raw).unwrap_or_else(|| raw.to_string());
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
pub(crate) fn has_parent_traversal_component(path: &str) -> bool {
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
pub fn temporary_directory() -> PathBuf {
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
pub fn downloads_directory() -> PathBuf {
    user_directory(NSSearchPathDirectory::DownloadsDirectory, "Downloads")
}

/// The user's Desktop folder.
pub fn desktop_directory() -> PathBuf {
    user_directory(NSSearchPathDirectory::DesktopDirectory, "Desktop")
}

/// A new random UUID in upper-case canonical form.
pub(crate) fn new_uuid_string() -> String {
    autoreleasepool(|_| NSUUID::new().UUIDString().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Port of testRelativePathAndTransferIdSanitization.
    #[test]
    fn relative_path_and_transfer_id_sanitization() {
        assert!(is_valid_transfer_id("xfer-1234_ABCD"));
        assert!(is_valid_transfer_id(&"x".repeat(48)));
        assert!(!is_valid_transfer_id(""));
        assert!(!is_valid_transfer_id(&"x".repeat(49)));
        assert!(!is_valid_transfer_id("../escape"));
        assert!(!is_valid_transfer_id("a/b"));
        assert!(!is_valid_transfer_id("a.b"));

        assert_eq!(
            parse_safe_relative_path("MyFolder/sub/file.txt", true),
            Some(vec!["MyFolder".into(), "sub".into(), "file.txt".into()])
        );
        assert_eq!(
            parse_safe_relative_path("My%20Folder/caf%C3%A9.png", true),
            Some(vec!["My Folder".into(), "caf\u{e9}.png".into()])
        );
        let deep32: Vec<String> = (0..32).map(|i| format!("d{i}")).collect();
        assert_eq!(
            parse_safe_relative_path(&deep32.join("/"), true).map(|v| v.len()),
            Some(32)
        );

        let deep33: Vec<String> = (0..33).map(|i| format!("d{i}")).collect();
        let deep33 = deep33.join("/");
        for bad in [
            "",
            "/",
            ".",
            "..",
            "../secret.txt",
            "a/../b.txt",
            "a/./b.txt",
            "%2e%2e/secret.txt",
            "/etc/passwd",
            "a//b.txt",
            "a/b/",
            "a\\b.txt",
            "C:file.txt",
            "a:b.txt",
            "bad%00.txt",
            "bad%0A.txt",
            deep33.as_str(),
        ] {
            assert_eq!(
                parse_safe_relative_path(bad, true),
                None,
                "Should reject: {bad}"
            );
        }
    }

    #[test]
    fn relative_path_limits_and_decoding() {
        assert_eq!(parse_safe_relative_path("%zz", true), None);
        assert_eq!(parse_safe_relative_path("%FF", true), None);
        assert_eq!(
            parse_safe_relative_path("a%20b", false),
            Some(vec!["a%20b".into()])
        );
        assert_eq!(parse_safe_relative_path("del\u{7f}", false), None);
        let seg255 = "s".repeat(255);
        assert!(parse_safe_relative_path(&seg255, false).is_some());
        assert_eq!(parse_safe_relative_path(&"s".repeat(256), false), None);
        let long: Vec<String> = (0..5).map(|_| "x".repeat(205)).collect();
        assert_eq!(parse_safe_relative_path(&long.join("/"), false), None);
    }

    #[test]
    fn percent_decoding_rules() {
        assert_eq!(percent_decode("%zz"), None);
        assert_eq!(percent_decode("%"), None);
        assert_eq!(percent_decode("%2"), None);
        assert_eq!(percent_decode("a%20b").as_deref(), Some("a b"));
        assert_eq!(percent_decode("%C3%A9").as_deref(), Some("\u{e9}"));
        assert_eq!(percent_decode("%FF"), None);
        assert_eq!(percent_decode("%00").as_deref(), Some("\0"));
        assert_eq!(percent_decode("abc").as_deref(), Some("abc"));
    }

    #[test]
    fn sanitize_filename_cases() {
        assert_eq!(sanitize_filename("report.pdf"), "report.pdf");
        assert_eq!(sanitize_filename("a/b/c.txt"), "c.txt");
        assert_eq!(sanitize_filename("dir%2Fc.txt"), "c.txt");
        // File URLs hand back the decomposed (NFD) form of the name.
        assert_eq!(sanitize_filename("caf%C3%A9.txt"), "cafe\u{301}.txt");
        assert_eq!(sanitize_filename("bad%zz.txt"), "bad%zz.txt");
        assert_eq!(sanitize_filename("a:b.txt"), "a_b.txt");
        assert_eq!(sanitize_filename("  spaced  "), "spaced");
        assert_eq!(sanitize_filename("/"), "_");
        // An absolute path ending in ".." or "." keeps that as its last component, which
        // then falls back to the timestamped name.
        assert!(sanitize_filename("/a/b/..").starts_with("file-"));
        assert!(sanitize_filename("/a/.").starts_with("file-"));
        assert!(sanitize_filename("   ").starts_with("file-"));
    }

    #[test]
    fn last_path_component_follows_file_urls() {
        assert_eq!(file_url_last_path_component("/a/b/.."), "..");
        assert_eq!(file_url_last_path_component("/a/./"), ".");
        assert_eq!(file_url_last_path_component("a//b"), "b");
        assert_eq!(file_url_last_path_component("dir/"), "dir");
        assert_eq!(file_url_last_path_component("/"), "/");
        let home = PathBuf::from(objc2_foundation::NSHomeDirectory().to_string());
        let home_name = home.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(file_url_last_path_component("~"), home_name);
        assert_eq!(file_url_last_path_component("~/x.txt"), "x.txt");
        let cwd = std::env::current_dir().unwrap();
        let cwd_name = cwd
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/".into());
        assert_eq!(file_url_last_path_component(""), cwd_name);
        assert_eq!(file_url_last_path_component("."), cwd_name);
        assert_eq!(file_url_last_path_component("x/.."), cwd_name);
    }

    #[test]
    fn path_extension_follows_file_urls() {
        let dir = Path::new("/tmp");
        for (name, ext) in [
            ("archive.tar.gz", "gz"),
            (".bashrc", ""),
            ("file.", ""),
            ("a b.t x", ""),
            (".a.b", "b"),
            ("..x", ""),
            ("noext", ""),
            ("photo.PNG", "PNG"),
            ("\u{540d}\u{524d}.txt", "txt"),
        ] {
            assert_eq!(file_url_path_extension(dir, name), ext, "{name}");
        }
    }

    #[test]
    fn canonical_path_drops_private_prefix_and_symlinks() {
        assert_eq!(resolve_canonical_path("/private/tmp"), "/tmp");
        let tmp = temporary_directory();
        let canonical = resolve_canonical_path(&tmp.to_string_lossy());
        assert!(!canonical.starts_with("/private/"), "{canonical}");
        assert!(!canonical.ends_with('/'));
        assert_eq!(resolve_canonical_path("/tmp/nonexistent-x/../y"), "/tmp/y");
    }

    #[test]
    fn traversal_component_detection() {
        assert!(has_parent_traversal_component("/a/../b"));
        assert!(has_parent_traversal_component(".."));
        assert!(!has_parent_traversal_component("/a/..b/c"));
        assert!(!has_parent_traversal_component("/a/b"));
    }

    #[test]
    fn uuid_strings_are_canonical() {
        let id = new_uuid_string();
        assert_eq!(id.len(), 36);
        assert_eq!(id, id.to_uppercase());
        assert_ne!(id, new_uuid_string());
    }
}
