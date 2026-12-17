//! Opening a peer's viewer: focus an existing viewer window through Accessibility, else open
//! the URL in a Chromium browser's app mode, else in the default browser.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSApplicationActivationOptions, NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration,
};
use objc2_foundation::{NSArray, NSBundle, NSError, NSString, NSURL};
use polter_transfer::ax::{self, AxElement};

/// Google Chrome channels preferred for app mode.
pub const CHROME_FLAVORS: [&str; 3] = [
    "com.google.Chrome",
    "com.google.Chrome.beta",
    "com.google.Chrome.canary",
];

/// Browsers that support `--app=<url>`.
pub const APP_MODE_BROWSERS: [&str; 5] = [
    "com.google.Chrome",
    "com.google.Chrome.beta",
    "com.google.Chrome.canary",
    "com.microsoft.edgemac",
    "com.brave.Browser",
];

/// Localized titles of the Window menu.
pub const WINDOW_MENU_NAMES: [&str; 17] = [
    "Window",
    "窗口",
    "視窗",
    "ウィンドウ",
    "윈도우",
    "Fenster",
    "Fenêtre",
    "Ventana",
    "Finestra",
    "Janela",
    "Окно",
    "Okno",
    "Venster",
    "Fönster",
    "Vindue",
    "Ikkuna",
    "Pencere",
];

/// The browser to open a viewer URL in app mode: the default browser when it is Chrome, else
/// an installed Chrome channel, else the default browser when it is Chromium-based.
pub fn pick_viewer_browser(
    locate_bundle: impl Fn(&str) -> Option<PathBuf>,
    default_browser: Option<PathBuf>,
    identify_bundle: impl Fn(&Path) -> Option<String>,
) -> Option<(PathBuf, String)> {
    let default_choice = default_browser.and_then(|url| {
        let id = identify_bundle(&url)?;
        Some((url, id))
    });
    if let Some(target) = &default_choice {
        if CHROME_FLAVORS.contains(&target.1.as_str()) {
            return default_choice;
        }
    }
    for candidate in CHROME_FLAVORS {
        if let Some(url) = locate_bundle(candidate) {
            if let Some(id) = identify_bundle(&url) {
                if APP_MODE_BROWSERS.contains(&id.as_str()) {
                    return Some((url, id));
                }
            }
        }
    }
    match default_choice {
        Some(target) if APP_MODE_BROWSERS.contains(&target.1.as_str()) => Some(target),
        _ => None,
    }
}

/// True when a window title is a viewer of this app for one of the `"<name> ·"` prefixes.
pub fn is_viewer_title(title: &str, prefixes: &[String]) -> bool {
    let lower = title.trim().to_lowercase();
    if !lower.contains(polter_brand::CLI_NAME) {
        return false;
    }
    prefixes.iter().any(|p| lower.starts_with(p.as_str()))
}

/// `"<name> ·"` prefixes of a peer's viewer window titles (peer name and URL host).
pub fn viewer_title_prefixes(machine_name: &str, host: Option<&str>) -> Vec<String> {
    [Some(machine_name), host]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("{} \u{00B7}", s.to_lowercase()))
        .collect()
}

/// Seconds each Accessibility call may wait for a browser (the system default).
const AX_LIMIT_SECS: f32 = 6.0;

fn activate(app: &NSRunningApplication) {
    #[allow(deprecated)]
    app.activateWithOptions(NSApplicationActivationOptions::ActivateIgnoringOtherApps);
}

fn focus_via_window_menu(
    ax_root: &AxElement,
    app: &NSRunningApplication,
    prefixes: &[String],
) -> bool {
    let Some(bar) = ax_root.element_attribute(ax::K_AX_MENU_BAR) else {
        return false;
    };
    let items = bar.elements_attribute(ax::K_AX_CHILDREN);
    if items.is_empty() {
        return false;
    }
    let window_item = items
        .iter()
        .find(|item| {
            item.string_attribute(ax::K_AX_TITLE)
                .is_some_and(|t| WINDOW_MENU_NAMES.contains(&t.as_str()))
        })
        .or_else(|| (items.len() >= 2).then(|| &items[items.len() - 2]));
    let Some(window_item) = window_item else {
        return false;
    };
    let Some(menu) = window_item
        .elements_attribute(ax::K_AX_CHILDREN)
        .into_iter()
        .next()
    else {
        return false;
    };
    for item in &menu.elements_attribute(ax::K_AX_CHILDREN) {
        let Some(title) = item.string_attribute(ax::K_AX_TITLE) else {
            continue;
        };
        if !is_viewer_title(&title, prefixes) {
            continue;
        }
        if !item.elements_attribute(ax::K_AX_CHILDREN).is_empty() {
            continue;
        }
        if item.perform(ax::K_AX_PRESS) {
            activate(app);
            return true;
        }
    }
    false
}

/// Raises an open viewer window of the peer in a supported browser.
pub fn raise_viewer_window(machine_name: &str, host: Option<&str>) -> bool {
    if !ax::is_process_trusted() {
        return false;
    }
    let prefixes = viewer_title_prefixes(machine_name, host);
    if prefixes.is_empty() {
        return false;
    }
    for app in NSWorkspace::sharedWorkspace().runningApplications().iter() {
        let Some(bid) = app.bundleIdentifier().map(|b| b.to_string()) else {
            continue;
        };
        if !APP_MODE_BROWSERS.contains(&bid.as_str()) && bid != "com.apple.Safari" {
            continue;
        }
        let Some(ax_root) = AxElement::application(app.processIdentifier(), AX_LIMIT_SECS) else {
            continue;
        };
        for window in &ax_root.elements_attribute(ax::K_AX_WINDOWS) {
            let Some(title) = window.string_attribute(ax::K_AX_TITLE) else {
                continue;
            };
            if !is_viewer_title(&title, &prefixes) {
                continue;
            }
            if window.bool_attribute(ax::K_AX_MINIMIZED) == Some(true) {
                window.set_bool(ax::K_AX_MINIMIZED, false);
            }
            window.perform(ax::K_AX_RAISE);
            activate(&app);
            return true;
        }
        // The Window menu also lists windows in fullscreen Spaces.
        if focus_via_window_menu(&ax_root, &app, &prefixes) {
            return true;
        }
    }
    false
}

fn path_of(url: &NSURL) -> Option<PathBuf> {
    url.path().map(|p| PathBuf::from(p.to_string()))
}

fn bundle_id(path: &Path) -> Option<String> {
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    NSBundle::bundleWithURL(&url)?
        .bundleIdentifier()
        .map(|s| s.to_string())
}

/// Opens `url` for `machine_name`; returns (opened, focused an existing window). Blocks while
/// LaunchServices opens a browser; call it off the main thread.
pub fn launch_viewer(url: &str, machine_name: &str) -> (bool, bool) {
    let Some(ns_url) = NSURL::URLWithString(&NSString::from_str(url)) else {
        return (false, false);
    };
    let host = ns_url.host().map(|h| h.to_string());
    if raise_viewer_window(machine_name, host.as_deref()) {
        return (true, true);
    }
    let workspace = NSWorkspace::sharedWorkspace();
    let target = pick_viewer_browser(
        |id| {
            workspace
                .URLForApplicationWithBundleIdentifier(&NSString::from_str(id))
                .and_then(|u| path_of(&u))
        },
        workspace
            .URLForApplicationToOpenURL(&ns_url)
            .and_then(|u| path_of(&u)),
        bundle_id,
    );
    if let Some((app_path, bid)) = target {
        let browser_bundle =
            NSURL::fileURLWithPath(&NSString::from_str(&app_path.to_string_lossy()));
        if let Some(bundle) = NSBundle::bundleWithURL(&browser_bundle) {
            let running = NSRunningApplication::runningApplicationsWithBundleIdentifier(
                &NSString::from_str(&bid),
            );
            let argument = format!("--app={url}");
            if running.count() > 0 {
                if let Some(executable) = bundle.executableURL().and_then(|u| path_of(&u)) {
                    let spawned = std::process::Command::new(executable)
                        .arg(&argument)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn();
                    if spawned.is_ok() {
                        return (true, false);
                    }
                }
            } else {
                let config = NSWorkspaceOpenConfiguration::configuration();
                let arguments: Retained<NSArray<NSString>> =
                    NSArray::from_retained_slice(&[NSString::from_str(&argument)]);
                config.setArguments(&arguments);
                config.setActivates(true);
                let (tx, rx) = mpsc::channel::<bool>();
                let handler =
                    RcBlock::new(move |app: *mut NSRunningApplication, _e: *mut NSError| {
                        let _ = tx.send(!app.is_null());
                    });
                workspace.openApplicationAtURL_configuration_completionHandler(
                    &browser_bundle,
                    &config,
                    Some(&handler),
                );
                if rx.recv_timeout(Duration::from_secs(30)) == Ok(true) {
                    return (true, false);
                }
            }
        }
    }
    (workspace.openURL(&ns_url), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn app_mode_target_order() {
        let ids = |path: &Path| -> Option<String> {
            match path.to_str()? {
                "/A/Chrome.app" => Some("com.google.Chrome".into()),
                "/A/Beta.app" => Some("com.google.Chrome.beta".into()),
                "/A/Edge.app" => Some("com.microsoft.edgemac".into()),
                "/A/Safari.app" => Some("com.apple.Safari".into()),
                _ => None,
            }
        };
        let installed = |id: &str| match id {
            "com.google.Chrome.beta" => Some(p("/A/Beta.app")),
            _ => None,
        };
        assert_eq!(
            pick_viewer_browser(installed, Some(p("/A/Chrome.app")), ids),
            Some((p("/A/Chrome.app"), "com.google.Chrome".into()))
        );
        assert_eq!(
            pick_viewer_browser(installed, Some(p("/A/Edge.app")), ids),
            Some((p("/A/Beta.app"), "com.google.Chrome.beta".into()))
        );
        assert_eq!(
            pick_viewer_browser(|_| None, Some(p("/A/Edge.app")), ids),
            Some((p("/A/Edge.app"), "com.microsoft.edgemac".into()))
        );
        assert_eq!(
            pick_viewer_browser(|_| None, Some(p("/A/Safari.app")), ids),
            None
        );
    }

    #[test]
    fn viewer_titles() {
        let prefixes = viewer_title_prefixes(" Studio ", Some("studio.example.ts.net"));
        assert_eq!(prefixes, vec!["studio ·", "studio.example.ts.net ·"]);
        assert!(is_viewer_title("Studio · Polter", &prefixes));
        assert!(!is_viewer_title("Studio · Other", &prefixes));
        assert!(!is_viewer_title("Polter · Studio", &prefixes));
        assert!(viewer_title_prefixes(" ", None).is_empty());
    }
}
