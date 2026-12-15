//! CoreGraphics and ColorSync helpers shared by the display modules.

use std::ptr::NonNull;
use std::time::{Duration, Instant};

use objc2_core_foundation::{
    kCFRunLoopDefaultMode, CFRetained, CFRunLoop, CFRunLoopRunResult, CFString, CFUUID,
};
use objc2_core_graphics::{CGError, CGGetOnlineDisplayList};

/// Display identifier used by CoreGraphics.
pub type CGDirectDisplayID = u32;

#[link(name = "ColorSync", kind = "framework")]
extern "C" {
    fn CGDisplayCreateUUIDFromDisplayID(display: u32) -> *mut CFUUID;
}

extern "C" {
    fn pthread_main_np() -> i32;
    #[link_name = "CGDisplayIsInMirrorSet"]
    fn cg_display_is_in_mirror_set(display: u32) -> i32;
}

/// Whether the display is part of a mirroring set (`CGDisplayIsInMirrorSet`).
pub(crate) fn display_is_in_mirror_set(id: CGDirectDisplayID) -> bool {
    // SAFETY: the function takes any display id.
    unsafe { cg_display_is_in_mirror_set(id) != 0 }
}

/// Lists the online displays, or an empty list when CoreGraphics fails.
pub fn online_displays() -> Vec<CGDirectDisplayID> {
    let mut count: u32 = 0;
    // SAFETY: a null list with a valid count pointer asks for the count only.
    if unsafe { CGGetOnlineDisplayList(0, std::ptr::null_mut(), &mut count) } != CGError::Success {
        return Vec::new();
    }
    let mut ids: Vec<CGDirectDisplayID> = vec![0; count as usize];
    // SAFETY: `ids` holds `count` elements and `count` is a valid pointer.
    if unsafe { CGGetOnlineDisplayList(count, ids.as_mut_ptr(), &mut count) } != CGError::Success {
        return Vec::new();
    }
    ids.truncate(count as usize);
    ids
}

/// Lower-case UUID string of a display, or `None` when ColorSync has none.
pub(crate) fn display_uuid_string(id: CGDirectDisplayID) -> Option<String> {
    // SAFETY: the function takes any display id and returns a +1 CFUUID or null.
    let raw = unsafe { CGDisplayCreateUUIDFromDisplayID(id) };
    let raw = NonNull::new(raw)?;
    // SAFETY: the pointer is a non-null CFUUID returned with a +1 retain count.
    let uuid: CFRetained<CFUUID> = unsafe { CFRetained::from_raw(raw) };
    let string: CFRetained<CFString> = CFUUID::new_string(None, Some(&uuid))?;
    Some(string.to_string().to_lowercase())
}

/// Whether the calling thread is the main thread.
pub(crate) fn is_main_thread() -> bool {
    // SAFETY: pthread_main_np has no preconditions.
    unsafe { pthread_main_np() != 0 }
}

/// Waits for `duration`, running the main run loop meanwhile when called on the main thread so
/// that main-queue work (screen-parameter changes, virtual display callbacks) proceeds.
pub(crate) fn wait(duration: Duration) {
    if !is_main_thread() {
        std::thread::sleep(duration);
        return;
    }
    let deadline = Instant::now() + duration;
    loop {
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        let left = (deadline - now).as_secs_f64();
        // SAFETY: reading an immutable CoreFoundation constant.
        let mode = unsafe { kCFRunLoopDefaultMode };
        let result = CFRunLoop::run_in_mode(mode, left, false);
        if result == CFRunLoopRunResult::Finished {
            // No sources yet: the run loop returns at once, so sleep briefly instead of spinning.
            let left = deadline.saturating_duration_since(Instant::now());
            std::thread::sleep(Duration::from_millis(10).min(left));
        }
    }
}
