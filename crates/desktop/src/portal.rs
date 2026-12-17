//! Finds out from the installed portal files, without a D-Bus call, whether the session has an
//! xdg-desktop-portal backend with RemoteDesktop and ScreenCast.

use std::path::PathBuf;

const REMOTE_DESKTOP: &str = "org.freedesktop.impl.portal.RemoteDesktop";
const SCREEN_CAST: &str = "org.freedesktop.impl.portal.ScreenCast";

fn data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("XDG_DATA_HOME") {
        dirs.push(PathBuf::from(home));
    } else if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share"));
    }
    let system = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(
        system
            .split(':')
            .filter(|d| !d.is_empty())
            .map(PathBuf::from),
    );
    dirs
}

/// Whether the portal frontend is installed and a backend for `session` (the value of
/// `XDG_CURRENT_DESKTOP`) implements RemoteDesktop and ScreenCast.
pub(crate) fn remote_desktop_available(session: &str) -> bool {
    let dirs = data_dirs();
    let frontend = dirs.iter().any(|d| {
        d.join("dbus-1/services/org.freedesktop.portal.Desktop.service")
            .is_file()
    });
    if !frontend {
        return false;
    }
    let desktops: Vec<String> = session
        .split(':')
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let configured: Vec<String> = dirs
        .iter()
        .flat_map(|d| {
            desktops
                .iter()
                .map(move |name| d.join(format!("xdg-desktop-portal/{name}-portals.conf")))
        })
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .collect();
    for dir in &dirs {
        let Ok(entries) = std::fs::read_dir(dir.join("xdg-desktop-portal/portals")) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "portal") {
                continue;
            }
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if backend_serves(&text, &stem, &desktops, &configured) {
                return true;
            }
        }
    }
    false
}

/// Whether one `.portal` file implements both interfaces for one of `desktops`: through its
/// `UseIn` key, or through a `<desktop>-portals.conf` naming it.
fn backend_serves(text: &str, stem: &str, desktops: &[String], configured: &[String]) -> bool {
    let mut interfaces = "";
    let mut use_in: Option<&str> = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("Interfaces=") {
            interfaces = v;
        } else if let Some(v) = line.strip_prefix("UseIn=") {
            use_in = Some(v);
        }
    }
    let has = |name: &str| interfaces.split(';').any(|i| i.trim() == name);
    if !has(REMOTE_DESKTOP) || !has(SCREEN_CAST) {
        return false;
    }
    let listed = use_in.is_some_and(|v| {
        v.split(';')
            .map(|d| d.trim().to_ascii_lowercase())
            .any(|d| !d.is_empty() && desktops.contains(&d))
    });
    listed || configured.iter().any(|conf| conf.contains(stem))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GNOME: &str = "[portal]\nDBusName=org.freedesktop.impl.portal.desktop.gnome\n\
        Interfaces=org.freedesktop.impl.portal.Access;org.freedesktop.impl.portal.RemoteDesktop;\
        org.freedesktop.impl.portal.ScreenCast;\nUseIn=gnome\n";
    const GTK: &str =
        "[portal]\nInterfaces=org.freedesktop.impl.portal.FileChooser;\nUseIn=gnome\n";

    #[test]
    fn matches_backend_by_use_in_or_config() {
        let gnome = vec!["ubuntu".to_string(), "gnome".to_string()];
        assert!(backend_serves(GNOME, "gnome", &gnome, &[]));
        assert!(!backend_serves(GTK, "gtk", &gnome, &[]));
        let kde = vec!["kde".to_string()];
        assert!(!backend_serves(GNOME, "gnome", &kde, &[]));
        let conf = vec!["[preferred]\ndefault=gnome;gtk\n".to_string()];
        assert!(backend_serves(GNOME, "gnome", &kde, &conf));
    }
}
