//! Linux and Windows ask for no capture or input permission: the host may capture and control
//! the screen whenever the desktop is supported. On an unsupported desktop both are reported
//! missing and [`problem`] says why. On Windows, input that an elevated window or the secure
//! desktop blocks is reported per event by `polter-input` instead.

use polter_desktop::Desktop;

/// Permission state reported by `/api/status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionStatus {
    /// The screen can be captured (`screen`).
    pub screen: bool,
    /// Input can be injected (`control`).
    pub control: bool,
}

/// Current permission state.
pub fn status() -> PermissionStatus {
    let supported = !matches!(polter_desktop::detect(), Desktop::Unsupported(_));
    PermissionStatus {
        screen: supported,
        control: supported,
    }
}

/// Why the desktop cannot be captured or controlled, if it cannot.
pub fn problem() -> Option<String> {
    match polter_desktop::detect() {
        Desktop::Unsupported(why) => Some(why),
        _ => None,
    }
}

/// Nothing to ask for; returns whether `screen` or `control` is available.
pub fn request(name: &str) -> bool {
    let s = status();
    match name {
        "screen" => s.screen,
        "control" => s.control,
        _ => false,
    }
}
