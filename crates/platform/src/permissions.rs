//! Screen Recording and Accessibility permission checks and prompts.

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2_app_kit::NSWorkspace;
use objc2_core_foundation::{CFBoolean, CFDictionary, CFString};
use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use objc2_foundation::{NSError, NSString, NSUserDefaults, NSURL};
use objc2_screen_capture_kit::SCShareableContent;
use polter_brand::APP_NAME;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: Option<&CFDictionary>) -> u8;
    static kAXTrustedCheckOptionPrompt: &'static CFString;
}

/// Permission state reported by `/api/status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionStatus {
    /// Screen Recording is granted (`screen`).
    pub screen: bool,
    /// Accessibility is granted (`control`).
    pub control: bool,
}

/// Whether the process is trusted for Accessibility.
fn is_process_trusted() -> bool {
    // SAFETY: AXIsProcessTrusted has no preconditions.
    unsafe { AXIsProcessTrusted() != 0 }
}

/// Current permission state, without prompting.
pub fn status() -> PermissionStatus {
    PermissionStatus {
        screen: CGPreflightScreenCaptureAccess(),
        control: is_process_trusted(),
    }
}

fn screen_prompted_key() -> String {
    format!("{APP_NAME}.screenPermissionPrompted")
}

fn control_prompted_key() -> String {
    format!("{APP_NAME}.controlPermissionPrompted")
}

fn open_settings(url: &str) {
    if let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// Asks for a permission (`screen` or `control`): the system prompt the first time, the
/// matching System Settings pane afterwards. Returns whether it is granted now.
pub fn request(_mtm: MainThreadMarker, name: &str) -> bool {
    let defaults = NSUserDefaults::standardUserDefaults();
    match name {
        "screen" => {
            if CGPreflightScreenCaptureAccess() {
                return true;
            }
            let handler = RcBlock::new(|_: *mut SCShareableContent, _: *mut NSError| {});
            // SAFETY: the completion handler accepts any content and error, including null.
            unsafe {
                SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
                    false, true, &handler,
                );
            }
            let key = NSString::from_str(&screen_prompted_key());
            if !defaults.boolForKey(&key) {
                defaults.setBool_forKey(true, &key);
                return CGRequestScreenCaptureAccess();
            }
            open_settings(
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
            );
            false
        }
        "control" => {
            if is_process_trusted() {
                return true;
            }
            let key = NSString::from_str(&control_prompted_key());
            if !defaults.boolForKey(&key) {
                defaults.setBool_forKey(true, &key);
                // SAFETY: reading an immutable ApplicationServices constant.
                let prompt: &CFString = unsafe { kAXTrustedCheckOptionPrompt };
                let options = CFDictionary::<CFString, CFBoolean>::from_slices(
                    &[prompt],
                    &[CFBoolean::new(true)],
                );
                // SAFETY: the options dictionary maps a CFString key to a CFBoolean.
                return unsafe { AXIsProcessTrustedWithOptions(Some(options.as_opaque())) != 0 };
            }
            open_settings(
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
            );
            false
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompted_keys_use_the_app_name() {
        assert_eq!(
            screen_prompted_key(),
            format!("{APP_NAME}.screenPermissionPrompted")
        );
        assert_eq!(
            control_prompted_key(),
            format!("{APP_NAME}.controlPermissionPrompted")
        );
    }

    #[test]
    fn status_reads_without_prompting() {
        let s = status();
        assert_eq!(s, status());
    }
}
