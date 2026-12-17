//! Path helpers of the Linux host, following the rules of Foundation's file URLs so names and
//! extensions come out as on macOS, and the XDG user folders.

use std::io::Read;
use std::path::{Component, Path, PathBuf};

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// `path` with `.` and `..` components folded away, without touching the file system.
fn fold_dots(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push("/");
    }
    out
}

/// Last path component of a file URL made from `path`: relative paths resolve against the
/// working directory and `~` expands to the home directory.
pub(crate) fn file_url_last_path_component(path: &str) -> String {
    let expanded = if path == "~" {
        home().to_string_lossy().into_owned()
    } else if let Some(rest) = path.strip_prefix("~/") {
        home().join(rest).to_string_lossy().into_owned()
    } else {
        path.to_string()
    };
    if !expanded.starts_with('/') {
        let Ok(cwd) = std::env::current_dir() else {
            return String::new();
        };
        let full = fold_dots(&cwd.join(&expanded));
        return full
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/".into());
    }
    expanded
        .split('/')
        .rfind(|part| !part.is_empty())
        .unwrap_or("/")
        .to_string()
}

/// Extension of `dir/filename` as a file URL reports it (empty when there is none).
pub(crate) fn file_url_path_extension(_dir: &Path, filename: &str) -> String {
    let name = filename.rsplit('/').find(|p| !p.is_empty()).unwrap_or("");
    let Some(dot) = name.rfind('.') else {
        return String::new();
    };
    let (stem, ext) = (&name[..dot], &name[dot + 1..]);
    if ext.is_empty() || ext.contains(' ') || stem.chars().all(|c| c == '.') {
        return String::new();
    }
    ext.to_string()
}

/// Resolves symlinks and folds `.` and `..` the way a file URL does; a missing tail is kept.
pub fn resolve_canonical_path(path: &str) -> String {
    let folded = fold_dots(Path::new(path));
    // Resolve the longest existing prefix, then put the missing rest back.
    let mut existing = folded.clone();
    let mut rest = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(&existing) {
            let mut out = real;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return out.to_string_lossy().into_owned();
        }
        match (
            existing.file_name().map(|n| n.to_os_string()),
            existing.parent(),
        ) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent.to_path_buf();
            }
            _ => return folded.to_string_lossy().into_owned(),
        }
    }
}

/// The per-user folder for staged files: `$XDG_CACHE_HOME`, else `~/.cache`. Not `/tmp`,
/// which other users can write to.
pub fn scratch_folder() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(".cache"))
}

/// The value of `XDG_<key>_DIR` in `user-dirs.dirs`, with `$HOME` expanded.
fn user_dir_from(config: &str, key: &str, home: &Path) -> Option<PathBuf> {
    let wanted = format!("XDG_{key}_DIR=");
    for line in config.lines() {
        let line = line.trim();
        let Some(value) = line.strip_prefix(&wanted) else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        let path = if let Some(rest) = value.strip_prefix("$HOME") {
            let rest = rest.trim_start_matches('/');
            if rest.is_empty() {
                // `$HOME` itself means the folder is disabled.
                return None;
            }
            home.join(rest)
        } else if value.starts_with('/') {
            PathBuf::from(value)
        } else {
            return None;
        };
        return Some(path);
    }
    None
}

fn user_directory(key: &str, fallback: &str) -> PathBuf {
    let home = home();
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"))
        .join("user-dirs.dirs");
    let mut text = String::new();
    let from_config = std::fs::File::open(config)
        .and_then(|f| f.take(64 * 1024).read_to_string(&mut text))
        .ok()
        .and_then(|_| user_dir_from(&text, key, &home));
    let dir = from_config.unwrap_or_else(|| home.join(fallback));
    // A minimal system may not have the folder yet.
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// The user's Downloads folder (`XDG_DOWNLOAD_DIR`).
pub fn downloads_folder() -> PathBuf {
    user_directory("DOWNLOAD", "Downloads")
}

/// The user's Desktop folder (`XDG_DESKTOP_DIR`).
pub fn desktop_folder() -> PathBuf {
    user_directory("DESKTOP", "Desktop")
}

/// A new random UUID (version 4) in upper-case canonical form.
pub(crate) fn new_uuid_string() -> String {
    let mut b = [0u8; 16];
    let random = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b));
    if random.is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mixed = nanos.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u128::from(std::process::id());
        b = mixed.to_le_bytes();
    }
    b[6] = (b[6] & 0x0F) | 0x40;
    b[8] = (b[8] & 0x3F) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02X}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_dirs_file_is_read() {
        let home = Path::new("/home/u");
        let text = "# comment\nXDG_DESKTOP_DIR=\"$HOME/Bureau\"\nXDG_DOWNLOAD_DIR=\"/data/dl\"\n\
                    XDG_MUSIC_DIR=\"$HOME/\"\n";
        assert_eq!(
            user_dir_from(text, "DESKTOP", home),
            Some(PathBuf::from("/home/u/Bureau"))
        );
        assert_eq!(
            user_dir_from(text, "DOWNLOAD", home),
            Some(PathBuf::from("/data/dl"))
        );
        assert_eq!(user_dir_from(text, "MUSIC", home), None);
        assert_eq!(user_dir_from(text, "VIDEOS", home), None);
    }

    #[test]
    fn dots_fold_and_missing_tails_survive() {
        assert_eq!(fold_dots(Path::new("/a/./b/../c")), PathBuf::from("/a/c"));
        assert_eq!(fold_dots(Path::new("/..")), PathBuf::from("/"));
        assert_eq!(resolve_canonical_path("/"), "/");
    }
}
