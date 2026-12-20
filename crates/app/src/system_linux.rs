//! Small system services on Linux and Windows: computer name, device type, versions and the
//! start at login (the systemd user service on Linux, the `Run` key on Windows).

#[cfg(target_os = "linux")]
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::sync::OnceLock;

/// Name of the systemd user unit the packages install.
#[cfg(target_os = "linux")]
pub const SERVICE_UNIT: &str = "polter.service";

/// The computer's name (`COMPUTERNAME`).
#[cfg(target_os = "windows")]
pub fn computer_name() -> Option<String> {
    std::env::var("COMPUTERNAME").ok().filter(|n| !n.is_empty())
}

/// Name reported to viewers and peers: the computer name, else "Windows".
#[cfg(target_os = "windows")]
pub fn mac_name() -> String {
    computer_name().unwrap_or_else(|| "Windows".to_string())
}

/// Always "desktop": the Windows host does not look for a battery yet.
#[cfg(target_os = "windows")]
pub fn this_mac_kind() -> &'static str {
    "desktop"
}

/// "Windows"; the version is not read yet.
#[cfg(target_os = "windows")]
pub fn os_version_string() -> String {
    "Windows".to_string()
}

/// Whether the host starts at logon (an entry under the user's `Run` key).
#[cfg(target_os = "windows")]
pub fn starts_at_login() -> bool {
    polter_win_system::run::starts_at_logon()
}

/// The computer's pretty name (`/etc/machine-info`), else its host name.
#[cfg(target_os = "linux")]
pub fn computer_name() -> Option<String> {
    let pretty = std::fs::read_to_string("/etc/machine-info")
        .ok()
        .and_then(|text| shell_value(&text, "PRETTY_HOSTNAME"));
    pretty.or_else(host_name).filter(|n| !n.is_empty())
}

#[cfg(target_os = "linux")]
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
#[cfg(target_os = "linux")]
pub fn mac_name() -> String {
    computer_name().unwrap_or_else(|| "Linux".to_string())
}

/// "laptop" when the computer has a battery, else "desktop".
#[cfg(target_os = "linux")]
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
#[cfg(target_os = "linux")]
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
#[cfg_attr(target_os = "windows", allow(dead_code))]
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

#[cfg(target_os = "linux")]
fn config_home() -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(v) if std::path::Path::new(&v).is_absolute() => PathBuf::from(v),
        _ => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"),
    }
}

/// Whether the user service starts with the session (enabled under a target's `.wants`).
#[cfg(target_os = "linux")]
pub fn starts_at_login() -> bool {
    let units = config_home().join("systemd/user");
    ["default.target.wants", "graphical-session.target.wants"]
        .iter()
        .any(|wants| units.join(wants).join(SERVICE_UNIT).exists())
}

/// Why starting with the session cannot be turned on or off: the user service is not
/// installed.
#[cfg(target_os = "linux")]
pub fn login_problem() -> Option<String> {
    (!crate::linux::service_installed()).then(|| {
        format!(
            "the {SERVICE_UNIT} user service is not installed (it comes with the {} package)",
            polter_brand::APP_NAME
        )
    })
}

/// Turns starting with the session on or off by enabling or disabling the user service; an
/// error when the service is not installed or systemctl refuses.
#[cfg(target_os = "linux")]
pub fn set_starts_at_login(enabled: bool) -> Result<(), String> {
    if let Some(why) = login_problem() {
        return Err(why);
    }
    let verb = if enabled { "enable" } else { "disable" };
    let out = crate::linux::systemctl(&[verb, SERVICE_UNIT]).ok_or("systemctl could not be run")?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(())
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
