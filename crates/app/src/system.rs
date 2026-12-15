//! Small system services: computer name, device type, versions, user defaults, the login item,
//! running copies of the app, URLs and the general pasteboard.

use std::collections::HashMap;
use std::ffi::{c_char, c_void};
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::OnceLock;

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString, NSRunningApplication, NSWorkspace};
use objc2_core_foundation::{CFRetained, CFString};
use objc2_foundation::{NSBundle, NSDictionary, NSProcessInfo, NSString, NSUserDefaults, NSURL};
use polter_brand::{APP_NAME, BUNDLE_ID};

#[link(name = "SystemConfiguration", kind = "framework")]
extern "C" {
    fn SCDynamicStoreCopyComputerName(store: *const c_void, encoding: *mut u32) -> *mut CFString;
}

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOServiceMatching(name: *const c_char) -> *mut c_void;
    fn IOServiceGetMatchingService(main_port: u32, matching: *mut c_void) -> u32;
    fn IOObjectRelease(object: u32) -> i32;
}

#[link(name = "ServiceManagement", kind = "framework")]
extern "C" {}

/// The computer name (System Settings > Sharing), like `Host.current().localizedName`.
pub fn computer_name() -> Option<String> {
    // SAFETY: a NULL store and encoding pointer are allowed; the result follows the copy rule.
    let raw = unsafe { SCDynamicStoreCopyComputerName(std::ptr::null(), std::ptr::null_mut()) };
    let raw = NonNull::new(raw)?;
    // SAFETY: `raw` is a +1 CFString returned by a Copy function.
    let name = unsafe { CFRetained::from_raw(raw) };
    Some(name.to_string())
}

/// Name reported to viewers and peers: the computer name, else "Mac".
pub fn device_name() -> String {
    computer_name().unwrap_or_else(|| "Mac".to_string())
}

/// "laptop" when the Mac has a battery, else "desktop".
pub fn local_device_type() -> &'static str {
    static TYPE: OnceLock<&'static str> = OnceLock::new();
    TYPE.get_or_init(|| {
        // SAFETY: the name is a NUL-terminated C string; the matching dictionary is consumed by
        // IOServiceGetMatchingService; a found service is released once.
        unsafe {
            let matching = IOServiceMatching(c"AppleSmartBattery".as_ptr());
            if matching.is_null() {
                return "desktop";
            }
            let service = IOServiceGetMatchingService(0, matching);
            if service != 0 {
                IOObjectRelease(service);
                "laptop"
            } else {
                "desktop"
            }
        }
    })
}

/// `CFBundleShortVersionString` of the running bundle.
pub fn bundle_version() -> Option<String> {
    let key = NSString::from_str("CFBundleShortVersionString");
    let value = NSBundle::mainBundle().objectForInfoDictionaryKey(&key)?;
    value.downcast_ref::<NSString>().map(|s| s.to_string())
}

/// Version shown to viewers and the CLI: the bundle version, else "dev".
pub fn app_version() -> String {
    bundle_version().unwrap_or_else(|| "dev".to_string())
}

/// `major.minor.patch` of the running macOS.
pub fn os_version_string() -> String {
    let v = NSProcessInfo::processInfo().operatingSystemVersion();
    format!("{}.{}.{}", v.majorVersion, v.minorVersion, v.patchVersion)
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

/// String value of a user default.
pub fn default_string(key: &str) -> Option<String> {
    NSUserDefaults::standardUserDefaults()
        .stringForKey(&NSString::from_str(key))
        .map(|s| s.to_string())
}

/// Stores a string user default.
pub fn set_default_string(key: &str, value: &str) {
    let value = NSString::from_str(value);
    // SAFETY: an NSString is a property-list object.
    unsafe {
        NSUserDefaults::standardUserDefaults()
            .setObject_forKey(Some(&value), &NSString::from_str(key));
    }
}

/// Boolean user default.
pub fn default_bool(key: &str) -> bool {
    NSUserDefaults::standardUserDefaults().boolForKey(&NSString::from_str(key))
}

/// Stores a boolean user default.
pub fn set_default_bool(key: &str, value: bool) {
    NSUserDefaults::standardUserDefaults().setBool_forKey(value, &NSString::from_str(key));
}

/// String-to-string dictionary user default; other values are skipped.
pub fn default_string_map(key: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(dict) =
        NSUserDefaults::standardUserDefaults().dictionaryForKey(&NSString::from_str(key))
    else {
        return out;
    };
    for k in dict.allKeys().iter() {
        if let Some(v) = dict.objectForKey(&k) {
            if let Some(s) = v.downcast_ref::<NSString>() {
                out.insert(k.to_string(), s.to_string());
            }
        }
    }
    out
}

/// Stores a string-to-string dictionary user default.
pub fn set_default_string_map(key: &str, map: &HashMap<String, String>) {
    let keys: Vec<Retained<NSString>> = map.keys().map(|k| NSString::from_str(k)).collect();
    let values: Vec<Retained<NSString>> = map.values().map(|v| NSString::from_str(v)).collect();
    let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
    let value_refs: Vec<&NSString> = values.iter().map(|v| &**v).collect();
    let dict = NSDictionary::from_slices(&key_refs, &value_refs);
    // SAFETY: a dictionary of strings is a property-list object.
    unsafe {
        NSUserDefaults::standardUserDefaults()
            .setObject_forKey(Some(&dict), &NSString::from_str(key));
    }
}

/// `SMAppServiceStatusEnabled`.
pub const LOGIN_ITEM_ENABLED: isize = 1;
/// `SMAppServiceStatusRequiresApproval`.
pub const LOGIN_ITEM_REQUIRES_APPROVAL: isize = 2;

fn main_app_service() -> Option<Retained<AnyObject>> {
    let class = AnyClass::get(c"SMAppService")?;
    // SAFETY: `+[SMAppService mainAppService]` takes no arguments and returns an object.
    unsafe { msg_send![class, mainAppService] }
}

/// Status of the app's login item (`SMAppService.mainApp.status`), -1 when unavailable.
pub fn login_item_status() -> isize {
    objc2::rc::autoreleasepool(|_| match main_app_service() {
        // SAFETY: `-[SMAppService status]` takes no arguments and returns an NSInteger.
        Some(service) => unsafe { msg_send![&*service, status] },
        None => -1,
    })
}

/// Whether the login item is enabled.
pub fn launch_at_login() -> bool {
    login_item_status() == LOGIN_ITEM_ENABLED
}

fn error_text(error: *mut AnyObject) -> String {
    if error.is_null() {
        return "The operation couldn’t be completed.".to_string();
    }
    // SAFETY: a non-null out error is an NSError; `localizedDescription` returns an NSString.
    let text: Retained<NSString> = unsafe { msg_send![&*error, localizedDescription] };
    text.to_string()
}

/// Registers or unregisters the login item.
pub fn set_launch_at_login(enabled: bool) -> Result<(), String> {
    objc2::rc::autoreleasepool(|_| {
        let service =
            main_app_service().ok_or_else(|| "Login items are unavailable.".to_string())?;
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let ok: Bool = if enabled {
            // SAFETY: the selector takes an `NSError **` out parameter and returns BOOL.
            unsafe { msg_send![&*service, registerAndReturnError: &mut error] }
        } else {
            // SAFETY: the selector takes an `NSError **` out parameter and returns BOOL.
            unsafe { msg_send![&*service, unregisterAndReturnError: &mut error] }
        };
        if ok.as_bool() {
            Ok(())
        } else {
            Err(error_text(error))
        }
    })
}

/// Process ids of other running copies of the app.
pub fn other_running_copies() -> Vec<Retained<NSRunningApplication>> {
    let me = std::process::id() as i32;
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(BUNDLE_ID))
        .iter()
        .filter(|app| app.processIdentifier() != me)
        .collect()
}

/// Opens a URL with its default app.
pub fn open_url(url: &str) -> bool {
    match NSURL::URLWithString(&NSString::from_str(url)) {
        Some(url) => NSWorkspace::sharedWorkspace().openURL(&url),
        None => false,
    }
}

/// Replaces the general pasteboard with plain text.
pub fn copy_to_general_pasteboard(text: &str) {
    let pb = NSPasteboard::generalPasteboard();
    pb.clearContents();
    // SAFETY: NSPasteboardTypeString is an immutable AppKit constant.
    pb.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
}

/// The app bundle that contains this executable (resolving a CLI symlink), else the installed
/// copy in /Applications, else the one in ~/Applications.
pub fn resolve_app_bundle_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
        if let Some(bundle) = exe
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
        {
            if bundle.extension().is_some_and(|e| e == "app") {
                return bundle.to_path_buf();
            }
        }
    }
    let system = PathBuf::from(format!("/Applications/{APP_NAME}.app"));
    if system.exists() {
        return system;
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join(format!("Applications/{APP_NAME}.app"))
}
