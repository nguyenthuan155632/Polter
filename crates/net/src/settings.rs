//! Settings file (`settings.json`): serialized read-modify-write of a JSON object.
//!
//! The file is written pretty-printed with sorted keys, atomically (temporary file and
//! rename).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use polter_brand::{CLI_NAME, SETTINGS_DIR_NAME};
use polter_json::{Object, WriteOptions};

use crate::direct_network::DirectNetworkConfig;

static LOCK: Mutex<()> = Mutex::new(());

/// Name of the environment variable that overrides the settings path (`<CLI>_SETTINGS_PATH`).
pub fn settings_path_env_var() -> String {
    format!("{}_SETTINGS_PATH", CLI_NAME.to_ascii_uppercase())
}

/// Settings path: the override variable if set and non-empty, else
/// `~/Library/Application Support/<SETTINGS_DIR_NAME>/settings.json`.
pub fn default_path() -> PathBuf {
    if let Ok(value) = std::env::var(settings_path_env_var()) {
        if !value.is_empty() {
            return PathBuf::from(value);
        }
    }
    home_dir()
        .join("Library/Application Support")
        .join(SETTINGS_DIR_NAME)
        .join("settings.json")
}

fn home_dir() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(h) if !h.is_empty() => PathBuf::from(h),
        _ => PathBuf::from("/"),
    }
}

/// Direct-mode settings; defaults when missing or invalid, port 0 replaced by the default port.
pub fn load_direct_network(path: &Path) -> DirectNetworkConfig {
    let root = read_dictionary(path);
    let Some(mut decoded) = root
        .object("directNetwork")
        .and_then(DirectNetworkConfig::from_object)
    else {
        return DirectNetworkConfig::default();
    };
    if decoded.port == 0 {
        decoded.port = DirectNetworkConfig::DEFAULT_PORT;
    }
    decoded
}

/// Stores direct-mode settings under `directNetwork`.
pub fn save_direct_network(config: &DirectNetworkConfig, path: &Path) -> io::Result<()> {
    update(path, |root| {
        root.insert("directNetwork", config.to_object());
    })
}

/// Reads, mutates and writes the settings object under the store lock.
pub fn update(path: &Path, mutate: impl FnOnce(&mut Object)) -> io::Result<()> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut root = read_dictionary_unlocked(path);
    mutate(&mut root);
    write_dictionary_unlocked(&root, path)
}

/// The settings object; empty if the file is missing or not a JSON object.
pub fn read_dictionary(path: &Path) -> Object {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    read_dictionary_unlocked(path)
}

/// Replaces the settings object.
pub fn write_dictionary(dict: &Object, path: &Path) -> io::Result<()> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    write_dictionary_unlocked(dict, path)
}

fn read_dictionary_unlocked(path: &Path) -> Object {
    std::fs::read(path)
        .ok()
        .and_then(|data| polter_json::parse_object(&data))
        .unwrap_or_default()
}

fn write_dictionary_unlocked(dict: &Object, path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let value = polter_json::Value::Object(dict.clone());
    let data = polter_json::to_vec_with(&value, WriteOptions::pretty_sorted())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    write_atomic(path, &data)
}

fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = path.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));
    if let Err(e) = std::fs::write(&tmp, data) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}
