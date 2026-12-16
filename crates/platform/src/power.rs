//! Wakes sleeping displays on incoming remote connections and prevents idle display sleep while
//! a viewer is connected.

use std::sync::Mutex;

use objc2_core_foundation::CFString;
use polter_brand::APP_NAME;

type IOReturn = i32;
type IOPMAssertionID = u32;

const K_IO_RETURN_SUCCESS: IOReturn = 0;
const K_IOPM_USER_ACTIVE_LOCAL: u32 = 0;
const K_IOPM_ASSERTION_LEVEL_ON: u32 = 255;
const K_IOPM_ASSERTION_TYPE_PREVENT_USER_IDLE_DISPLAY_SLEEP: &str = "PreventUserIdleDisplaySleep";

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOPMAssertionDeclareUserActivity(
        assertion_name: &CFString,
        user_type: u32,
        assertion_id: *mut IOPMAssertionID,
    ) -> IOReturn;
    fn IOPMAssertionCreateWithName(
        assertion_type: &CFString,
        assertion_level: u32,
        assertion_name: &CFString,
        assertion_id: *mut IOPMAssertionID,
    ) -> IOReturn;
    fn IOPMAssertionRelease(assertion_id: IOPMAssertionID) -> IOReturn;
}

struct PowerState {
    awake_hold: IOPMAssertionID,
    holds_awake: bool,
}

static STATE: Mutex<PowerState> = Mutex::new(PowerState {
    awake_hold: 0,
    holds_awake: false,
});

/// Declares local user activity to wake a dark or sleeping display immediately.
pub fn rouse_display() {
    let name = CFString::from_str(&format!("{APP_NAME} remote desktop session"));
    let mut id: IOPMAssertionID = 0;
    // SAFETY: valid CFString and out pointer.
    let result =
        unsafe { IOPMAssertionDeclareUserActivity(&name, K_IOPM_USER_ACTIVE_LOCAL, &mut id) };
    if result == K_IO_RETURN_SUCCESS {
        // SAFETY: `id` was returned by a successful declaration.
        unsafe { IOPMAssertionRelease(id) };
    }
}

/// Holds a display-sleep prevention assertion while at least one remote viewer is active.
pub fn keep_awake(active: bool) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if active {
        rouse_display();
        if state.holds_awake {
            return;
        }
        let kind = CFString::from_str(K_IOPM_ASSERTION_TYPE_PREVENT_USER_IDLE_DISPLAY_SLEEP);
        let name = CFString::from_str(&format!("Active {APP_NAME} remote desktop session"));
        let mut id: IOPMAssertionID = 0;
        // SAFETY: valid CFStrings and out pointer.
        let result = unsafe {
            IOPMAssertionCreateWithName(&kind, K_IOPM_ASSERTION_LEVEL_ON, &name, &mut id)
        };
        if result == K_IO_RETURN_SUCCESS {
            state.awake_hold = id;
            state.holds_awake = true;
        }
    } else if state.holds_awake {
        // SAFETY: the id was returned by a successful IOPMAssertionCreateWithName.
        unsafe { IOPMAssertionRelease(state.awake_hold) };
        state.awake_hold = 0;
        state.holds_awake = false;
    }
}

/// Whether the display-sleep prevention assertion is held.
pub fn holds_awake() -> bool {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).holds_awake
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_assertion_is_taken_once_and_released() {
        keep_awake(false);
        assert!(!holds_awake());
        keep_awake(true);
        assert!(holds_awake());
        let first = STATE.lock().map(|s| s.awake_hold).unwrap_or(0);
        assert_ne!(first, 0);
        keep_awake(true);
        let second = STATE.lock().map(|s| s.awake_hold).unwrap_or(0);
        assert_eq!(first, second);
        keep_awake(false);
        assert!(!holds_awake());
        keep_awake(false);
        assert!(!holds_awake());
    }
}
