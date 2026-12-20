//! System services the engine needs, per OS: session IDs, display-change and wake notices, the
//! latency-critical activity while sessions exist, and the cursor state sent to viewers.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::capture::ScreenFeed;

pub(crate) use imp::{new_session_id, ScreenWatch};

pub(crate) use crate::policy::CursorReport;

/// Called (from any thread) when displays were added, removed or woke up.
pub(crate) type ScreensChanged = Arc<dyn Fn() + Send + Sync>;

/// Current cursor report of a capture; `None` once `cancel` is set while waiting.
pub(crate) fn cursor_report(capture: &ScreenFeed, cancel: &AtomicBool) -> Option<CursorReport> {
    imp::cursor_report(capture, cancel)
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    use block2::RcBlock;
    use dispatch2::DispatchQueue;
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{NSWorkspace, NSWorkspaceScreensDidWakeNotification};
    use objc2_core_graphics::{
        CGDisplayChangeSummaryFlags, CGDisplayRegisterReconfigurationCallback,
        CGDisplayRemoveReconfigurationCallback, CGError,
    };
    use objc2_foundation::{
        NSActivityOptions, NSNotification, NSObjectProtocol, NSProcessInfo, NSString, NSUUID,
    };

    use super::{CursorReport, ScreensChanged};
    use crate::capture::ScreenFeed;
    use crate::cursor::sample_cursor;
    use crate::policy;

    /// A new random session ID.
    pub(crate) fn new_session_id() -> String {
        NSUUID::new().UUIDString().to_string()
    }

    /// Reads the current cursor shape on the main queue (AppKit vends it there).
    pub(crate) fn cursor_report(
        _capture: &ScreenFeed,
        cancel: &AtomicBool,
    ) -> Option<CursorReport> {
        let (tx, rx) = mpsc::channel();
        DispatchQueue::main().exec_async(move || {
            let _ = tx.send(sample_cursor());
        });
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(shape) => return Some(CursorReport::Shape(shape)),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if cancel.load(Ordering::SeqCst) {
                        return None;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    /// Objective-C object handed between engine threads.
    struct ObjcToken(Retained<ProtocolObject<dyn NSObjectProtocol>>);
    // SAFETY: Activity and observer tokens are opaque, immutable objects only passed back to
    // NSProcessInfo / NSNotificationCenter, which accept them from any thread.
    unsafe impl Send for ObjcToken {}

    fn observer_object(token: &ObjcToken) -> &objc2::runtime::AnyObject {
        let object: &ProtocolObject<dyn NSObjectProtocol> = &token.0;
        object.as_ref()
    }

    unsafe extern "C-unwind" fn on_screens_changed(
        _display: u32,
        flags: CGDisplayChangeSummaryFlags,
        notice_info: *mut c_void,
    ) {
        if notice_info.is_null() || !policy::display_change_needs_restart(flags.0) {
            return;
        }
        // SAFETY: `notice_info` is the watch's context, alive while registered.
        let notify = unsafe { &*notice_info.cast::<ScreensChanged>() };
        notify();
    }

    /// Display reconfiguration and wake observers plus the activity assertion.
    pub(crate) struct ScreenWatch {
        notify: ScreensChanged,
        context: NonNull<ScreensChanged>,
        wake_watcher: Option<ObjcToken>,
        reconfig_hooked: bool,
        activity: Option<ObjcToken>,
    }

    // SAFETY: `context` points to a heap closure owned by this value and only read by the
    // reconfiguration callback; the other fields are `Send`.
    unsafe impl Send for ScreenWatch {}

    impl ScreenWatch {
        pub(crate) fn new(notify: ScreensChanged) -> ScreenWatch {
            let context = NonNull::from(Box::leak(Box::new(notify.clone())));
            ScreenWatch {
                notify,
                context,
                wake_watcher: None,
                reconfig_hooked: false,
                activity: None,
            }
        }

        /// Watches displays and holds the activity while `active`.
        pub(crate) fn set_active(&mut self, active: bool, reason: &str) {
            if active {
                self.watch();
                if self.activity.is_none() {
                    let reason = NSString::from_str(reason);
                    let options = NSActivityOptions(
                        NSActivityOptions::UserInitiated.0 | NSActivityOptions::LatencyCritical.0,
                    );
                    let token = NSProcessInfo::processInfo()
                        .beginActivityWithOptions_reason(options, &reason);
                    self.activity = Some(ObjcToken(token));
                }
            } else {
                self.unwatch();
                if let Some(token) = self.activity.take() {
                    // SAFETY: The token came from `beginActivityWithOptions_reason`.
                    unsafe { NSProcessInfo::processInfo().endActivity(&token.0) };
                }
            }
        }

        fn watch(&mut self) {
            if self.wake_watcher.is_none() {
                let notify = self.notify.clone();
                let block = RcBlock::new(move |_note: NonNull<NSNotification>| notify());
                let center = NSWorkspace::sharedWorkspace().notificationCenter();
                // SAFETY: The notification name is an AppKit constant and the block has the
                // observer signature.
                let token = unsafe {
                    center.addObserverForName_object_queue_usingBlock(
                        Some(NSWorkspaceScreensDidWakeNotification),
                        None,
                        None,
                        &block,
                    )
                };
                self.wake_watcher = Some(ObjcToken(token));
            }
            if !self.reconfig_hooked {
                // SAFETY: The callback matches the CoreGraphics signature and the context lives
                // as long as this value, which unregisters it before freeing it.
                let status = unsafe {
                    CGDisplayRegisterReconfigurationCallback(
                        Some(on_screens_changed),
                        self.context.as_ptr().cast(),
                    )
                };
                if status == CGError::Success {
                    self.reconfig_hooked = true;
                }
            }
        }

        fn unwatch(&mut self) {
            if let Some(observer) = self.wake_watcher.take() {
                let center = NSWorkspace::sharedWorkspace().notificationCenter();
                // SAFETY: The token came from this notification center.
                unsafe { center.removeObserver(observer_object(&observer)) };
            }
            if self.reconfig_hooked {
                // SAFETY: Unregisters the callback registered with the same context.
                unsafe {
                    CGDisplayRemoveReconfigurationCallback(
                        Some(on_screens_changed),
                        self.context.as_ptr().cast(),
                    );
                }
                self.reconfig_hooked = false;
            }
        }
    }

    impl Drop for ScreenWatch {
        fn drop(&mut self) {
            self.unwatch();
            // SAFETY: The context came from `Box::into_raw` and the callback is unregistered.
            drop(unsafe { Box::from_raw(self.context.as_ptr()) });
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::sync::atomic::AtomicBool;

    use super::CursorReport;
    #[cfg(target_os = "windows")]
    use super::ScreensChanged;
    use crate::capture::ScreenFeed;

    /// Fills `bytes` from the system random source; false when it failed.
    #[cfg(target_os = "linux")]
    fn system_random(bytes: &mut [u8; 16]) -> bool {
        // SAFETY: `bytes` is a valid writable buffer of the given length.
        let filled = unsafe { libc::getrandom(bytes.as_mut_ptr().cast(), bytes.len(), 0) };
        filled == bytes.len() as isize
    }

    /// Fills `bytes` from the system random source; false when it failed.
    #[cfg(target_os = "windows")]
    fn system_random(bytes: &mut [u8; 16]) -> bool {
        polter_win_system::random::fill_random(bytes)
    }

    /// A new random session ID (UUID in upper case, as on macOS).
    pub(crate) fn new_session_id() -> String {
        #[cfg(target_os = "linux")]
        if let Ok(text) = std::fs::read_to_string("/proc/sys/kernel/random/uuid") {
            let id = text.trim().to_ascii_uppercase();
            if id.len() == 36 {
                return id;
            }
        }
        let mut bytes = [0u8; 16];
        if !system_random(&mut bytes) {
            let now = crate::clock::monotonic_host_ns() as u128 ^ u128::from(std::process::id());
            bytes = now.to_le_bytes();
        }
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
        format!(
            "{}-{}-{}-{}-{}",
            &hex[0..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        )
    }

    /// The capture backend tracks the cursor itself.
    pub(crate) fn cursor_report(
        capture: &ScreenFeed,
        _cancel: &AtomicBool,
    ) -> Option<CursorReport> {
        Some(capture.cursor_report())
    }

    #[cfg(target_os = "linux")]
    pub(crate) use crate::linux::screen_watch::ScreenWatch;

    /// Captures follow resolution changes and report lost outputs themselves, and nothing
    /// throttles a background process (the display stays awake through the power request of
    /// `polter-platform`), so there is nothing to hold here.
    #[cfg(target_os = "windows")]
    pub(crate) struct ScreenWatch;

    #[cfg(target_os = "windows")]
    impl ScreenWatch {
        pub(crate) fn new(_notify: ScreensChanged) -> ScreenWatch {
            ScreenWatch
        }

        pub(crate) fn set_active(&mut self, _active: bool, _reason: &str) {}
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn session_ids_look_like_uuids() {
            let a = super::new_session_id();
            let b = super::new_session_id();
            assert_eq!(a.len(), 36);
            assert_ne!(a, b);
            assert_eq!(a, a.to_ascii_uppercase());
        }
    }
}
