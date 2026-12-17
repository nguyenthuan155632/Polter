//! File lists on the clipboard: `text/uri-list` and GNOME's `x-special/gnome-copied-files`.

use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

/// A `file://` URI for an absolute path, percent-encoding everything but unreserved bytes
/// and `/`.
pub(crate) fn file_uri(path: &Path) -> String {
    let mut out = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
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
    Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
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
