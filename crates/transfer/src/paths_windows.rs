//! Path helpers of the Windows host: the known folders of `polter-win-system`, and names and
//! extensions with the same rules as the other systems, `\` counting as a separator.

use std::path::{Component, Path, PathBuf};

/// Last component of `path` (`/` or `\` separated); a relative path resolves against the
/// working directory.
pub(crate) fn file_url_last_path_component(path: &str) -> String {
    let full = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        let Ok(cwd) = std::env::current_dir() else {
            return String::new();
        };
        cwd.join(path)
    };
    let mut last = None;
    for part in full.components() {
        match part {
            Component::Normal(name) => last = Some(name.to_string_lossy().into_owned()),
            Component::ParentDir => last = None,
            _ => {}
        }
    }
    last.unwrap_or_else(|| "\\".into())
}

/// Extension of `dir/filename` as a file URL reports it (empty when there is none).
pub(crate) fn file_url_path_extension(_dir: &Path, filename: &str) -> String {
    let name = filename
        .rsplit(['/', '\\'])
        .find(|p| !p.is_empty())
        .unwrap_or("");
    let Some(dot) = name.rfind('.') else {
        return String::new();
    };
    let (stem, ext) = (&name[..dot], &name[dot + 1..]);
    if ext.is_empty() || ext.contains(' ') || stem.chars().all(|c| c == '.') {
        return String::new();
    }
    ext.to_string()
}

/// Resolves links and `.`/`..` of an existing path, without the `\\?\` prefix Windows adds;
/// a path that does not exist is returned as given.
pub fn resolve_canonical_path(path: &str) -> String {
    match std::fs::canonicalize(path) {
        Ok(real) => {
            let text = real.to_string_lossy().into_owned();
            match text.strip_prefix(r"\\?\") {
                Some(rest) if !rest.starts_with("UNC\\") => rest.to_string(),
                _ => text,
            }
        }
        Err(_) => path.to_string(),
    }
}

/// The per-user folder for staged files (`%TEMP%`, which only its user may read).
pub fn scratch_folder() -> PathBuf {
    polter_win_system::paths::scratch_folder()
}

/// The user's Downloads folder.
pub fn downloads_folder() -> PathBuf {
    let dir = polter_win_system::paths::downloads_folder();
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// The user's Desktop folder.
pub fn desktop_folder() -> PathBuf {
    polter_win_system::paths::desktop_folder()
}

/// A new random UUID (version 4) in upper-case canonical form.
pub(crate) fn new_uuid_string() -> String {
    let mut b = [0u8; 16];
    if !polter_win_system::random::fill_random(&mut b) {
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
