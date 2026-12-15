//! Finds what is under a point (a Finder folder, the Desktop, an app) through Accessibility
//! and the window list, and pastes at a point by clicking and sending Command-V.
//!
//! Calls block (AppleScript lookups up to 600 ms, paste waits up to 200 ms); run them off the
//! main thread.

use crate::ax::{self, AxElement, AxValue};
use crate::drag::rect_contains;
use crate::json::push_string;
use crate::paths::{is_writable, resolve_canonical_path};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication, NSWorkspace};
use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    kCGNullWindowID, kCGWindowAlpha, kCGWindowBounds, kCGWindowLayer, kCGWindowNumber,
    kCGWindowOwnerName, kCGWindowOwnerPID, CGDisplayBounds, CGEvent, CGEventFlags, CGEventSource,
    CGEventSourceStateID, CGEventTapLocation, CGEventType, CGMouseButton,
    CGPreflightPostEventAccess, CGRectMakeWithDictionaryRepresentation, CGWindowListCopyWindowInfo,
    CGWindowListOption,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, NSURLIsPackageKey, NSURL};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Shortcut the viewer shows for pasting.
pub const DEFAULT_PASTE_SHORTCUT: &str = "\u{2318}V";
/// Lifetime of a cached Finder window folder lookup, in seconds.
pub const FINDER_CACHE_TTL: f64 = 2.5;
/// Most cached Finder window lookups.
pub const FINDER_CACHE_MAX: usize = 64;
/// Longest AppleScript Finder lookup.
pub const APPLESCRIPT_TIMEOUT: Duration = Duration::from_millis(600);

/// Window owners never treated as drop targets.
pub const IGNORED_OWNERS: [&str; 6] = [
    "Window Server",
    "Dock",
    "Control Center",
    "Notification Center",
    "SystemUIServer",
    "Spotlight",
];
/// Bundle ids never treated as drop targets.
pub const IGNORED_BUNDLE_IDS: [&str; 5] = [
    "com.apple.dock",
    "com.apple.controlcenter",
    "com.apple.notificationcenterui",
    "com.apple.systemuiserver",
    "com.apple.Spotlight",
];

/// What lies under a point: `kind` is `folder`, `desktop`, `app` or `downloads`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropTargetResult {
    /// `folder`, `desktop`, `app` or `downloads`.
    pub kind: String,
    /// Folder or app name shown to the user.
    pub label: String,
    /// Absolute folder path, for `folder`.
    pub path: Option<String>,
    /// Paste shortcut shown to the user.
    pub paste_shortcut: String,
}

impl DropTargetResult {
    /// A result without a path and with the default paste shortcut.
    pub fn new(kind: &str, label: &str) -> Self {
        Self {
            kind: kind.to_string(),
            label: label.to_string(),
            path: None,
            paste_shortcut: DEFAULT_PASTE_SHORTCUT.to_string(),
        }
    }

    /// A result with a path.
    pub fn with_path(kind: &str, label: &str, path: &str) -> Self {
        Self {
            path: Some(path.to_string()),
            ..Self::new(kind, label)
        }
    }

    /// The `/api/drop-target` JSON body: `kind`, `label`, `pasteShortcut` and optional `path`.
    pub fn to_json(&self) -> String {
        let mut out = String::from("{\"kind\":");
        push_string(&mut out, &self.kind);
        out.push_str(",\"label\":");
        push_string(&mut out, &self.label);
        out.push_str(",\"pasteShortcut\":");
        push_string(&mut out, &self.paste_shortcut);
        if let Some(path) = &self.path {
            out.push_str(",\"path\":");
            push_string(&mut out, path);
        }
        out.push('}');
        out
    }

    fn downloads() -> Self {
        Self::new("downloads", "Downloads")
    }

    fn desktop() -> Self {
        Self::new("desktop", "Desktop")
    }
}

/// An Accessibility attribute value as the folder parser sees it.
pub enum AttributeValue {
    /// A URL value.
    Url(Retained<NSURL>),
    /// A string value.
    Text(String),
    /// Any other value.
    Other,
}

/// Maps normalized `(x, y)` (clamped to `[0, 1]`) into `bounds`; zero for empty bounds.
pub fn screen_point_in_bounds(norm_x: f64, norm_y: f64, bounds: CGRect) -> CGPoint {
    if !(bounds.size.width > 0.0 && bounds.size.height > 0.0) {
        return CGPoint::new(0.0, 0.0);
    }
    let clamp = |v: f64| {
        let m = if v < 1.0 { v } else { 1.0 };
        if m >= 0.0 {
            m
        } else {
            0.0
        }
    };
    CGPoint::new(
        bounds.origin.x + clamp(norm_x) * bounds.size.width,
        bounds.origin.y + clamp(norm_y) * bounds.size.height,
    )
}

/// Maps normalized `(x, y)` on `display_id` to global screen coordinates.
pub fn screen_point(norm_x: f64, norm_y: f64, display_id: u32) -> CGPoint {
    screen_point_in_bounds(norm_x, norm_y, CGDisplayBounds(display_id))
}

/// Parses a `file://` URL string (percent-encoding, spaces, any script) into the canonical
/// path of an existing, writable local directory.
pub fn parse_local_directory_url(raw: &str, reject_packages: bool) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    autoreleasepool(|_| {
        let url = NSURL::URLWithString(&NSString::from_str(trimmed))?;
        validate_local_directory_url(&url, reject_packages)
    })
}

/// Parses an Accessibility URL or string attribute into a writable local directory path.
pub fn parse_local_directory_url_attribute(
    value: Option<&AttributeValue>,
    reject_packages: bool,
) -> Option<PathBuf> {
    match value? {
        AttributeValue::Url(url) => validate_local_directory_url(url, reject_packages),
        AttributeValue::Text(s) => parse_local_directory_url(s, reject_packages),
        AttributeValue::Other => None,
    }
}

fn validate_local_directory_url(url: &NSURL, reject_packages: bool) -> Option<PathBuf> {
    if !url.isFileURL() {
        return None;
    }
    if let Some(host) = url.host() {
        let host = host.to_string();
        if !host.is_empty() && host.to_lowercase() != "localhost" {
            return None;
        }
    }
    let raw_path = url.path()?.to_string();
    if raw_path.is_empty() || !raw_path.starts_with('/') {
        return None;
    }
    let canonical = resolve_canonical_path(&raw_path);
    let canonical_path = PathBuf::from(&canonical);
    if !std::fs::metadata(&canonical_path).is_ok_and(|m| m.is_dir())
        || !is_writable(&canonical_path)
    {
        return None;
    }
    if reject_packages && is_package(&canonical) {
        return None;
    }
    Some(canonical_path)
}

fn is_package(path: &str) -> bool {
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    let mut value: Option<Retained<AnyObject>> = None;
    // SAFETY: NSURLIsPackageKey yields an NSNumber, read below through a checked downcast.
    let ok = unsafe { url.getResourceValue_forKey_error(&mut value, NSURLIsPackageKey) };
    if ok.is_err() {
        return false;
    }
    value
        .as_deref()
        .and_then(|v| v.downcast_ref::<NSNumber>())
        .is_some_and(|n| n.boolValue())
}

fn folder_result(path: &std::path::Path) -> DropTargetResult {
    let path_str = path.to_string_lossy().into_owned();
    let last = crate::paths::file_url_last_path_component(&path_str);
    let label = if last.is_empty() { "Finder" } else { &last };
    DropTargetResult::with_path("folder", label, &path_str)
}

/// Whether an app is one of the system surfaces that never count as drop targets.
pub fn is_ignored_app(name: &str, bundle_id: &str) -> bool {
    IGNORED_OWNERS.contains(&name) || IGNORED_BUNDLE_IDS.contains(&bundle_id)
}

/// How an Accessibility hit's owning app is treated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HitApp {
    /// Fall back to the window list.
    Fallback,
    /// Finder: resolve the hovered folder.
    Finder,
    /// Another app, by label.
    App(String),
}

/// Classifies the app owning an Accessibility hit.
pub fn classify_hit_app(pid: i32, my_pid: i32, app_name: &str, bundle_id: &str) -> HitApp {
    if pid <= 0 || pid == my_pid {
        return HitApp::Fallback;
    }
    if is_ignored_app(app_name, bundle_id) {
        return HitApp::Fallback;
    }
    if bundle_id == "com.apple.finder" || app_name == "Finder" {
        return HitApp::Finder;
    }
    let label = if !app_name.is_empty() {
        app_name
    } else {
        bundle_id
    };
    if label.is_empty() {
        return HitApp::Fallback;
    }
    HitApp::App(label.to_string())
}

/// One entry of the on-screen window list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WindowInfo {
    /// Owning process id.
    pub owner_pid: Option<i32>,
    /// Window layer (0 for normal windows).
    pub layer: Option<i64>,
    /// Window alpha.
    pub alpha: Option<f64>,
    /// Window bounds in global coordinates.
    pub bounds: Option<CGRect>,
    /// Owning app name.
    pub owner_name: Option<String>,
    /// Window number.
    pub number: Option<i64>,
}

impl WindowInfo {
    fn trimmed_owner(&self) -> String {
        self.owner_name
            .as_deref()
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }
}

/// Whether a window is a candidate drop target at `point`: another process's visible
/// normal-layer window at least 2x2 containing the point, owned by a non-system app.
/// With `require_pid`, the owner pid must be present and positive.
pub fn is_candidate_window(w: &WindowInfo, point: CGPoint, my_pid: i32, require_pid: bool) -> bool {
    if require_pid {
        match w.owner_pid {
            Some(pid) if pid > 0 && pid != my_pid => {}
            _ => return false,
        }
    } else if w.owner_pid == Some(my_pid) {
        return false;
    }
    if w.layer != Some(0) {
        return false;
    }
    if w.alpha.unwrap_or(1.0) <= 0.01 {
        return false;
    }
    match w.bounds {
        Some(r) if r.size.width >= 2.0 && r.size.height >= 2.0 && rect_contains(&r, point) => {}
        _ => return false,
    }
    let owner = w.trimmed_owner();
    !(owner.is_empty() || IGNORED_OWNERS.contains(&owner.as_str()))
}

/// What the window list says is at a point.
#[derive(Clone, Debug, PartialEq)]
pub enum WindowHit {
    /// No candidate window: the Desktop.
    Nothing,
    /// A Finder window.
    Finder {
        /// Window number.
        window_number: i64,
        /// Window bounds.
        bounds: CGRect,
    },
    /// Another app's window.
    App(String),
}

/// Topmost candidate window at `point` (the list is front to back).
pub fn window_hit(list: &[WindowInfo], point: CGPoint, my_pid: i32) -> WindowHit {
    for w in list {
        if !is_candidate_window(w, point, my_pid, false) {
            continue;
        }
        let owner = w.trimmed_owner();
        if owner == "Finder" {
            return WindowHit::Finder {
                window_number: w.number.unwrap_or(0),
                bounds: w
                    .bounds
                    .unwrap_or(CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(0.0, 0.0))),
            };
        }
        return WindowHit::App(owner);
    }
    WindowHit::Nothing
}

fn my_pid() -> i32 {
    std::process::id() as i32
}

fn number(dict: &NSDictionary<AnyObject, AnyObject>, key: &CFString) -> Option<Retained<NSNumber>> {
    // SAFETY: CFString is toll-free bridged to NSString.
    let key: &NSString = unsafe { &*(key as *const CFString as *const NSString) };
    let value = dict.objectForKey(key.as_ref())?;
    value.downcast::<NSNumber>().ok()
}

fn exact_i64(n: &NSNumber) -> Option<i64> {
    let d = n.doubleValue();
    let i = n.longLongValue();
    (i as f64 == d).then_some(i)
}

/// Reads the on-screen window list (front to back), excluding desktop elements.
pub fn window_list() -> Option<Vec<WindowInfo>> {
    autoreleasepool(|_| {
        let option =
            CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
        let array: CFRetained<objc2_core_foundation::CFArray> =
            CGWindowListCopyWindowInfo(option, kCGNullWindowID)?;
        // SAFETY: CFArray is toll-free bridged to NSArray; `array` outlives the borrow.
        let ns: &NSArray<AnyObject> = unsafe {
            &*(&*array as *const objc2_core_foundation::CFArray as *const NSArray<AnyObject>)
        };
        let mut out = Vec::with_capacity(ns.count());
        for item in ns.iter() {
            let Some(dict) = item.downcast_ref::<NSDictionary>() else {
                continue;
            };
            // SAFETY: the window-info keys are immutable framework constants.
            let (pid_key, layer_key, alpha_key, bounds_key, name_key, number_key) = unsafe {
                (
                    kCGWindowOwnerPID,
                    kCGWindowLayer,
                    kCGWindowAlpha,
                    kCGWindowBounds,
                    kCGWindowOwnerName,
                    kCGWindowNumber,
                )
            };
            let owner_pid = number(dict, pid_key)
                .and_then(|n| exact_i64(&n))
                .and_then(|v| i32::try_from(v).ok());
            let layer = number(dict, layer_key).and_then(|n| exact_i64(&n));
            let alpha = number(dict, alpha_key).map(|n| n.doubleValue());
            // SAFETY: CFString is toll-free bridged to NSString.
            let bkey: &NSString = unsafe { &*(bounds_key as *const CFString as *const NSString) };
            let bounds = dict.objectForKey(bkey.as_ref()).and_then(|v| {
                let d = v.downcast_ref::<NSDictionary>()?;
                let mut rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(0.0, 0.0));
                // SAFETY: NSDictionary is toll-free bridged to CFDictionary; `rect` is writable.
                let ok = unsafe {
                    CGRectMakeWithDictionaryRepresentation(
                        Some(&*(d as *const NSDictionary as *const CFDictionary)),
                        &mut rect,
                    )
                };
                ok.then_some(rect)
            });
            // SAFETY: CFString is toll-free bridged to NSString.
            let nkey: &NSString = unsafe { &*(name_key as *const CFString as *const NSString) };
            let owner_name = dict
                .objectForKey(nkey.as_ref())
                .and_then(|v| v.downcast::<NSString>().ok())
                .map(|s| s.to_string());
            let number_v = number(dict, number_key).and_then(|n| exact_i64(&n));
            out.push(WindowInfo {
                owner_pid,
                layer,
                alpha,
                bounds,
                owner_name,
                number: number_v,
            });
        }
        Some(out)
    })
}

fn top_finder_window_in_cg_list(point: CGPoint) -> Option<(i64, CGRect)> {
    let list = window_list()?;
    match window_hit(&list, point, my_pid()) {
        WindowHit::Finder {
            window_number,
            bounds,
        } => Some((window_number, bounds)),
        _ => None,
    }
}

enum AxProbeOutcome {
    Resolved(DropTargetResult),
    FinderNeedsAppleScriptFallback { window_number: i64, bounds: CGRect },
    FallbackToCgWindowList,
}

fn app_identity(pid: i32) -> (String, String) {
    autoreleasepool(|_| {
        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid);
        let bundle = app
            .as_ref()
            .and_then(|a| a.bundleIdentifier())
            .map(|s| s.to_string())
            .unwrap_or_default();
        let name = app
            .as_ref()
            .and_then(|a| a.localizedName())
            .map(|s| s.to_string().trim().to_string())
            .unwrap_or_default();
        (name, bundle)
    })
}

fn probe_accessibility_sync(point: CGPoint) -> AxProbeOutcome {
    let Some(system_wide) = AxElement::system_wide() else {
        return AxProbeOutcome::FallbackToCgWindowList;
    };
    let Some(element) = system_wide.element_at(point.x as f32, point.y as f32) else {
        return AxProbeOutcome::FallbackToCgWindowList;
    };
    let pid = match element.pid() {
        Some(pid) if pid > 0 => pid,
        _ => return AxProbeOutcome::FallbackToCgWindowList,
    };
    if pid == my_pid() {
        return AxProbeOutcome::FallbackToCgWindowList;
    }
    let (name, bundle) = app_identity(pid);
    match classify_hit_app(pid, my_pid(), &name, &bundle) {
        HitApp::Fallback => AxProbeOutcome::FallbackToCgWindowList,
        HitApp::Finder => resolve_finder_accessibility_target_sync(&element, point),
        HitApp::App(label) => AxProbeOutcome::Resolved(DropTargetResult::new("app", &label)),
    }
}

fn attribute_value(el: &AxElement, name: &str) -> Option<AttributeValue> {
    Some(match el.attribute(name)? {
        AxValue::Url(u) => AttributeValue::Url(u),
        AxValue::Text(s) => AttributeValue::Text(s),
        _ => AttributeValue::Other,
    })
}

fn resolve_finder_accessibility_target_sync(element: &AxElement, point: CGPoint) -> AxProbeOutcome {
    // 1. The hovered Finder item, or its parent up to 2 hops, as a writable local directory.
    let mut cursor = Some(element.retained());
    for _ in 0..=2 {
        let Some(cur) = cursor.take() else { break };
        let role = cur.string_attribute(ax::K_AX_ROLE);
        if role.as_deref() == Some(ax::K_AX_WINDOW_ROLE)
            || role.as_deref() == Some(ax::K_AX_APPLICATION_ROLE)
        {
            break;
        }
        let url_value = attribute_value(&cur, ax::K_AX_URL);
        if let Some(dir) = parse_local_directory_url_attribute(url_value.as_ref(), true) {
            return AxProbeOutcome::Resolved(folder_result(&dir));
        }
        cursor = cur.element_attribute(ax::K_AX_PARENT);
    }

    // 2. The enclosing Finder window.
    let Some(ax_window) = enclosing_window(element) else {
        if is_finder_desktop_surface(element, None) && top_finder_window_in_cg_list(point).is_none()
        {
            return AxProbeOutcome::Resolved(DropTargetResult::desktop());
        }
        return AxProbeOutcome::FallbackToCgWindowList;
    };

    // 3. AXDocument of the active Finder window or tab.
    let doc_value = attribute_value(&ax_window, ax::K_AX_DOCUMENT);
    if let Some(dir) = parse_local_directory_url_attribute(doc_value.as_ref(), false) {
        return AxProbeOutcome::Resolved(folder_result(&dir));
    }

    // 4. The desktop surface versus a special Finder window without AXDocument.
    match top_finder_window_in_cg_list(point) {
        None => {
            if is_finder_desktop_surface(element, Some(&ax_window)) {
                return AxProbeOutcome::Resolved(DropTargetResult::desktop());
            }
            AxProbeOutcome::FallbackToCgWindowList
        }
        Some((window_number, bounds)) => AxProbeOutcome::FinderNeedsAppleScriptFallback {
            window_number,
            bounds,
        },
    }
}

fn enclosing_window(element: &AxElement) -> Option<AxElement> {
    if element.string_attribute(ax::K_AX_ROLE).as_deref() == Some(ax::K_AX_WINDOW_ROLE) {
        return Some(element.retained());
    }
    if let Some(win) = element.element_attribute(ax::K_AX_WINDOW) {
        return Some(win);
    }
    let mut current = element.element_attribute(ax::K_AX_PARENT);
    for _ in 0..16 {
        let cur = current.take()?;
        if cur.string_attribute(ax::K_AX_ROLE).as_deref() == Some(ax::K_AX_WINDOW_ROLE) {
            return Some(cur);
        }
        current = cur.element_attribute(ax::K_AX_PARENT);
    }
    None
}

fn is_finder_desktop_surface(element: &AxElement, window: Option<&AxElement>) -> bool {
    if let Some(window) = window {
        if window.string_attribute(ax::K_AX_SUBROLE).as_deref() == Some("AXDesktop") {
            return true;
        }
    }
    let mut cursor = Some(element.retained());
    for _ in 0..6 {
        let Some(cur) = cursor.take() else { break };
        let role = cur.string_attribute(ax::K_AX_ROLE);
        if role.as_deref() == Some(ax::K_AX_WINDOW_ROLE)
            || role.as_deref() == Some(ax::K_AX_APPLICATION_ROLE)
        {
            break;
        }
        if role.as_deref() == Some(ax::K_AX_SCROLL_AREA_ROLE)
            && cur
                .string_attribute(ax::K_AX_DESCRIPTION)
                .map(|d| d.to_lowercase())
                .as_deref()
                == Some("desktop")
        {
            return true;
        }
        cursor = cur.element_attribute(ax::K_AX_PARENT);
    }
    false
}

const FINDER_SCRIPT: &str = r#"on run argv
  if (count of argv) < 5 then return ""
  set targetID to (item 1 of argv) as integer
  set tLeft to (item 2 of argv) as integer
  set tTop to (item 3 of argv) as integer
  set tRight to (item 4 of argv) as integer
  set tBottom to (item 5 of argv) as integer
  tell application "Finder"
    if (count of Finder windows) is 0 then return ""
    repeat with w in Finder windows
      try
        if (id of w) is targetID then
          return POSIX path of (target of w as alias)
        end if
      end try
    end repeat
    repeat with w in Finder windows
      try
        set b to bounds of w
        if ((item 1 of b) - tLeft) >= -2 and ((item 1 of b) - tLeft) <= 2 and ¬
           ((item 2 of b) - tTop) >= -2 and ((item 2 of b) - tTop) <= 2 and ¬
           ((item 3 of b) - tRight) >= -2 and ((item 3 of b) - tRight) <= 2 and ¬
           ((item 4 of b) - tBottom) >= -2 and ((item 4 of b) - tBottom) <= 2 then
          return POSIX path of (target of w as alias)
        end if
      end try
    end repeat
  end tell
  return ""
end run"#;

/// Arguments passed to the Finder lookup script: window id and rounded bounds edges.
pub fn finder_script_arguments(window_number: i64, bounds: CGRect) -> Vec<String> {
    let min_x = bounds.origin.x.min(bounds.origin.x + bounds.size.width);
    let max_x = bounds.origin.x.max(bounds.origin.x + bounds.size.width);
    let min_y = bounds.origin.y.min(bounds.origin.y + bounds.size.height);
    let max_y = bounds.origin.y.max(bounds.origin.y + bounds.size.height);
    vec![
        window_number.to_string(),
        (min_x.round() as i64).to_string(),
        (min_y.round() as i64).to_string(),
        (max_x.round() as i64).to_string(),
        (max_y.round() as i64).to_string(),
    ]
}

/// Cleans the script output: trims whitespace and one trailing slash (except for `/`).
pub fn clean_finder_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.ends_with('/') && trimmed.chars().count() > 1 {
        return Some(trimmed[..trimmed.len() - 1].to_string());
    }
    Some(trimmed.to_string())
}

fn query_finder_path_via_applescript(window_number: i64, bounds: CGRect) -> Option<String> {
    let mut child = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(FINDER_SCRIPT)
        .arg("--")
        .args(finder_script_arguments(window_number, bounds))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + APPLESCRIPT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => return None,
        }
    };
    if !status.success() {
        return None;
    }
    let mut out = Vec::new();
    child.stdout.take()?.read_to_end(&mut out).ok()?;
    clean_finder_path(&String::from_utf8(out).ok()?)
}

fn abs_time() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

struct FinderCacheEntry {
    window_number: i64,
    path: Option<String>,
    expires_at: f64,
}

/// Side effects of a paste, so the activation logic can run without real events.
pub trait PasteHooks {
    /// Activates the app with `pid`.
    fn activate(&mut self, pid: i32);
    /// Clicks at the paste point; `false` if the events could not be made.
    fn post_click(&mut self) -> bool;
    /// Process id of the frontmost app.
    fn frontmost_pid(&mut self) -> Option<i32>;
    /// Sends Command-V; `false` if the events could not be made.
    fn post_paste_shortcut(&mut self) -> bool;
}

/// Clicks first (raising the hovered window), activates the target if needed, waits up to
/// `timeout_seconds` for it to be frontmost and only then sends Command-V.
pub fn perform_paste_with_activation_check(
    target_pid: Option<i32>,
    hooks: &mut dyn PasteHooks,
    timeout_seconds: f64,
    initial_settle_ms: u64,
    poll_interval_ms: u64,
) -> bool {
    let Some(target_pid) = target_pid else {
        return false;
    };
    if !hooks.post_click() {
        return false;
    }
    if hooks.frontmost_pid() != Some(target_pid) {
        hooks.activate(target_pid);
    }
    let deadline = Instant::now() + Duration::from_secs_f64(timeout_seconds.max(0.0));
    if initial_settle_ms > 0 {
        std::thread::sleep(Duration::from_millis(initial_settle_ms));
    }
    while hooks.frontmost_pid() != Some(target_pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(poll_interval_ms));
    }
    if hooks.frontmost_pid() != Some(target_pid) {
        return false;
    }
    hooks.post_paste_shortcut()
}

/// Virtual key code of Command.
const KVK_COMMAND: u16 = 0x37;
/// Virtual key code of V.
const KVK_ANSI_V: u16 = 0x09;

/// Makes all four Command-V events first and posts nothing unless all exist; then posts
/// Command down (flags changed), V down, V up, Command up (flags changed).
pub fn post_command_v_paste_events(
    make_key_event: &mut dyn FnMut(u16, bool) -> Option<CFRetained<CGEvent>>,
    post: &mut dyn FnMut(&CGEvent),
    key_hold_ms: u64,
) -> bool {
    let Some(cmd_down) = make_key_event(KVK_COMMAND, true) else {
        return false;
    };
    let Some(key_down) = make_key_event(KVK_ANSI_V, true) else {
        return false;
    };
    let Some(key_up) = make_key_event(KVK_ANSI_V, false) else {
        return false;
    };
    let Some(cmd_up) = make_key_event(KVK_COMMAND, false) else {
        return false;
    };
    CGEvent::set_type(Some(&cmd_down), CGEventType::FlagsChanged);
    CGEvent::set_flags(Some(&cmd_down), CGEventFlags::MaskCommand);
    CGEvent::set_flags(Some(&key_down), CGEventFlags::MaskCommand);
    CGEvent::set_flags(Some(&key_up), CGEventFlags::MaskCommand);
    CGEvent::set_type(Some(&cmd_up), CGEventType::FlagsChanged);
    CGEvent::set_flags(Some(&cmd_up), CGEventFlags::empty());

    post(&cmd_down);
    post(&key_down);
    if key_hold_ms > 0 {
        std::thread::sleep(Duration::from_millis(key_hold_ms));
    }
    post(&key_up);
    post(&cmd_up);
    true
}

fn target_pid_at(point: CGPoint) -> Option<i32> {
    let me = my_pid();
    if ax::is_process_trusted() {
        if let Some(el) =
            AxElement::system_wide().and_then(|s| s.element_at(point.x as f32, point.y as f32))
        {
            if let Some(pid) = el.pid() {
                if pid > 0 && pid != me {
                    let (name, bundle) = app_identity(pid);
                    if !is_ignored_app(&name, &bundle) {
                        return Some(pid);
                    }
                }
            }
        }
    }
    let list = window_list()?;
    list.iter()
        .find(|w| is_candidate_window(w, point, me, true))
        .and_then(|w| w.owner_pid)
}

fn new_event_source() -> Option<CFRetained<CGEventSource>> {
    CGEventSource::new(CGEventSourceStateID::Private)
        .or_else(|| CGEventSource::new(CGEventSourceStateID::HIDSystemState))
}

struct LivePasteHooks {
    source: Option<CFRetained<CGEventSource>>,
    point: CGPoint,
}

impl PasteHooks for LivePasteHooks {
    fn activate(&mut self, pid: i32) {
        autoreleasepool(|_| {
            if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
                app.activateWithOptions(NSApplicationActivationOptions::empty());
            }
        });
    }

    fn post_click(&mut self) -> bool {
        let make = |t: CGEventType| {
            CGEvent::new_mouse_event(self.source.as_deref(), t, self.point, CGMouseButton::Left)
        };
        let (Some(mv), Some(down), Some(up)) = (
            make(CGEventType::MouseMoved),
            make(CGEventType::LeftMouseDown),
            make(CGEventType::LeftMouseUp),
        ) else {
            return false;
        };
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&mv));
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&down));
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&up));
        true
    }

    fn frontmost_pid(&mut self) -> Option<i32> {
        autoreleasepool(|_| {
            NSWorkspace::sharedWorkspace()
                .frontmostApplication()
                .map(|a| a.processIdentifier())
        })
    }

    fn post_paste_shortcut(&mut self) -> bool {
        let source = self.source.clone();
        post_command_v_paste_events(
            &mut |key, down| CGEvent::new_keyboard_event(source.as_deref(), key, down),
            &mut |event| CGEvent::post(CGEventTapLocation::HIDEventTap, Some(event)),
            8,
        )
    }
}

/// Drop-target detector and paste-at-point dispatcher. Safe to share between threads.
#[derive(Default)]
pub struct DropTargetProbe {
    finder_cache: Mutex<Vec<FinderCacheEntry>>,
}

impl DropTargetProbe {
    /// Creates a probe with an empty Finder cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Probes what is under normalized `(norm_x, norm_y)` on `display_id`.
    pub fn probe(&self, norm_x: f64, norm_y: f64, display_id: u32) -> DropTargetResult {
        let point = screen_point(norm_x, norm_y, display_id);
        if let Some(result) = self.probe_via_accessibility(point) {
            return result;
        }
        self.probe_via_cg_window_list(point)
    }

    fn probe_via_accessibility(&self, point: CGPoint) -> Option<DropTargetResult> {
        if !ax::is_process_trusted() {
            return None;
        }
        match probe_accessibility_sync(point) {
            AxProbeOutcome::Resolved(result) => Some(result),
            AxProbeOutcome::FinderNeedsAppleScriptFallback {
                window_number,
                bounds,
            } => Some(self.finder_folder_or_downloads(window_number, bounds)),
            AxProbeOutcome::FallbackToCgWindowList => None,
        }
    }

    fn finder_folder_or_downloads(&self, window_number: i64, bounds: CGRect) -> DropTargetResult {
        if window_number != 0 {
            if let Some(folder) = self.resolve_finder_folder(window_number, bounds) {
                let url = NSURL::fileURLWithPath(&NSString::from_str(&folder));
                if let Some(dir) = validate_local_directory_url(&url, false) {
                    return folder_result(&dir);
                }
            }
        }
        DropTargetResult::downloads()
    }

    fn probe_via_cg_window_list(&self, point: CGPoint) -> DropTargetResult {
        let Some(list) = window_list() else {
            return DropTargetResult::downloads();
        };
        match window_hit(&list, point, my_pid()) {
            WindowHit::Nothing => DropTargetResult::desktop(),
            WindowHit::Finder {
                window_number,
                bounds,
            } => self.finder_folder_or_downloads(window_number, bounds),
            WindowHit::App(owner) => DropTargetResult::new("app", &owner),
        }
    }

    fn resolve_finder_folder(&self, window_number: i64, bounds: CGRect) -> Option<String> {
        let now = abs_time();
        {
            let cache = self.finder_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = cache
                .iter()
                .find(|e| e.window_number == window_number && e.expires_at > now)
            {
                return hit.path.clone();
            }
        }
        let resolved = query_finder_path_via_applescript(window_number, bounds);
        let expiry = abs_time() + FINDER_CACHE_TTL;
        let mut cache = self.finder_cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|e| !(e.window_number == window_number || e.expires_at <= now));
        if cache.len() >= FINDER_CACHE_MAX {
            cache.remove(0);
        }
        cache.push(FinderCacheEntry {
            window_number,
            path: resolved.clone(),
            expires_at: expiry,
        });
        resolved
    }

    /// Clicks at normalized `(norm_x, norm_y)` on `display_id` to focus the app there and
    /// sends Command-V. `false` without event permission or when the target cannot be
    /// brought to the front.
    pub fn paste_at(&self, norm_x: f64, norm_y: f64, display_id: u32) -> bool {
        if !CGPreflightPostEventAccess() {
            return false;
        }
        let point = screen_point(norm_x, norm_y, display_id);
        let target = target_pid_at(point);
        let mut hooks = LivePasteHooks {
            source: new_event_source(),
            point,
        };
        perform_paste_with_activation_check(target, &mut hooks, 0.20, 50, 15)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::{new_uuid_string, temporary_directory};
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(
                self.0.join("ReadOnly"),
                std::fs::Permissions::from_mode(0o755),
            );
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn file_url_string(path: &Path) -> String {
        NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
            .absoluteString()
            .unwrap()
            .to_string()
    }

    // Port of testParseLocalDirectoryURLHandlesPercentEncodingUnicodeSchemesAndPermissions.
    #[test]
    fn parse_local_directory_url_handles_encoding_schemes_and_permissions() {
        let root = temporary_directory().join(format!("polter-ax-url-{}", new_uuid_string()));
        let _c = Cleanup(root.clone());
        let cjk = root.join("Drop Test \u{6d4b}\u{8bd5}\u{76ee}\u{5f55} \u{65e5}\u{672c}\u{8a9e}");
        let regular = root.join("readme.txt");
        let read_only = root.join("ReadOnly");
        let app_package = root.join("Fake.app");
        std::fs::create_dir_all(&cjk).unwrap();
        std::fs::create_dir_all(&read_only).unwrap();
        std::fs::create_dir_all(&app_package).unwrap();
        std::fs::write(&regular, b"hi").unwrap();
        std::fs::set_permissions(&read_only, std::fs::Permissions::from_mode(0o555)).unwrap();

        let canonical = PathBuf::from(resolve_canonical_path(&cjk.to_string_lossy()));

        let with_slash = file_url_string(&cjk);
        assert!(with_slash.starts_with("file:///"));
        assert_eq!(
            parse_local_directory_url(&with_slash, false),
            Some(canonical.clone())
        );
        let no_slash = with_slash
            .strip_suffix('/')
            .unwrap_or(&with_slash)
            .to_string();
        assert_eq!(
            parse_local_directory_url(&no_slash, false),
            Some(canonical.clone())
        );

        let localhost = no_slash.replacen("file:///", "file://localhost/", 1);
        assert_eq!(
            parse_local_directory_url(&localhost, false),
            Some(canonical.clone())
        );
        let remote = no_slash.replacen("file:///", "file://evil.example.com/", 1);
        assert_eq!(parse_local_directory_url(&remote, false), None);

        let url = NSURL::fileURLWithPath(&NSString::from_str(&cjk.to_string_lossy()));
        assert_eq!(
            parse_local_directory_url_attribute(Some(&AttributeValue::Url(url)), false),
            Some(canonical.clone())
        );
        assert_eq!(
            parse_local_directory_url_attribute(
                Some(&AttributeValue::Text(with_slash.clone())),
                false
            ),
            Some(canonical.clone())
        );
        assert_eq!(parse_local_directory_url_attribute(None, false), None);
        assert_eq!(
            parse_local_directory_url_attribute(Some(&AttributeValue::Other), false),
            None
        );

        for bad in [
            "",
            "   \n  ",
            "https://example.com/folder",
            "http://localhost/tmp",
            "smb://server/share",
            "afp://server/share",
            "javascript:alert(1)",
        ] {
            assert_eq!(parse_local_directory_url(bad, false), None, "{bad:?}");
        }
        assert_eq!(
            parse_local_directory_url(&cjk.to_string_lossy(), false),
            None
        );

        assert_eq!(
            parse_local_directory_url(&file_url_string(&regular), false),
            None
        );
        assert_eq!(
            parse_local_directory_url(&file_url_string(&root.join("MissingDir")), false),
            None
        );

        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(
                parse_local_directory_url(&file_url_string(&read_only), false),
                None
            );
        }

        assert_eq!(
            parse_local_directory_url(&file_url_string(&app_package), true),
            None
        );
        assert!(parse_local_directory_url(&file_url_string(&app_package), false).is_some());
    }

    // Port of testDropTargetResultJSONObjectAndEquality.
    #[test]
    fn drop_target_result_json_and_equality() {
        let folder = DropTargetResult::with_path(
            "folder",
            "Drop Test \u{6d4b}\u{8bd5}\u{76ee}\u{5f55}",
            "/tmp/Drop Test \u{6d4b}\u{8bd5}\u{76ee}\u{5f55}",
        );
        assert_eq!(folder.paste_shortcut, "\u{2318}V");
        assert_eq!(
            folder.to_json(),
            "{\"kind\":\"folder\",\"label\":\"Drop Test \u{6d4b}\u{8bd5}\u{76ee}\u{5f55}\",\"pasteShortcut\":\"\u{2318}V\",\"path\":\"\\/tmp\\/Drop Test \u{6d4b}\u{8bd5}\u{76ee}\u{5f55}\"}"
        );
        let desktop = DropTargetResult::new("desktop", "Desktop");
        assert_eq!(
            desktop.to_json(),
            "{\"kind\":\"desktop\",\"label\":\"Desktop\",\"pasteShortcut\":\"\u{2318}V\"}"
        );
        assert!(desktop.path.is_none());
        let app = DropTargetResult::new("app", "TextEdit");
        assert_eq!(app, DropTargetResult::new("app", "TextEdit"));
        assert_ne!(app, desktop);
    }

    #[derive(Default)]
    struct Recorder {
        order: Vec<&'static str>,
        activated: Vec<i32>,
        pastes: usize,
        polls: usize,
        frontmost: Vec<Option<i32>>,
        fixed_front: Option<i32>,
    }

    impl PasteHooks for Recorder {
        fn activate(&mut self, pid: i32) {
            self.order.push("activate");
            self.activated.push(pid);
        }
        fn post_click(&mut self) -> bool {
            self.order.push("click");
            true
        }
        fn frontmost_pid(&mut self) -> Option<i32> {
            self.polls += 1;
            if self.frontmost.is_empty() {
                self.fixed_front
            } else {
                let v = self.frontmost[0];
                if self.frontmost.len() > 1 {
                    self.frontmost.remove(0);
                }
                v
            }
        }
        fn post_paste_shortcut(&mut self) -> bool {
            self.pastes += 1;
            true
        }
    }

    // Port of testPasteAtAbortsWhenTargetActivationFailsOrMismatches.
    #[test]
    fn paste_aborts_when_target_activation_fails_or_mismatches() {
        let mut r = Recorder {
            fixed_front: Some(9999),
            ..Default::default()
        };
        assert!(!perform_paste_with_activation_check(
            Some(4242),
            &mut r,
            0.03,
            5,
            5
        ));
        assert_eq!(r.order, ["click", "activate"]);
        assert_eq!(r.activated, [4242]);
        assert_eq!(r.pastes, 0);

        let mut r = Recorder {
            frontmost: vec![Some(1111), Some(1111), Some(4242)],
            ..Default::default()
        };
        assert!(perform_paste_with_activation_check(
            Some(4242),
            &mut r,
            0.10,
            5,
            5
        ));
        assert_eq!(r.activated.len(), 1);
        assert_eq!(r.pastes, 1);

        let mut r = Recorder {
            fixed_front: Some(4242),
            ..Default::default()
        };
        assert!(perform_paste_with_activation_check(
            Some(4242),
            &mut r,
            0.05,
            0,
            5
        ));
        assert!(r.activated.is_empty());
        assert_eq!(r.pastes, 1);

        let mut r = Recorder {
            fixed_front: Some(1234),
            ..Default::default()
        };
        assert!(!perform_paste_with_activation_check(
            None, &mut r, 0.05, 0, 5
        ));
        assert!(r.activated.is_empty());
        assert!(r.order.is_empty());
        assert_eq!(r.pastes, 0);
    }

    // Port of testPostCommandVPasteEventsAllocatesAllFourBeforePosting.
    #[test]
    fn post_command_v_allocates_all_four_before_posting() {
        let mut created = 0;
        let mut posted = 0;
        let ok = post_command_v_paste_events(
            &mut |key, down| {
                created += 1;
                if created == 4 {
                    return None;
                }
                CGEvent::new_keyboard_event(None, key, down)
            },
            &mut |_| posted += 1,
            0,
        );
        assert!(!ok);
        assert_eq!(posted, 0);

        let mut types = Vec::new();
        let ok = post_command_v_paste_events(
            &mut |key, down| CGEvent::new_keyboard_event(None, key, down),
            &mut |e| types.push(CGEvent::r#type(Some(e))),
            0,
        );
        assert!(ok);
        assert_eq!(
            types,
            [
                CGEventType::FlagsChanged,
                CGEventType::KeyDown,
                CGEventType::KeyUp,
                CGEventType::FlagsChanged
            ]
        );
    }

    fn rect(x: f64, y: f64, w: f64, h: f64) -> CGRect {
        CGRect::new(CGPoint::new(x, y), CGSize::new(w, h))
    }

    fn win(pid: i32, owner: &str, r: CGRect) -> WindowInfo {
        WindowInfo {
            owner_pid: Some(pid),
            layer: Some(0),
            alpha: Some(1.0),
            bounds: Some(r),
            owner_name: Some(owner.to_string()),
            number: Some(77),
        }
    }

    #[test]
    fn window_list_decision_table() {
        let p = CGPoint::new(50.0, 50.0);
        let full = rect(0.0, 0.0, 100.0, 100.0);
        let me = 10;
        assert_eq!(window_hit(&[], p, me), WindowHit::Nothing);
        let own = win(me, "Polter", full);
        let menu = WindowInfo {
            layer: Some(25),
            ..win(1, "Menu", full)
        };
        let clear = WindowInfo {
            alpha: Some(0.01),
            ..win(2, "Clear", full)
        };
        let tiny = win(3, "Tiny", rect(49.0, 49.0, 1.5, 10.0));
        let elsewhere = win(4, "Far", rect(200.0, 200.0, 10.0, 10.0));
        let dock = win(5, "Dock", full);
        let blank = win(6, "  ", full);
        let no_layer = WindowInfo {
            layer: None,
            ..win(7, "NoLayer", full)
        };
        let finder = win(8, " Finder ", full);
        let text = win(9, "TextEdit", full);
        let list = vec![
            own.clone(),
            menu,
            clear,
            tiny,
            elsewhere,
            dock,
            blank,
            no_layer,
            finder.clone(),
            text.clone(),
        ];
        assert_eq!(
            window_hit(&list, p, me),
            WindowHit::Finder {
                window_number: 77,
                bounds: full
            }
        );
        assert_eq!(
            window_hit(&[text.clone(), finder], p, me),
            WindowHit::App("TextEdit".into())
        );
        // Edges: max edges are outside.
        assert_eq!(
            window_hit(std::slice::from_ref(&text), CGPoint::new(100.0, 50.0), me),
            WindowHit::Nothing
        );
        assert_eq!(
            window_hit(std::slice::from_ref(&text), CGPoint::new(0.0, 0.0), me),
            WindowHit::App("TextEdit".into())
        );
        // A missing pid is a candidate for probing but not for the paste target.
        let no_pid = WindowInfo {
            owner_pid: None,
            ..text
        };
        assert!(is_candidate_window(&no_pid, p, me, false));
        assert!(!is_candidate_window(&no_pid, p, me, true));
        assert!(!is_candidate_window(&own, p, me, true));
    }

    #[test]
    fn hit_app_classification() {
        assert_eq!(classify_hit_app(0, 1, "X", "x"), HitApp::Fallback);
        assert_eq!(classify_hit_app(5, 5, "X", "x"), HitApp::Fallback);
        assert_eq!(classify_hit_app(2, 1, "Dock", ""), HitApp::Fallback);
        assert_eq!(
            classify_hit_app(2, 1, "", "com.apple.Spotlight"),
            HitApp::Fallback
        );
        assert_eq!(
            classify_hit_app(2, 1, "", "com.apple.finder"),
            HitApp::Finder
        );
        assert_eq!(classify_hit_app(2, 1, "Finder", ""), HitApp::Finder);
        assert_eq!(
            classify_hit_app(2, 1, "", "com.example.app"),
            HitApp::App("com.example.app".into())
        );
        assert_eq!(
            classify_hit_app(2, 1, "Notes", "x"),
            HitApp::App("Notes".into())
        );
        assert_eq!(classify_hit_app(2, 1, "", ""), HitApp::Fallback);
    }

    #[test]
    fn screen_point_clamps_and_handles_empty_bounds() {
        let b = rect(-1920.0, -180.0, 1920.0, 1080.0);
        let p = screen_point_in_bounds(0.5, 2.0, b);
        assert_eq!((p.x, p.y), (-960.0, 900.0));
        let p = screen_point_in_bounds(-1.0, 0.0, b);
        assert_eq!((p.x, p.y), (-1920.0, -180.0));
        let p = screen_point_in_bounds(0.5, 0.5, rect(0.0, 0.0, 0.0, 10.0));
        assert_eq!((p.x, p.y), (0.0, 0.0));
    }

    #[test]
    fn finder_script_helpers() {
        assert_eq!(
            finder_script_arguments(42, rect(10.4, 20.5, 100.0, 50.2)),
            ["42", "10", "21", "110", "71"]
        );
        assert_eq!(
            clean_finder_path(" /Users/me/Docs/\n").as_deref(),
            Some("/Users/me/Docs")
        );
        assert_eq!(clean_finder_path("/").as_deref(), Some("/"));
        assert_eq!(clean_finder_path(" \n"), None);
    }

    #[test]
    fn folder_label_is_last_component() {
        let r = folder_result(Path::new("/tmp/My Folder"));
        assert_eq!(r.kind, "folder");
        assert_eq!(r.label, "My Folder");
        assert_eq!(r.path.as_deref(), Some("/tmp/My Folder"));
    }
}
