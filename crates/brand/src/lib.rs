//! Names and identifiers of the app. Change them here and nowhere else.

/// Name shown to the user.
pub const APP_NAME: &str = "Polter";
/// Name of the command-line program.
pub const CLI_NAME: &str = "polter";
/// macOS bundle identifier.
pub const BUNDLE_ID: &str = "dev.polter.host";
/// Label of the privileged input helper's launch daemon.
pub const DAEMON_LABEL: &str = "dev.polter.host.daemon";
/// Folder under `~/Library/Application Support/` that holds the settings.
pub const SETTINGS_DIR_NAME: &str = "Polter";
/// Folder under `$XDG_CONFIG_HOME` (default `~/.config`) that holds the settings on Linux.
pub const CONFIG_DIR_NAME: &str = "polter";
/// TCP port of the web viewer and API.
pub const DEFAULT_PORT: u16 = 7443;

pub mod icon;
