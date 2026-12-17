//! Small system services on Linux: computer name, device type, versions and the user service.

use std::path::PathBuf;
use std::sync::OnceLock;

/// Name of the systemd user unit the packages install.
pub const SERVICE_UNIT: &str = "polter.service";

/// The computer's pretty name (`/etc/machine-info`), else its host name.
pub fn computer_name() -> Option<String> {
    let pretty = std::fs::read_to_string("/etc/machine-info")
        .ok()
        .and_then(|text| shell_value(&text, "PRETTY_HOSTNAME"));
    pretty.or_else(host_name).filter(|n| !n.is_empty())
}

fn host_name() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is valid for its whole length; gethostname writes at most that much.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return None;
    }
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    Some(String::from_utf8_lossy(&buf[..end]).into_owned())
}

/// Name reported to viewers and peers: the computer name, else "Linux".
pub fn mac_name() -> String {
    computer_name().unwrap_or_else(|| "Linux".to_string())
}

/// "laptop" when the computer has a battery, else "desktop".
pub fn this_mac_kind() -> &'static str {
    static KIND: OnceLock<&'static str> = OnceLock::new();
    KIND.get_or_init(|| {
        let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") else {
            return "desktop";
        };
        let battery = entries.flatten().any(|e| {
            std::fs::read_to_string(e.path().join("type")).is_ok_and(|t| t.trim() == "Battery")
        });
        if battery {
            "laptop"
        } else {
            "desktop"
        }
    })
}

/// Release version baked in at build time (the macOS bundle version), if known.
pub fn bundle_version() -> Option<String> {
    option_env!("POLTER_VERSION")
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

/// Version shown to viewers and the CLI: the release version, else "dev".
pub fn host_version() -> String {
    bundle_version().unwrap_or_else(|| "dev".to_string())
}

/// The distribution's name and version (`PRETTY_NAME` of os-release), else "Linux".
pub fn os_version_string() -> String {
    ["/etc/os-release", "/usr/lib/os-release"]
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok())
        .and_then(|text| shell_value(&text, "PRETTY_NAME"))
        .unwrap_or_else(|| "Linux".to_string())
}

/// CPU architecture name.
pub fn arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else {
        "unknown"
    }
}

/// Value of `KEY=value` in a shell-style file, without quotes.
pub fn shell_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let rest = line.trim().strip_prefix(key)?.strip_prefix('=')?;
        let value = rest.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(value);
        Some(value.to_string())
    })
}

fn config_home() -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(v) if std::path::Path::new(&v).is_absolute() => PathBuf::from(v),
        _ => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"),
    }
}

/// Whether the user service starts with the session (enabled under a target's `.wants`).
pub fn starts_at_login() -> bool {
    let units = config_home().join("systemd/user");
    ["default.target.wants", "graphical-session.target.wants"]
        .iter()
        .any(|wants| units.join(wants).join(SERVICE_UNIT).exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_release_values_lose_their_quotes() {
        let text = "NAME=\"Ubuntu\"\nPRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\nID=ubuntu\nX='a b'\n";
        assert_eq!(
            shell_value(text, "PRETTY_NAME").as_deref(),
            Some("Ubuntu 24.04.1 LTS")
        );
        assert_eq!(shell_value(text, "ID").as_deref(), Some("ubuntu"));
        assert_eq!(shell_value(text, "X").as_deref(), Some("a b"));
        assert_eq!(shell_value(text, "PRETTY"), None);
    }
}
