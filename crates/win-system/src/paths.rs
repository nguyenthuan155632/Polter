//! Known folders and the Windows rules for names that come from a viewer.
//!
//! Win32 quietly rewrites some names: it drops trailing dots and spaces (`a.` is `a`), opens a
//! device for the reserved names in any folder and with any extension (`nul.txt`, `COM1 .log`),
//! reads `name:stream` as an alternate data stream, and treats names that differ only in case
//! as the same file. Each of these could write somewhere other than asked, so names are checked
//! against all of them before any file is created.

use std::path::{Path, PathBuf};

use windows_sys::core::GUID;
use windows_sys::Win32::Globalization::CompareStringOrdinal;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Downloads, FOLDERID_LocalAppData, FOLDERID_RoamingAppData,
    SHGetKnownFolderPath,
};

use crate::wide::{from_wide_ptr, to_wide};

/// Deepest relative upload path, in segments.
pub const REL_DEPTH_LIMIT: usize = 32;
/// Longest relative upload path, in UTF-8 bytes after decoding.
pub const REL_PATH_LIMIT: usize = 1024;
/// Longest path segment, in UTF-16 units (the NTFS limit is 255).
pub const SEGMENT_LIMIT: usize = 240;

/// The path of a known folder (`FOLDERID_*`), `None` when the system has none.
pub fn known_folder_path(id: &GUID) -> Option<PathBuf> {
    let mut ptr: *mut u16 = std::ptr::null_mut();
    // SAFETY: `id` is a valid GUID; on success the returned string is freed with CoTaskMemFree
    // (also on failure, as the documentation requires).
    unsafe {
        let hr = SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut ptr);
        let path = if hr >= 0 {
            Some(from_wide_ptr(ptr))
        } else {
            None
        };
        CoTaskMemFree(ptr as *const _);
        path.filter(|p| !p.is_empty()).map(PathBuf::from)
    }
}

fn profile_fallback(name: &str) -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\"))
        .join(name)
}

/// The user's Downloads folder (wherever it was moved to).
pub fn downloads_folder() -> PathBuf {
    known_folder_path(&FOLDERID_Downloads).unwrap_or_else(|| profile_fallback("Downloads"))
}

/// The user's Desktop folder (OneDrive redirection included).
pub fn desktop_folder() -> PathBuf {
    known_folder_path(&FOLDERID_Desktop).unwrap_or_else(|| profile_fallback("Desktop"))
}

/// The roaming application data folder (`%APPDATA%`).
pub fn roaming_app_data() -> PathBuf {
    known_folder_path(&FOLDERID_RoamingAppData)
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))
        .unwrap_or_else(|| profile_fallback(r"AppData\Roaming"))
}

/// The local application data folder (`%LOCALAPPDATA%`).
pub fn local_app_data() -> PathBuf {
    known_folder_path(&FOLDERID_LocalAppData)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
        .unwrap_or_else(|| profile_fallback(r"AppData\Local"))
}

/// The per-user temporary folder.
pub fn scratch_folder() -> PathBuf {
    std::env::temp_dir()
}

/// Whether `name` (one path segment) is a reserved device name: CON, PRN, AUX, NUL, COM0-9,
/// LPT0-9 (also with superscript ¹²³), CONIN$, CONOUT$, CLOCK$, in any case, with any
/// extension, and with spaces or dots before the extension.
pub fn is_reserved_name(name: &str) -> bool {
    let trimmed = name.trim_end_matches([' ', '.']);
    let base = trimmed
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ');
    let upper = base.to_uppercase();
    match upper.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$" => true,
        _ => {
            let mut chars = upper.chars();
            let head: String = chars.by_ref().take(3).collect();
            let rest: Vec<char> = chars.collect();
            (head == "COM" || head == "LPT")
                && rest.len() == 1
                && (rest[0].is_ascii_digit() || matches!(rest[0], '¹' | '²' | '³'))
        }
    }
}

/// Characters Windows does not allow in a name (`:` would also name a data stream).
fn bad_char(c: char) -> bool {
    (c as u32) < 0x20
        || matches!(
            c,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\u{7f}'
        )
}

/// Whether `segment` can be used as one file or folder name exactly as given.
pub fn is_safe_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment.encode_utf16().count() <= SEGMENT_LIMIT
        && !segment.ends_with([' ', '.'])
        && !segment.chars().any(bad_char)
        && !is_reserved_name(segment)
}

/// Splits a relative upload path (`/`-separated, already percent-decoded) into segments that are
/// each safe on Windows, or `None`. Rejects absolute, drive (`C:`), UNC (`//server`), device
/// (`\\?\`, `\\.\`) and stream (`a:b`) paths, backslashes, `.` and `..`, reserved names,
/// trailing dots and spaces, and paths that are too long or too deep.
pub fn safe_rel_path(path: &str) -> Option<Vec<String>> {
    if path.is_empty()
        || path.len() > REL_PATH_LIMIT
        || path.starts_with('/')
        || path.ends_with('/')
    {
        return None;
    }
    let pieces: Vec<&str> = path.split('/').collect();
    if pieces.len() > REL_DEPTH_LIMIT {
        return None;
    }
    pieces
        .into_iter()
        .map(|s| is_safe_segment(s).then(|| s.to_string()))
        .collect()
}

/// Turns any name into one safe file name: keeps the part after the last `/` or `\`, replaces
/// forbidden characters with `_`, drops trailing dots and spaces, prefixes reserved names with
/// `_`, and shortens names over the length limit while keeping the extension. Falls back to
/// `file-<unix seconds>` when nothing is left.
pub fn tame_filename(raw: &str) -> String {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let replaced: String = last
        .chars()
        .map(|c| if bad_char(c) { '_' } else { c })
        .collect();
    let mut name = replaced.trim().trim_end_matches(['.', ' ']).to_string();
    if is_reserved_name(&name) {
        name.insert(0, '_');
    }
    if name.encode_utf16().count() > SEGMENT_LIMIT {
        let (stem, ext) = split_extension(&name);
        let ext = if ext.encode_utf16().count() < 20 {
            ext
        } else {
            ""
        };
        let room = SEGMENT_LIMIT - ext.encode_utf16().count() - usize::from(!ext.is_empty());
        let mut kept = String::new();
        for c in stem.chars() {
            if kept.encode_utf16().count() + c.len_utf16() > room {
                break;
            }
            kept.push(c);
        }
        let kept = kept.trim_end_matches(['.', ' ']).to_string();
        name = if ext.is_empty() {
            kept
        } else {
            format!("{kept}.{ext}")
        };
    }
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.starts_with('.') && name.trim_start_matches('.').is_empty()
    {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        return format!("file-{secs}");
    }
    name
}

/// `(stem, extension)` of a file name; a leading dot alone does not start an extension.
pub fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    }
}

/// Whether two names are the same file name to Windows (ordinal, case-insensitive, with the
/// file system's upper-case table rather than the user's locale).
pub fn names_equal(a: &str, b: &str) -> bool {
    let wa: Vec<u16> = a.encode_utf16().collect();
    let wb: Vec<u16> = b.encode_utf16().collect();
    let (Ok(la), Ok(lb)) = (i32::try_from(wa.len()), i32::try_from(wb.len())) else {
        return false;
    };
    // SAFETY: both buffers are passed with their lengths.
    unsafe { CompareStringOrdinal(wa.as_ptr(), la, wb.as_ptr(), lb, 1) == 2 }
}

/// `path` in the `\\?\` form that lifts the 260-character limit for the calls that take a raw
/// path (the standard library adds it on its own). UNC paths become `\\?\UNC\server\share`.
pub fn long_path(path: &Path) -> Vec<u16> {
    let text = path.as_os_str().to_string_lossy();
    let full = if text.starts_with(r"\\?\") || text.starts_with(r"\\.\") {
        text.into_owned()
    } else if let Some(unc) = text.strip_prefix(r"\\") {
        format!(r"\\?\UNC\{unc}")
    } else {
        format!(r"\\?\{text}")
    };
    to_wide(full)
}

/// Whether `path` is a device path, a UNC path or names a data stream; such paths never come
/// from a viewer for a destination folder.
pub fn is_special_path(path: &str) -> bool {
    let p = path.replace('/', "\\");
    if p.starts_with(r"\\") {
        return true;
    }
    // A colon is only allowed as the drive separator of `X:\`.
    let rest = match p.as_bytes() {
        [d, b':', b'\\', ..] if d.is_ascii_alphabetic() => &p[3..],
        _ => return true,
    };
    rest.contains(':')
        || rest
            .split('\\')
            .any(|seg| !seg.is_empty() && is_reserved_name(seg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_names_in_every_spelling() {
        for name in [
            "CON",
            "con",
            "Nul",
            "nul.txt",
            "NUL.tar.gz",
            "COM1",
            "com9.log",
            "LPT3",
            "lpt¹",
            "COM²",
            "AUX .txt",
            "aux.",
            "prn  ",
            "CONIN$",
            "conout$.x",
            "CLOCK$",
            "COM0",
            "LPT0",
        ] {
            assert!(is_reserved_name(name), "{name}");
            assert!(!is_safe_segment(name), "{name}");
        }
        for name in [
            "CONSOLE", "nully", "COM10", "LPT", "com", "my con", "a.con", "COMA",
        ] {
            assert!(!is_reserved_name(name), "{name}");
        }
    }

    #[test]
    fn unsafe_segments() {
        for seg in [
            "",
            ".",
            "..",
            "a.",
            "a ",
            "a. .",
            "a:b",
            "file.txt:secret",
            "a<b",
            "a>b",
            "a\"b",
            "a|b",
            "a?b",
            "a*b",
            "a\\b",
            "a\u{1}b",
            "a\u{7f}",
        ] {
            assert!(!is_safe_segment(seg), "{seg:?}");
        }
        for seg in [
            ".hidden",
            "Tài liệu",
            "a b",
            "a.b.c",
            "😀.png",
            "#&()[]{};',=+~`!@$%^",
        ] {
            assert!(is_safe_segment(seg), "{seg:?}");
        }
        assert!(is_safe_segment(&"é".repeat(240)));
        assert!(!is_safe_segment(&"é".repeat(241)));
        assert!(!is_safe_segment(&"😀".repeat(121)));
    }

    #[test]
    fn relative_paths() {
        assert_eq!(
            safe_rel_path("Ảnh/2024/a.jpg"),
            Some(vec!["Ảnh".into(), "2024".into(), "a.jpg".into()])
        );
        for p in [
            "",
            "/a",
            "a/",
            "a//b",
            "C:/x",
            "C:x",
            "//server/share/x",
            r"\\?\C:\x",
            r"\\.\PhysicalDrive0",
            "a\\b",
            "a/../b",
            "./a",
            "a/CON/b",
            "a/b./c",
            "a/b /c",
            "a/x:stream",
            "nul",
        ] {
            assert_eq!(safe_rel_path(p), None, "{p:?}");
        }
        assert!(safe_rel_path(&vec!["a"; 32].join("/")).is_some());
        assert!(safe_rel_path(&vec!["a"; 33].join("/")).is_none());
    }

    #[test]
    fn taming_names() {
        assert_eq!(tame_filename("photo.jpg"), "photo.jpg");
        assert_eq!(tame_filename(r"C:\Users\x\evil.exe"), "evil.exe");
        assert_eq!(tame_filename("../../a.txt"), "a.txt");
        assert_eq!(tame_filename("a:b.txt"), "a_b.txt");
        assert_eq!(tame_filename("what?.txt"), "what_.txt");
        assert_eq!(tame_filename("name. . "), "name");
        assert_eq!(tame_filename("CON"), "_CON");
        assert_eq!(tame_filename("nul.txt"), "_nul.txt");
        assert_eq!(tame_filename("  Tài liệu.docx  "), "Tài liệu.docx");
        assert!(tame_filename("").starts_with("file-"));
        assert!(tame_filename("...").starts_with("file-"));
        assert!(tame_filename("/").starts_with("file-"));
        let long = format!("{}.pdf", "ệ".repeat(300));
        let tamed = tame_filename(&long);
        assert!(tamed.ends_with(".pdf") && tamed.encode_utf16().count() <= SEGMENT_LIMIT);
        assert!(is_safe_segment(&tamed));
        for raw in ["COM1.txt", "a\u{0}b", "x*y", "LPT¹ .x", " . "] {
            assert!(is_safe_segment(&tame_filename(raw)), "{raw:?}");
        }
    }

    #[test]
    fn extensions() {
        assert_eq!(split_extension("a.tar.gz"), ("a.tar", "gz"));
        assert_eq!(split_extension(".bashrc"), (".bashrc", ""));
        assert_eq!(split_extension("noext"), ("noext", ""));
        assert_eq!(split_extension("dot."), ("dot.", ""));
    }

    #[test]
    fn case_insensitive_names() {
        assert!(names_equal("Report.PDF", "report.pdf"));
        assert!(names_equal("ẢNH", "ảnh"));
        assert!(names_equal("ΣΊΣΥΦΟΣ", "σίσυφοσ"));
        assert!(!names_equal("a", "b"));
        assert!(!names_equal("e", "é"));
    }

    #[test]
    fn special_paths() {
        assert!(is_special_path(r"\\server\share"));
        assert!(is_special_path(r"\\?\C:\x"));
        assert!(is_special_path(r"\\.\COM1"));
        assert!(is_special_path(r"C:\x\file.txt:stream"));
        assert!(is_special_path(r"C:\x\nul"));
        assert!(is_special_path("relative"));
        assert!(!is_special_path(r"C:\Users\me\Downloads"));
        assert!(!is_special_path("D:/Data"));
        assert_eq!(
            crate::wide::from_wide(&long_path(Path::new(r"\\srv\share\a"))),
            r"\\?\UNC\srv\share\a"
        );
        assert_eq!(
            crate::wide::from_wide(&long_path(Path::new(r"C:\a"))),
            r"\\?\C:\a"
        );
    }

    #[test]
    fn known_folders_exist() {
        for p in [
            downloads_folder(),
            desktop_folder(),
            roaming_app_data(),
            local_app_data(),
        ] {
            assert!(p.is_absolute(), "{p:?}");
        }
    }
}
