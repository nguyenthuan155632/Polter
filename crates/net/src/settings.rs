//! Settings file (`settings.json`): serialized read-modify-write of a JSON object.
//!
//! The file is written pretty-printed with sorted keys, atomically (a new temporary file, synced,
//! then renamed over the old one) and readable by the owner only (mode 0600), because it holds
//! the direct-mode token and the screen-sharing portal's restore token.
//!
//! Location: `~/Library/Application Support/<SETTINGS_DIR_NAME>/settings.json` on macOS,
//! `$XDG_CONFIG_HOME/<CONFIG_DIR_NAME>/settings.json` (default `~/.config/...`) on Linux,
//! `%APPDATA%\<SETTINGS_DIR_NAME>\settings.json` on Windows (folder and file readable by the user
//! only, through their DACL); the `<CLI>_SETTINGS_PATH` variable overrides all of them.

use std::fmt;
#[cfg(unix)]
use std::fs::DirBuilder;
use std::fs::{File, OpenOptions};
use std::io;
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use polter_brand::CLI_NAME;
use polter_json::{Object, WriteOptions};

use crate::direct::LanAccess;

static LOCK: Mutex<()> = Mutex::new(());

/// Holds the process-wide lock and, across processes (the CLI and the running host), an
/// exclusive lock on `<settings file>.lock`. The settings file itself is replaced by rename on
/// every write, so it cannot carry the lock.
struct FileGuard {
    _file: Option<File>,
    _process: std::sync::MutexGuard<'static, ()>,
}

fn lock_file(path: &Path) -> FileGuard {
    let process = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    let lock_path = PathBuf::from(name);
    if let Some(parent) = lock_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let _ = create_private_dir(parent);
    }
    // Without a lock file (read-only folder) the process lock still serializes this process;
    // a write there fails on its own.
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    options.mode(0o600);
    let file = options.open(&lock_path).ok().filter(|f| f.lock().is_ok());
    FileGuard {
        _file: file,
        _process: process,
    }
}

/// Key of the desktop portal's restore token (Linux). It is a secret: callers must never log it
/// or return it over the HTTP API.
pub const PORTAL_RESTORE_TOKEN_KEY: &str = "portalRestoreToken";

/// Keys whose values are secrets that must not leave the host; see [`without_secrets`].
pub const SECRET_KEYS: [&str; 1] = [PORTAL_RESTORE_TOKEN_KEY];

/// Name of the environment variable that overrides the settings path (`<CLI>_SETTINGS_PATH`).
pub fn settings_path_env_var() -> String {
    format!("{}_SETTINGS_PATH", CLI_NAME.to_ascii_uppercase())
}

/// Settings path: the override variable if set and non-empty, else the system's location
/// (see the module documentation).
pub fn default_path() -> PathBuf {
    if let Ok(value) = std::env::var(settings_path_env_var()) {
        if !value.is_empty() {
            return PathBuf::from(value);
        }
    }
    system_settings_dir().join("settings.json")
}

#[cfg(target_os = "macos")]
fn system_settings_dir() -> PathBuf {
    home_dir()
        .join("Library/Application Support")
        .join(polter_brand::SETTINGS_DIR_NAME)
}

/// `$XDG_CONFIG_HOME` when it is an absolute path (the XDG rule for relative values is to
/// ignore them), else `~/.config`.
#[cfg(target_os = "linux")]
fn system_settings_dir() -> PathBuf {
    let base = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(v) if Path::new(&v).is_absolute() => PathBuf::from(v),
        _ => home_dir().join(".config"),
    };
    base.join(polter_brand::CONFIG_DIR_NAME)
}

/// `%APPDATA%\<SETTINGS_DIR_NAME>`.
#[cfg(target_os = "windows")]
fn system_settings_dir() -> PathBuf {
    polter_win_system::settings::settings_dir()
}

#[cfg(unix)]
fn home_dir() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(h) if !h.is_empty() => PathBuf::from(h),
        _ => PathBuf::from("/"),
    }
}

/// A settings file. Every access holds the settings lock (within the process and, through a
/// lock file, across processes), so stores on the same file never lose each other's updates. `Debug` shows the path only, never the contents.
#[derive(Clone, PartialEq, Eq)]
pub struct SettingsStore {
    path: PathBuf,
}

impl fmt::Debug for SettingsStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SettingsStore")
            .field("path", &self.path)
            .finish()
    }
}

impl Default for SettingsStore {
    fn default() -> Self {
        Self::new(default_path())
    }
}

impl SettingsStore {
    /// Store on `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        SettingsStore { path: path.into() }
    }

    /// Path of the file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The settings object; empty if the file is missing or not a JSON object.
    pub fn read_object(&self) -> Object {
        read_object(&self.path)
    }

    /// Reads, mutates and writes the settings object under the lock.
    pub fn update(&self, mutate: impl FnOnce(&mut Object)) -> io::Result<()> {
        update(&self.path, mutate)
    }

    /// Replaces the settings object.
    pub fn replace(&self, dict: &Object) -> io::Result<()> {
        store_plist(dict, &self.path)
    }

    /// A string value, `None` when missing or not a string.
    pub fn string(&self, key: &str) -> Option<String> {
        self.read_object().str(key).map(str::to_owned)
    }

    /// Stores a string value, or removes the key for `None`.
    pub fn set_string(&self, key: &str, value: Option<&str>) -> io::Result<()> {
        self.update(|root| {
            match value {
                Some(v) => root.insert(key, v),
                None => root.remove(key),
            };
        })
    }

    /// Direct-mode settings (see [`read_direct`]).
    pub fn read_direct(&self) -> LanAccess {
        read_direct(&self.path)
    }

    /// Stores direct-mode settings (see [`write_direct`]).
    pub fn write_direct(&self, config: &LanAccess) -> io::Result<()> {
        write_direct(config, &self.path)
    }

    /// The desktop portal's restore token, an opaque secret; `None` when none is saved.
    pub fn portal_restore_token(&self) -> Option<String> {
        self.string(PORTAL_RESTORE_TOKEN_KEY)
            .filter(|t| !t.is_empty())
    }

    /// Saves the portal's restore token, or forgets it for `None` or an empty token.
    pub fn set_portal_restore_token(&self, token: Option<&str>) -> io::Result<()> {
        self.set_string(PORTAL_RESTORE_TOKEN_KEY, token.filter(|t| !t.is_empty()))
    }
}

/// Copy of `dict` without the keys in [`SECRET_KEYS`], for anything that leaves the host.
pub fn without_secrets(dict: &Object) -> Object {
    let mut out = dict.clone();
    for key in SECRET_KEYS {
        out.remove(key);
    }
    out
}

/// Direct-mode settings; defaults when missing or invalid, port 0 replaced by the default port.
pub fn read_direct(path: &Path) -> LanAccess {
    let root = read_object(path);
    let Some(mut decoded) = root
        .object("directNetwork")
        .and_then(LanAccess::from_object)
    else {
        return LanAccess::default();
    };
    if decoded.port == 0 {
        decoded.port = LanAccess::STANDARD_PORT;
    }
    decoded
}

/// Stores direct-mode settings under `directNetwork`.
pub fn write_direct(config: &LanAccess, path: &Path) -> io::Result<()> {
    update(path, |root| {
        root.insert("directNetwork", config.to_object());
    })
}

/// Reads, mutates and writes the settings object under the store lock.
pub fn update(path: &Path, mutate: impl FnOnce(&mut Object)) -> io::Result<()> {
    let _guard = lock_file(path);
    let mut root = load_plist_raw(path);
    mutate(&mut root);
    store_plist_raw(&root, path)
}

/// The settings object; empty if the file is missing or not a JSON object.
pub fn read_object(path: &Path) -> Object {
    let _guard = lock_file(path);
    load_plist_raw(path)
}

/// Replaces the settings object.
pub fn store_plist(dict: &Object, path: &Path) -> io::Result<()> {
    let _guard = lock_file(path);
    store_plist_raw(dict, path)
}

fn load_plist_raw(path: &Path) -> Object {
    std::fs::read(path)
        .ok()
        .and_then(|data| polter_json::parse_object(&data))
        .unwrap_or_default()
}

fn store_plist_raw(dict: &Object, path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            // New folders are private; an existing folder keeps its mode.
            create_private_dir(parent)?;
        }
    }
    let value = polter_json::Value::Object(dict.clone());
    let data = polter_json::to_vec_with(&value, WriteOptions::pretty_sorted())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    write_atomic(path, &data)
}

/// Creates `dir` and missing parents; new folders are owner-only (mode 0700).
#[cfg(unix)]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

/// Creates `dir` and missing parents with a DACL that grants the user alone access.
#[cfg(target_os = "windows")]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    polter_win_system::settings::create_private_dir(dir)
}

/// Writes `data` to a new user-only file next to `path`, flushes it and moves it over `path`
/// (`MoveFileExW` with write-through).
#[cfg(target_os = "windows")]
fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    polter_win_system::settings::write_private_atomic(path, data)
}

/// Writes `data` to a new owner-only temporary file next to `path`, syncs it and renames it over
/// `path`. `create_new` refuses a planted file or link at the temporary name.
#[cfg(unix)]
fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let leaf_text = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = path.with_file_name(format!(".{leaf_text}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| {
            f.write_all(data)?;
            f.sync_all()
        });
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    // Make the rename itself durable; failure only weakens crash safety.
    if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
    }
    Ok(())
}
