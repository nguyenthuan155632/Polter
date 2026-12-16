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
pub const FINDER_MEMO_LIFE: f64 = 2.5;
/// Most cached Finder window lookups.
pub const FINDER_CACHE_MAX: usize = 64;
/// Longest AppleScript Finder lookup.
pub const APPLESCRIPT_TIMEOUT: Duration = Duration::from_millis(600);

/// Window owners never treated as drop targets.
pub const SKIPPED_OWNERS: [&str; 6] = [
    "Window Server",
    "Dock",
    "Control Center",
    "Notification Center",
    "SystemUIServer",
    "Spotlight",
];
/// Bundle ids never treated as drop targets.
pub const SKIPPED_APPS: [&str; 5] = [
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
    pub paste_keys: String,
}

impl DropTargetResult {
    /// A result without a path and with the default paste shortcut.
    pub fn new(kind: &str, label: &str) -> Self {
        Self {
            kind: kind.to_string(),
            label: label.to_string(),
            path: None,
            paste_keys: DEFAULT_PASTE_SHORTCUT.to_string(),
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
        push_string(&mut out, &self.paste_keys);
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
pub enum AttrValue {
    /// A URL value.
    Url(Retained<NSURL>),
    /// A string value.
    Text(String),
    /// Any other value.
    Other,
}

/// Maps normalized `(x, y)` (clamped to `[0, 1]`) into `bounds`; zero for empty bounds.
pub fn screen_point_in_bounds(unit_x: f64, unit_y: f64, bounds: CGRect) -> CGPoint {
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
        bounds.origin.x + clamp(unit_x) * bounds.size.width,
        bounds.origin.y + clamp(unit_y) * bounds.size.height,
    )
}

/// Maps normalized `(x, y)` on `display_id` to global screen coordinates.
pub fn spot_on_screen(unit_x: f64, unit_y: f64, display_id: u32) -> CGPoint {
    screen_point_in_bounds(unit_x, unit_y, CGDisplayBounds(display_id))
}

/// Parses a `file://` URL string (percent-encoding, spaces, any script) into the canonical
/// path of an existing, writable local directory.
pub fn folder_from_file_url(raw: &str, refuse_bundles: bool) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    autoreleasepool(|_| {
        let url = NSURL::URLWithString(&NSString::from_str(trimmed))?;
        vet_folder_url(&url, refuse_bundles)
    })
}

/// Parses an Accessibility URL or string attribute into a writable local directory path.
pub fn parse_local_directory_url_attribute(
    value: Option<&AttrValue>,
    refuse_bundles: bool,
) -> Option<PathBuf> {
    match value? {
        AttrValue::Url(url) => vet_folder_url(url, refuse_bundles),
        AttrValue::Text(s) => folder_from_file_url(s, refuse_bundles),
        AttrValue::Other => None,
    }
}

fn vet_folder_url(url: &NSURL, refuse_bundles: bool) -> Option<PathBuf> {
    if !url.isFileURL() {
        return None;
    }
    if let Some(host) = url.host() {
        let host = host.to_string();
        if !host.is_empty() && host.to_lowercase() != "localhost" {
            return None;
        }
    }
    let given_path = url.path()?.to_string();
    if given_path.is_empty() || !given_path.starts_with('/') {
        return None;
    }
    let canonical = resolve_canonical_path(&given_path);
    let resolved_path = PathBuf::from(&canonical);
    if !std::fs::metadata(&resolved_path).is_ok_and(|m| m.is_dir()) || !is_writable(&resolved_path)
    {
        return None;
    }
    if refuse_bundles && is_bundle(&canonical) {
        return None;
    }
    Some(resolved_path)
}

fn is_bundle(path: &str) -> bool {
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

fn folder_hit(path: &std::path::Path) -> DropTargetResult {
    let path_str = path.to_string_lossy().into_owned();
    let last = crate::paths::file_url_last_path_component(&path_str);
    let label = if last.is_empty() { "Finder" } else { &last };
    DropTargetResult::with_path("folder", label, &path_str)
}

/// Whether an app is one of the system surfaces that never count as drop targets.
pub fn is_ignored_app(name: &str, bundle_id: &str) -> bool {
    SKIPPED_OWNERS.contains(&name) || SKIPPED_APPS.contains(&bundle_id)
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
pub fn classify_hit_app(pid: i32, own_pid: i32, app_name: &str, bundle_id: &str) -> HitApp {
    if pid <= 0 || pid == own_pid {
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
pub fn is_candidate_window(
    w: &WindowInfo,
    point: CGPoint,
    own_pid: i32,
    require_pid: bool,
) -> bool {
    if require_pid {
        match w.owner_pid {
            Some(pid) if pid > 0 && pid != own_pid => {}
            _ => return false,
        }
    } else if w.owner_pid == Some(own_pid) {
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
    !(owner.is_empty() || SKIPPED_OWNERS.contains(&owner.as_str()))
}

/// What the window list says is at a point.
#[derive(Clone, Debug, PartialEq)]
pub enum WindowHit {
    /// No candidate window: the Desktop.
    Nothing,
    /// A Finder window.
    Finder {
        /// Window number.
        win_number: i64,
        /// Window bounds.
        bounds: CGRect,
    },
    /// Another app's window.
    App(String),
}

/// Topmost candidate window at `point` (the list is front to back).
pub fn window_hit(list: &[WindowInfo], point: CGPoint, own_pid: i32) -> WindowHit {
    for w in list {
        if !is_candidate_window(w, point, own_pid, false) {
            continue;
        }
        let owner = w.trimmed_owner();
        if owner == "Finder" {
            return WindowHit::Finder {
                win_number: w.number.unwrap_or(0),
                bounds: w
                    .bounds
                    .unwrap_or(CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(0.0, 0.0))),
            };
        }
        return WindowHit::App(owner);
    }
    WindowHit::Nothing
}

fn own_pid() -> i32 {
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

fn front_finder_window(point: CGPoint) -> Option<(i64, CGRect)> {
    let list = window_list()?;
    match window_hit(&list, point, own_pid()) {
        WindowHit::Finder { win_number, bounds } => Some((win_number, bounds)),
        _ => None,
    }
}

enum AxFinding {
    Resolved(DropTargetResult),
    FinderNeedsAppleScriptFallback { win_number: i64, bounds: CGRect },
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

fn ax_lookup_blocking(point: CGPoint) -> AxFinding {
    let Some(desktop_element) = AxElement::desktop_element() else {
        return AxFinding::FallbackToCgWindowList;
    };
    let Some(element) = desktop_element.element_at(point.x as f32, point.y as f32) else {
        return AxFinding::FallbackToCgWindowList;
    };
    let pid = match element.pid() {
        Some(pid) if pid > 0 => pid,
        _ => return AxFinding::FallbackToCgWindowList,
    };
    if pid == own_pid() {
        return AxFinding::FallbackToCgWindowList;
    }
    let (name, bundle) = app_identity(pid);
    match classify_hit_app(pid, own_pid(), &name, &bundle) {
        HitApp::Fallback => AxFinding::FallbackToCgWindowList,
        HitApp::Finder => finder_ax_target_blocking(&element, point),
        HitApp::App(label) => AxFinding::Resolved(DropTargetResult::new("app", &label)),
    }
}

fn attr_of(el: &AxElement, name: &str) -> Option<AttrValue> {
    Some(match el.attribute(name)? {
        AxValue::Url(u) => AttrValue::Url(u),
        AxValue::Text(s) => AttrValue::Text(s),
        _ => AttrValue::Other,
    })
}

fn finder_ax_target_blocking(element: &AxElement, point: CGPoint) -> AxFinding {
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
        let url_attr = attr_of(&cur, ax::K_AX_URL);
        if let Some(dir) = parse_local_directory_url_attribute(url_attr.as_ref(), true) {
            return AxFinding::Resolved(folder_hit(&dir));
        }
        cursor = cur.element_attribute(ax::K_AX_PARENT);
    }

    // 2. The enclosing Finder window.
    let Some(ax_window) = owning_window(element) else {
        if on_finder_desktop(element, None) && front_finder_window(point).is_none() {
            return AxFinding::Resolved(DropTargetResult::desktop());
        }
        return AxFinding::FallbackToCgWindowList;
    };

    // 3. AXDocument of the active Finder window or tab.
    let document_attr = attr_of(&ax_window, ax::K_AX_DOCUMENT);
    if let Some(dir) = parse_local_directory_url_attribute(document_attr.as_ref(), false) {
        return AxFinding::Resolved(folder_hit(&dir));
    }

    // 4. The desktop surface versus a special Finder window without AXDocument.
    match front_finder_window(point) {
        None => {
            if on_finder_desktop(element, Some(&ax_window)) {
                return AxFinding::Resolved(DropTargetResult::desktop());
            }
            AxFinding::FallbackToCgWindowList
        }
        Some((win_number, bounds)) => {
            AxFinding::FinderNeedsAppleScriptFallback { win_number, bounds }
        }
    }
}

fn owning_window(element: &AxElement) -> Option<AxElement> {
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

fn on_finder_desktop(element: &AxElement, window: Option<&AxElement>) -> bool {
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
pub fn finder_script_arguments(win_number: i64, bounds: CGRect) -> Vec<String> {
    let low_x = bounds.origin.x.min(bounds.origin.x + bounds.size.width);
    let high_x = bounds.origin.x.max(bounds.origin.x + bounds.size.width);
    let low_y = bounds.origin.y.min(bounds.origin.y + bounds.size.height);
    let high_y = bounds.origin.y.max(bounds.origin.y + bounds.size.height);
    vec![
        win_number.to_string(),
        (low_x.round() as i64).to_string(),
        (low_y.round() as i64).to_string(),
        (high_x.round() as i64).to_string(),
        (high_y.round() as i64).to_string(),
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

fn ask_finder_script(win_number: i64, bounds: CGRect) -> Option<String> {
    let mut child = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(FINDER_SCRIPT)
        .arg("--")
        .args(finder_script_arguments(win_number, bounds))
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
    win_number: i64,
    path: Option<String>,
    good_until: f64,
}

/// Side effects of a paste, so the activation logic can run without real events.
pub trait PasteHooks {
    /// Activates the app with `pid`.
    fn activate(&mut self, pid: i32);
    /// Clicks at the paste point; `false` if the events could not be made.
    fn send_click(&mut self) -> bool;
    /// Process id of the frontmost app.
    fn front_pid(&mut self) -> Option<i32>;
    /// Sends Command-V; `false` if the events could not be made.
    fn send_paste_keys(&mut self) -> bool;
}

/// Clicks first (raising the hovered window), activates the target if needed, waits up to
/// `limit_secs` for it to be frontmost and only then sends Command-V.
pub fn paste_when_front(
    dest_pid: Option<i32>,
    hooks: &mut dyn PasteHooks,
    limit_secs: f64,
    first_rest_ms: u64,
    recheck_ms: u64,
) -> bool {
    let Some(dest_pid) = dest_pid else {
        return false;
    };
    if !hooks.send_click() {
        return false;
    }
    if hooks.front_pid() != Some(dest_pid) {
        hooks.activate(dest_pid);
    }
    let deadline = Instant::now() + Duration::from_secs_f64(limit_secs.max(0.0));
    if first_rest_ms > 0 {
        std::thread::sleep(Duration::from_millis(first_rest_ms));
    }
    while hooks.front_pid() != Some(dest_pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(recheck_ms));
    }
    if hooks.front_pid() != Some(dest_pid) {
        return false;
    }
    hooks.send_paste_keys()
}

/// Virtual key code of Command.
const KVK_COMMAND: u16 = 0x37;
/// Virtual key code of V.
const KVK_ANSI_V: u16 = 0x09;

/// Makes all four Command-V events first and posts nothing unless all exist; then posts
/// Command down (flags changed), V down, V up, Command up (flags changed).
pub fn send_cmd_v(
    key_event_for: &mut dyn FnMut(u16, bool) -> Option<CFRetained<CGEvent>>,
    post: &mut dyn FnMut(&CGEvent),
    hold_ms: u64,
) -> bool {
    let Some(cmd_down) = key_event_for(KVK_COMMAND, true) else {
        return false;
    };
    let Some(key_down) = key_event_for(KVK_ANSI_V, true) else {
        return false;
    };
    let Some(key_up) = key_event_for(KVK_ANSI_V, false) else {
        return false;
    };
    let Some(cmd_up) = key_event_for(KVK_COMMAND, false) else {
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
    if hold_ms > 0 {
        std::thread::sleep(Duration::from_millis(hold_ms));
    }
    post(&key_up);
    post(&cmd_up);
    true
}

fn pid_under(point: CGPoint) -> Option<i32> {
    let me = own_pid();
    if ax::is_process_trusted() {
        if let Some(el) =
            AxElement::desktop_element().and_then(|s| s.element_at(point.x as f32, point.y as f32))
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

    fn send_click(&mut self) -> bool {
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

    fn front_pid(&mut self) -> Option<i32> {
        autoreleasepool(|_| {
            NSWorkspace::sharedWorkspace()
                .frontmostApplication()
                .map(|a| a.processIdentifier())
        })
    }

    fn send_paste_keys(&mut self) -> bool {
        let source = self.source.clone();
        send_cmd_v(
            &mut |key, down| CGEvent::new_keyboard_event(source.as_deref(), key, down),
            &mut |event| CGEvent::post(CGEventTapLocation::HIDEventTap, Some(event)),
            8,
        )
    }
}

/// Drop-target detector and paste-at-point dispatcher. Safe to share between threads.
#[derive(Default)]
pub struct DropTargetProbe {
    finder_memo: Mutex<Vec<FinderCacheEntry>>,
}

impl DropTargetProbe {
    /// Creates a probe with an empty Finder cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Probes what is under normalized `(unit_x, unit_y)` on `display_id`.
    pub fn probe(&self, unit_x: f64, unit_y: f64, display_id: u32) -> DropTargetResult {
        let point = spot_on_screen(unit_x, unit_y, display_id);
        if let Some(result) = self.lookup_by_ax(point) {
            return result;
        }
        self.lookup_by_window_list(point)
    }

    fn lookup_by_ax(&self, point: CGPoint) -> Option<DropTargetResult> {
        if !ax::is_process_trusted() {
            return None;
        }
        match ax_lookup_blocking(point) {
            AxFinding::Resolved(result) => Some(result),
            AxFinding::FinderNeedsAppleScriptFallback { win_number, bounds } => {
                Some(self.finder_folder_or_downloads(win_number, bounds))
            }
            AxFinding::FallbackToCgWindowList => None,
        }
    }

    fn finder_folder_or_downloads(&self, win_number: i64, bounds: CGRect) -> DropTargetResult {
        if win_number != 0 {
            if let Some(folder) = self.finder_folder_for(win_number, bounds) {
                let url = NSURL::fileURLWithPath(&NSString::from_str(&folder));
                if let Some(dir) = vet_folder_url(&url, false) {
                    return folder_hit(&dir);
                }
            }
        }
        DropTargetResult::downloads()
    }

    fn lookup_by_window_list(&self, point: CGPoint) -> DropTargetResult {
        let Some(list) = window_list() else {
            return DropTargetResult::downloads();
        };
        match window_hit(&list, point, own_pid()) {
            WindowHit::Nothing => DropTargetResult::desktop(),
            WindowHit::Finder { win_number, bounds } => {
                self.finder_folder_or_downloads(win_number, bounds)
            }
            WindowHit::App(owner) => DropTargetResult::new("app", &owner),
        }
    }

    fn finder_folder_for(&self, win_number: i64, bounds: CGRect) -> Option<String> {
        let now = abs_time();
        {
            let cache = self.finder_memo.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = cache
                .iter()
                .find(|e| e.win_number == win_number && e.good_until > now)
            {
                return hit.path.clone();
            }
        }
        let resolved = ask_finder_script(win_number, bounds);
        let expiry = abs_time() + FINDER_MEMO_LIFE;
        let mut cache = self.finder_memo.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|e| !(e.win_number == win_number || e.good_until <= now));
        if cache.len() >= FINDER_CACHE_MAX {
            cache.remove(0);
        }
        cache.push(FinderCacheEntry {
            win_number,
            path: resolved.clone(),
            good_until: expiry,
        });
        resolved
    }

    /// Clicks at normalized `(unit_x, unit_y)` on `display_id` to focus the app there and
    /// sends Command-V. `false` without event permission or when the target cannot be
    /// brought to the front.
    pub fn paste_at(&self, unit_x: f64, unit_y: f64, display_id: u32) -> bool {
        if !CGPreflightPostEventAccess() {
            return false;
        }
        let point = spot_on_screen(unit_x, unit_y, display_id);
        let target = pid_under(point);
        let mut hooks = LivePasteHooks {
            source: new_event_source(),
            point,
        };
        paste_when_front(target, &mut hooks, 0.20, 50, 15)
    }
}

#[cfg(test)]
#[path = "probe_tests.rs"]
mod tests;
