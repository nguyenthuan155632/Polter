//! Keeps the display and system awake while a viewer is connected, and wakes a dark display.
//!
//! Power requests are handle based (not tied to a thread like `SetThreadExecutionState`), so
//! the request survives the thread that took it and is dropped explicitly.

use std::sync::Mutex;

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Power::{
    PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired, PowerRequestSystemRequired,
    PowerSetRequest, SetThreadExecutionState, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
};
use windows::Win32::System::Threading::{
    POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT,
};

use crate::wide::to_wide;

struct Held(HANDLE);

// SAFETY: a power request handle may be used and closed from any thread.
unsafe impl Send for Held {}

static REQUEST: Mutex<Option<Held>> = Mutex::new(None);

/// Wakes a dark or sleeping display now: a zero-distance mouse move counts as user input and
/// resets the idle timers, and a one-shot execution state turns the display on.
pub fn rouse_display() {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    // SAFETY: one well-formed input event.
    unsafe {
        SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        SetThreadExecutionState(ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
    }
}

/// Holds (`true`) or releases (`false`) a request that keeps the display on and the system
/// awake. Idempotent; `true` also wakes the display.
pub fn keep_awake(active: bool) -> Result<(), String> {
    let mut held = REQUEST.lock().unwrap_or_else(|e| e.into_inner());
    if active {
        rouse_display();
        if held.is_some() {
            return Ok(());
        }
        let mut reason = to_wide("Remote desktop session");
        let context = REASON_CONTEXT {
            Version: 0, // POWER_REQUEST_CONTEXT_VERSION
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: PWSTR(reason.as_mut_ptr()),
            },
        };
        // SAFETY: the reason string outlives the call (the API copies it).
        let handle = unsafe { PowerCreateRequest(&context) }
            .map_err(|e| format!("PowerCreateRequest: {e}"))?;
        // SAFETY: valid request handle.
        let display = unsafe { PowerSetRequest(handle, PowerRequestDisplayRequired) };
        // SAFETY: as above.
        let system = unsafe { PowerSetRequest(handle, PowerRequestSystemRequired) };
        if let Err(e) = display.and(system) {
            // SAFETY: handle from PowerCreateRequest, closed once.
            let _ = unsafe { CloseHandle(handle) };
            return Err(format!("PowerSetRequest: {e}"));
        }
        *held = Some(Held(handle));
    } else if let Some(Held(handle)) = held.take() {
        // SAFETY: valid request handle, cleared and closed once.
        unsafe {
            let _ = PowerClearRequest(handle, PowerRequestDisplayRequired);
            let _ = PowerClearRequest(handle, PowerRequestSystemRequired);
            let _ = CloseHandle(handle);
        }
    }
    Ok(())
}

/// Whether the keep-awake request is held.
pub fn holds_awake() -> bool {
    REQUEST.lock().map(|h| h.is_some()).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_is_taken_once_and_released() {
        keep_awake(false).unwrap();
        assert!(!holds_awake());
        keep_awake(true).expect("power request");
        assert!(holds_awake());
        keep_awake(true).unwrap();
        assert!(holds_awake());
        keep_awake(false).unwrap();
        assert!(!holds_awake());
    }
}
