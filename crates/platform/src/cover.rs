//! Whether the session's screen is covered: locked, or showing the screen saver. A shared window
//! cannot be seen or typed into then; the lock screen or screen saver covers every display.
//!
//! The lock is read from the session dictionary (`CGSSessionScreenIsLocked`); a screen saver
//! that has not locked yet is an on-screen window of the screen saver or login window at or
//! above the screen saver window level. One look costs well under a millisecond and is kept for
//! [`COVER_MEMO_LIFE`], so every window watch of the host shares it.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use objc2::rc::autoreleasepool;
use objc2::runtime::AnyObject;
use objc2_core_foundation::{CFArray, CFDictionary, CFString};
use objc2_core_graphics::{
    kCGNullWindowID, kCGWindowLayer, kCGWindowOwnerName, CGSessionCopyCurrentDictionary,
    CGWindowListCopyWindowInfo, CGWindowListOption,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};

/// How long one look is reused.
const COVER_MEMO_LIFE: Duration = Duration::from_millis(100);
/// `kCGScreenSaverWindowLevel`.
const SCREEN_SAVER_LEVEL: i64 = 1000;
/// Session dictionary key that is true while the screen is locked.
const SCREEN_LOCKED_KEY: &str = "CGSSessionScreenIsLocked";
/// Owners of the windows that cover the screen while the screen saver runs.
const COVER_OWNERS: [&str; 3] = ["ScreenSaverEngine", "legacyScreenSaver", "loginwindow"];

static MEMO: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

/// Whether the screen is locked or the screen saver is showing.
pub fn screen_covered() -> bool {
    let now = Instant::now();
    let mut memo = MEMO.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, covered)) = *memo {
        if now.duration_since(at) < COVER_MEMO_LIFE {
            return covered;
        }
    }
    let covered = screen_locked() || screen_saver_shown();
    *memo = Some((now, covered));
    covered
}

/// Whether the session's screen is locked.
fn screen_locked() -> bool {
    autoreleasepool(|_| {
        let Some(session) = CGSessionCopyCurrentDictionary() else {
            return false;
        };
        // SAFETY: CFDictionary is toll-free bridged to NSDictionary; `session` outlives the borrow.
        let dict: &NSDictionary =
            unsafe { &*(&*session as *const CFDictionary as *const NSDictionary) };
        let key = NSString::from_str(SCREEN_LOCKED_KEY);
        dict.objectForKey(&key)
            .and_then(|value| value.downcast::<NSNumber>().ok())
            .is_some_and(|locked| locked.boolValue())
    })
}

/// Whether a screen saver or login window covers the screen.
fn screen_saver_shown() -> bool {
    autoreleasepool(|_| {
        let Some(array) = CGWindowListCopyWindowInfo(
            CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
            kCGNullWindowID,
        ) else {
            return false;
        };
        // SAFETY: CFArray is toll-free bridged to NSArray; `array` outlives the borrow.
        let windows: &NSArray<AnyObject> =
            unsafe { &*(&*array as *const CFArray as *const NSArray<AnyObject>) };
        // SAFETY: the window-info keys are immutable framework constants, and CFString is
        // toll-free bridged to NSString.
        let (layer_key, owner_key): (&NSString, &NSString) = unsafe {
            (
                &*(kCGWindowLayer as *const CFString as *const NSString),
                &*(kCGWindowOwnerName as *const CFString as *const NSString),
            )
        };
        windows.iter().any(|item| {
            let Some(window) = item.downcast_ref::<NSDictionary>() else {
                return false;
            };
            let layer = window
                .objectForKey(layer_key)
                .and_then(|value| value.downcast::<NSNumber>().ok())
                .map_or(0, |n| n.longLongValue());
            if layer < SCREEN_SAVER_LEVEL {
                return false;
            }
            window
                .objectForKey(owner_key)
                .and_then(|value| value.downcast::<NSString>().ok())
                .is_some_and(|owner| covers_screen(layer, &owner.to_string()))
        })
    })
}

/// Whether a window of `owner` at `layer` is a screen saver or lock screen covering the screen.
fn covers_screen(layer: i64, owner: &str) -> bool {
    layer >= SCREEN_SAVER_LEVEL && COVER_OWNERS.contains(&owner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_screen_saver_and_login_windows_high_up_cover_the_screen() {
        assert!(covers_screen(1000, "ScreenSaverEngine"));
        assert!(covers_screen(2_147_483_630, "loginwindow"));
        assert!(covers_screen(1000, "legacyScreenSaver"));
        assert!(!covers_screen(25, "loginwindow"));
        assert!(!covers_screen(999, "ScreenSaverEngine"));
        assert!(!covers_screen(1500, "Control Center"));
    }

    #[test]
    fn a_look_is_cheap_and_reused() {
        let started = Instant::now();
        let first = screen_covered();
        assert!(started.elapsed() < Duration::from_millis(50));
        assert_eq!(screen_covered(), first);
    }
}
