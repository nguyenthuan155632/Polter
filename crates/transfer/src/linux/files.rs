//! File lists on the clipboard: `text/uri-list` and GNOME's `x-special/gnome-copied-files`.
//! Windows carries its file lists (`CF_HDROP`) through the same `text/uri-list` form, with
//! drive paths written as `file:///C:/...`.

#[cfg(unix)]
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

/// The bytes of a path as a URI path: the raw bytes on Unix, UTF-8 with `/` separators and a
/// leading `/` before a drive letter on Windows.
#[cfg(unix)]
fn uri_path_bytes(path: &Path) -> Vec<u8> {
    path.as_os_str().as_bytes().to_vec()
}

/// The bytes of a path as a URI path: the raw bytes on Unix, UTF-8 with `/` separators and a
/// leading `/` before a drive letter on Windows.
#[cfg(not(unix))]
fn uri_path_bytes(path: &Path) -> Vec<u8> {
    windows_uri_path(&path.to_string_lossy()).into_bytes()
}

/// `C:\a\b` as the path of a file URI, `/C:/a/b`.
#[cfg_attr(unix, allow(dead_code))]
fn windows_uri_path(path: &str) -> String {
    let slashed = path.replace('\\', "/");
    let bytes = slashed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        format!("/{slashed}")
    } else {
        slashed
    }
}

/// The Windows path of a decoded file URI path `/C:/a/b`, `None` without a drive letter.
#[cfg_attr(unix, allow(dead_code))]
fn windows_path_of(uri_path: &str) -> Option<String> {
    let rest = uri_path.strip_prefix('/')?;
    let bytes = rest.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    let after = bytes.get(2).copied();
    if !drive || !(after.is_none() || after == Some(b'/')) {
        return None;
    }
    Some(rest.replace('/', "\\"))
}

/// A path from the decoded bytes of a URI path.
#[cfg(unix)]
fn path_from_uri_bytes(bytes: Vec<u8>) -> Option<PathBuf> {
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

/// A path from the decoded bytes of a URI path.
#[cfg(not(unix))]
fn path_from_uri_bytes(bytes: Vec<u8>) -> Option<PathBuf> {
    windows_path_of(&String::from_utf8(bytes).ok()?).map(PathBuf::from)
}

/// A `file://` URI for an absolute path, percent-encoding everything but unreserved bytes
/// and `/`.
pub(crate) fn file_uri(path: &Path) -> String {
    let mut out = String::from("file://");
    for b in uri_path_bytes(path) {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The local path of a `file:` URI (empty or `localhost` host), percent-decoded.
pub(crate) fn path_of_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.trim().strip_prefix("file://")?;
    let path = if rest.starts_with('/') {
        rest
    } else {
        rest.strip_prefix("localhost")?
    };
    if !path.starts_with('/') {
        return None;
    }
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else if bytes[i] == b'%' {
            return None;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    if out.contains(&0) {
        return None;
    }
    path_from_uri_bytes(out)
}

/// Paths in a `text/uri-list` (comments and non-file URIs skipped).
pub(crate) fn parse_uri_list(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(path_of_uri)
        .collect()
}

/// Paths in `x-special/gnome-copied-files` (`copy` or `cut`, then one URI per line).
pub(crate) fn parse_gnome_files(text: &str) -> Vec<PathBuf> {
    let mut lines = text.lines();
    match lines.next().map(str::trim) {
        Some("copy") | Some("cut") => lines.filter_map(path_of_uri).collect(),
        _ => Vec::new(),
    }
}

/// `text/uri-list` for paths.
pub(crate) fn uri_list(paths: &[PathBuf]) -> String {
    paths.iter().map(|p| file_uri(p) + "\r\n").collect()
}

/// `x-special/gnome-copied-files` for copied paths.
pub(crate) fn gnome_files(paths: &[PathBuf]) -> String {
    let mut out = String::from("copy");
    for p in paths {
        out.push('\n');
        out.push_str(&file_uri(p));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn uris_round_trip() {
        let odd = PathBuf::from("/home/u/Tải về/a b%#?.txt");
        let uri = file_uri(&odd);
        assert_eq!(
            uri,
            "file:///home/u/T%E1%BA%A3i%20v%E1%BB%81/a%20b%25%23%3F.txt"
        );
        assert_eq!(path_of_uri(&uri), Some(odd.clone()));
        assert_eq!(
            path_of_uri("file://localhost/tmp/x"),
            Some(PathBuf::from("/tmp/x"))
        );
        assert_eq!(path_of_uri("file://host/tmp/x"), None);
        assert_eq!(path_of_uri("http://x/y"), None);
        assert_eq!(path_of_uri("file:///bad%2"), None);
        assert_eq!(path_of_uri("file:///nul%00"), None);
    }

    #[test]
    fn windows_paths_in_uris() {
        assert_eq!(
            windows_uri_path(r"C:\Users\u\a b.txt"),
            "/C:/Users/u/a b.txt"
        );
        assert_eq!(windows_uri_path(r"D:\"), "/D:/");
        assert_eq!(
            windows_path_of("/C:/Users/u/a b.txt").as_deref(),
            Some(r"C:\Users\u\a b.txt")
        );
        assert_eq!(windows_path_of("/D:").as_deref(), Some("D:"));
        assert_eq!(windows_path_of("/home/u"), None);
        assert_eq!(windows_path_of("/C:x"), None);
        assert_eq!(windows_path_of("C:/x"), None);
    }

    #[cfg(unix)]
    #[test]
    fn lists_parse_both_formats() {
        let paths = vec![PathBuf::from("/a/1"), PathBuf::from("/b/é")];
        assert_eq!(parse_uri_list(&uri_list(&paths)), paths);
        assert_eq!(parse_gnome_files(&gnome_files(&paths)), paths);
        assert_eq!(
            parse_uri_list("# comment\nfile:///x\nhttps://e/\n"),
            vec![PathBuf::from("/x")]
        );
        assert!(parse_gnome_files("file:///x").is_empty());
        assert_eq!(gnome_files(&paths[..1]), "copy\nfile:///a/1");
    }
}
