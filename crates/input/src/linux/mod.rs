//! Linux injection: XTEST on X11 and the wlr virtual pointer and virtual keyboard protocols on
//! Wayland, behind one [`backend::Injector`] seam.

mod backend;
mod keys;
mod portal;
mod session;
mod slots;
mod wayland;
mod x11;

pub use keys::evdev_code;
pub use session::PlatformInputSession;

use crate::service::DaemonServiceError;

/// The macOS Lock Screen helper. Linux has no such helper: input reaches the lock screen of an
/// X11 or wlroots session the same way as any other window, so it is never enabled.
pub struct PrivilegedDaemonService;

impl PrivilegedDaemonService {
    /// Always `false` on Linux.
    pub fn is_enabled() -> bool {
        false
    }

    /// Always fails on Linux: there is no helper to register.
    pub fn set_enabled(_enabled: bool) -> Result<(), DaemonServiceError> {
        Err(DaemonServiceError::Failed(
            "The Lock Screen helper is only available on macOS.".into(),
        ))
    }
}

/// The helper's entry point (`--daemon`); on Linux it reports that there is none and exits.
pub fn run_daemon() -> ! {
    eprintln!("The Lock Screen helper is only available on macOS.");
    std::process::exit(2);
}

/// Whether a password prompt has grabbed the keyboard; never known on Linux.
pub fn secure_typing_active() -> bool {
    false
}

/// Seconds since boot on the monotonic clock.
pub fn uptime_seconds() -> f64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid out pointer and CLOCK_MONOTONIC a valid clock id.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } != 0 {
        return 0.0;
    }
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
}

/// Wakes a blanked display. On X11 the screen saver is reset; on Wayland the injected input
/// itself wakes the outputs.
pub fn rouse_display() {
    if matches!(polter_desktop::detect(), polter_desktop::Desktop::X11) {
        x11::reset_screen_saver();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_screen_helper_is_unsupported() {
        assert!(!PrivilegedDaemonService::is_enabled());
        assert!(PrivilegedDaemonService::set_enabled(true).is_err());
        assert!(!secure_typing_active());
        let a = uptime_seconds();
        assert!(a > 0.0 && uptime_seconds() >= a);
    }
}
