//! Opening a peer's viewer: focus an existing viewer window through Accessibility, else open
//! the URL in a Chromium browser's app mode, else in the default browser.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSApplicationActivationOptions, NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration,
};
use objc2_core_foundation::{kCFBooleanFalse, CFArray, CFBoolean, CFRetained, CFString, CFType};
use objc2_foundation::{NSArray, NSBundle, NSError, NSString, NSURL};

/// Google Chrome channels preferred for app mode.
pub const PREFERRED_CHROME_BUNDLE_IDS: [&str; 3] = [
    "com.google.Chrome",
    "com.google.Chrome.beta",
    "com.google.Chrome.canary",
];

/// Browsers that support `--app=<url>`.
pub const CHROMIUM_APP_MODE_BUNDLE_IDS: [&str; 5] = [
    "com.google.Chrome",
    "com.google.Chrome.beta",
    "com.google.Chrome.canary",
    "com.microsoft.edgemac",
    "com.brave.Browser",
];

/// Localized titles of the Window menu.
pub const WINDOW_MENU_TITLES: [&str; 17] = [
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
pub fn resolve_viewer_app_mode_target(
    app_url_for_bundle_id: impl Fn(&str) -> Option<PathBuf>,
    default_app_url: Option<PathBuf>,
    bundle_id_for_app_url: impl Fn(&Path) -> Option<String>,
) -> Option<(PathBuf, String)> {
    let default_target = default_app_url.and_then(|url| {
        let id = bundle_id_for_app_url(&url)?;
        Some((url, id))
    });
    if let Some(target) = &default_target {
        if PREFERRED_CHROME_BUNDLE_IDS.contains(&target.1.as_str()) {
            return default_target;
        }
    }
    for candidate in PREFERRED_CHROME_BUNDLE_IDS {
        if let Some(url) = app_url_for_bundle_id(candidate) {
            if let Some(id) = bundle_id_for_app_url(&url) {
                if CHROMIUM_APP_MODE_BUNDLE_IDS.contains(&id.as_str()) {
                    return Some((url, id));
                }
            }
        }
    }
    match default_target {
        Some(target) if CHROMIUM_APP_MODE_BUNDLE_IDS.contains(&target.1.as_str()) => Some(target),
        _ => None,
    }
}

/// True when a window title is a viewer of this app for one of the `"<name> ·"` prefixes.
pub fn matches_viewer_title(title: &str, prefixes: &[String]) -> bool {
    let lower = title.trim().to_lowercase();
    if !lower.contains(polter_brand::CLI_NAME) {
        return false;
    }
    prefixes.iter().any(|p| lower.starts_with(p.as_str()))
}

/// `"<name> ·"` prefixes of a peer's viewer window titles (peer name and URL host).
pub fn viewer_title_prefixes(peer_name: &str, host: Option<&str>) -> Vec<String> {
    [Some(peer_name), host]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("{} \u{00B7}", s.to_lowercase()))
        .collect()
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXUIElementCreateApplication(pid: i32) -> *mut c_void;
    fn AXUIElementCopyAttributeValue(
        element: *const c_void,
        attribute: *const c_void,
        value: *mut *const c_void,
    ) -> i32;
    fn AXUIElementSetAttributeValue(
        element: *const c_void,
        attribute: *const c_void,
        value: *const c_void,
    ) -> i32;
    fn AXUIElementPerformAction(element: *const c_void, action: *const c_void) -> i32;
}

type Element = CFRetained<CFType>;

fn cf_ptr<T>(value: &T) -> *const c_void {
    value as *const T as *const c_void
}

fn copy_attribute(element: &CFType, name: &'static str) -> Option<Element> {
    let attr = CFString::from_static_str(name);
    let mut out: *const c_void = std::ptr::null();
    // SAFETY: `element` is a live AXUIElement, `attr` a CFString, and `out` receives a +1
    // reference (or stays NULL) that is adopted below.
    let err = unsafe { AXUIElementCopyAttributeValue(cf_ptr(element), cf_ptr(&*attr), &mut out) };
    if err != 0 {
        return None;
    }
    let ptr = NonNull::new(out as *mut CFType)?;
    // SAFETY: Copy functions return an owned reference.
    Some(unsafe { CFRetained::from_raw(ptr) })
}

fn ax_string(element: &CFType, name: &'static str) -> Option<String> {
    copy_attribute(element, name)?
        .downcast_ref::<CFString>()
        .map(|s| s.to_string())
}

fn ax_elements(element: &CFType, name: &'static str) -> Option<Vec<Element>> {
    let value = copy_attribute(element, name)?;
    let array = value.downcast_ref::<CFArray>()?;
    let mut out = Vec::new();
    for i in 0..array.count() {
        // SAFETY: the index is in bounds; the element is retained before the array goes away.
        let raw = unsafe { array.value_at_index(i) };
        let Some(ptr) = NonNull::new(raw as *mut CFType) else {
            continue;
        };
        // SAFETY: `ptr` is a live CF object owned by the array; retaining it is sound.
        out.push(unsafe { CFRetained::retain(ptr) });
    }
    Some(out)
}

fn perform(element: &CFType, action: &'static str) -> bool {
    let name = CFString::from_static_str(action);
    // SAFETY: `element` is an AXUIElement and `name` a CFString.
    unsafe { AXUIElementPerformAction(cf_ptr(element), cf_ptr(&*name)) == 0 }
}

fn activate(app: &NSRunningApplication) {
    #[allow(deprecated)]
    app.activateWithOptions(NSApplicationActivationOptions::ActivateIgnoringOtherApps);
}

fn focus_via_window_menu(ax_app: &CFType, app: &NSRunningApplication, prefixes: &[String]) -> bool {
    let Some(bar) = copy_attribute(ax_app, "AXMenuBar") else {
        return false;
    };
    let Some(items) = ax_elements(&bar, "AXChildren").filter(|i| !i.is_empty()) else {
        return false;
    };
    let window_item = items
        .iter()
        .find(|item| {
            ax_string(item, "AXTitle").is_some_and(|t| WINDOW_MENU_TITLES.contains(&t.as_str()))
        })
        .or_else(|| (items.len() >= 2).then(|| &items[items.len() - 2]));
    let Some(window_item) = window_item else {
        return false;
    };
    let Some(menu) = ax_elements(window_item, "AXChildren").and_then(|c| c.into_iter().next())
    else {
        return false;
    };
    let Some(menu_items) = ax_elements(&menu, "AXChildren") else {
        return false;
    };
    for item in &menu_items {
        let Some(title) = ax_string(item, "AXTitle") else {
            continue;
        };
        if !matches_viewer_title(&title, prefixes) {
            continue;
        }
        if ax_elements(item, "AXChildren").is_some_and(|c| !c.is_empty()) {
            continue;
        }
        if perform(item, "AXPress") {
            activate(app);
            return true;
        }
    }
    false
}

/// Raises an open viewer window of the peer in a supported browser.
pub fn focus_existing_viewer_window(peer_name: &str, host: Option<&str>) -> bool {
    // SAFETY: no arguments; reads the process trust state.
    if unsafe { AXIsProcessTrusted() } == 0 {
        return false;
    }
    let prefixes = viewer_title_prefixes(peer_name, host);
    if prefixes.is_empty() {
        return false;
    }
    for app in NSWorkspace::sharedWorkspace().runningApplications().iter() {
        let Some(bid) = app.bundleIdentifier().map(|b| b.to_string()) else {
            continue;
        };
        if !CHROMIUM_APP_MODE_BUNDLE_IDS.contains(&bid.as_str()) && bid != "com.apple.Safari" {
            continue;
        }
        // SAFETY: creates a +1 AXUIElement for a pid; adopted right away.
        let raw = unsafe { AXUIElementCreateApplication(app.processIdentifier()) };
        let Some(ptr) = NonNull::new(raw as *mut CFType) else {
            continue;
        };
        // SAFETY: Create functions return an owned reference.
        let ax_app: Element = unsafe { CFRetained::from_raw(ptr) };
        if let Some(windows) = ax_elements(&ax_app, "AXWindows") {
            for window in &windows {
                let Some(title) = ax_string(window, "AXTitle") else {
                    continue;
                };
                if !matches_viewer_title(&title, &prefixes) {
                    continue;
                }
                let minimized = copy_attribute(window, "AXMinimized")
                    .and_then(|v| v.downcast_ref::<CFBoolean>().map(|b| b.value()))
                    == Some(true);
                if minimized {
                    let attr = CFString::from_static_str("AXMinimized");
                    // SAFETY: kCFBooleanFalse is an immortal constant.
                    if let Some(no) = unsafe { kCFBooleanFalse } {
                        // SAFETY: element, attribute and value are live CF objects.
                        unsafe {
                            AXUIElementSetAttributeValue(
                                cf_ptr(&**window),
                                cf_ptr(&*attr),
                                cf_ptr(no),
                            )
                        };
                    }
                }
                perform(window, "AXRaise");
                activate(&app);
                return true;
            }
        }
        // The Window menu also lists windows in fullscreen Spaces.
        if focus_via_window_menu(&ax_app, &app, &prefixes) {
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

/// Opens `url` for `peer_name`; returns (opened, focused an existing window). Blocks while
/// LaunchServices opens a browser; call it off the main thread.
pub fn open_viewer_url(url: &str, peer_name: &str) -> (bool, bool) {
    let Some(ns_url) = NSURL::URLWithString(&NSString::from_str(url)) else {
        return (false, false);
    };
    let host = ns_url.host().map(|h| h.to_string());
    if focus_existing_viewer_window(peer_name, host.as_deref()) {
        return (true, true);
    }
    let workspace = NSWorkspace::sharedWorkspace();
    let target = resolve_viewer_app_mode_target(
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
        let app_url = NSURL::fileURLWithPath(&NSString::from_str(&app_path.to_string_lossy()));
        if let Some(bundle) = NSBundle::bundleWithURL(&app_url) {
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
                    &app_url,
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
            resolve_viewer_app_mode_target(installed, Some(p("/A/Chrome.app")), ids),
            Some((p("/A/Chrome.app"), "com.google.Chrome".into()))
        );
        assert_eq!(
            resolve_viewer_app_mode_target(installed, Some(p("/A/Edge.app")), ids),
            Some((p("/A/Beta.app"), "com.google.Chrome.beta".into()))
        );
        assert_eq!(
            resolve_viewer_app_mode_target(|_| None, Some(p("/A/Edge.app")), ids),
            Some((p("/A/Edge.app"), "com.microsoft.edgemac".into()))
        );
        assert_eq!(
            resolve_viewer_app_mode_target(|_| None, Some(p("/A/Safari.app")), ids),
            None
        );
    }

    #[test]
    fn viewer_titles() {
        let prefixes = viewer_title_prefixes(" Studio ", Some("studio.example.ts.net"));
        assert_eq!(prefixes, vec!["studio ·", "studio.example.ts.net ·"]);
        assert!(matches_viewer_title("Studio · Polter", &prefixes));
        assert!(!matches_viewer_title("Studio · Other", &prefixes));
        assert!(!matches_viewer_title("Polter · Studio", &prefixes));
        assert!(viewer_title_prefixes(" ", None).is_empty());
    }
}
