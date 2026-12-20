//! Linux injection: XTEST on X11 and the wlr virtual pointer and virtual keyboard protocols on
//! Wayland, behind one [`backend::Injector`] seam. Windows builds the session, the key table
//! and the seam too, with `SendInput` behind it (`src/windows.rs`).

pub(crate) mod backend;
pub(crate) mod keys;
#[cfg(target_os = "linux")]
mod portal;
mod session;
#[cfg(target_os = "linux")]
mod slots;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
mod x11;

pub use keys::evdev_code;
pub use session::{PlatformInputSession, WindowFrame, WindowTarget};

use crate::service::DaemonServiceError;

/// The macOS Lock Screen helper. Linux has no such helper: injected input reaches the lock screen
/// the same way as any other window, so it is never enabled. Checked with XTEST under i3lock,
/// xscreensaver and xsecurelock (packaging/linux/e2e/lock-test.sh), the wlroots virtual keyboard
/// under swaylock with the input inhibitor and with ext-session-lock, and the RemoteDesktop
/// portal under GNOME Shell's lock screen, whose session and frames carry on while locked
/// (packaging/linux/portal/gnome-lock-test.sh). Neither has Windows: its sign-in and UAC screens
/// are secure desktops that no user program may drive.
pub struct PrivilegedDaemonService;

impl PrivilegedDaemonService {
    /// Always `false` here.
    pub fn is_enabled() -> bool {
        false
    }

    /// Always fails here: there is no helper to register.
    pub fn set_enabled(_enabled: bool) -> Result<(), DaemonServiceError> {
        Err(DaemonServiceError::Failed(
            "The Lock Screen helper is only available on macOS.".into(),
        ))
    }
}

/// The helper's entry point (`--daemon`); here it reports that there is none and exits.
pub fn run_daemon() -> ! {
    eprintln!("The Lock Screen helper is only available on macOS.");
    std::process::exit(2);
}

/// Whether a password prompt has grabbed the keyboard so that only a helper reaches it; never on
/// Linux, where injected input reaches the lock screen itself. The viewer learns of a lock from
/// the window watch (`locked`), which shows the whole screen while it lasts.
#[cfg(target_os = "linux")]
pub fn secure_typing_active() -> bool {
    false
}

/// Whether a secure desktop (UAC prompt, Ctrl+Alt+Del, sign-in screen) has the input.
#[cfg(target_os = "windows")]
pub fn secure_typing_active() -> bool {
    polter_win_system::input::secure_typing_active()
}

/// Seconds since boot, counting time asleep (the performance counter).
#[cfg(target_os = "windows")]
pub fn uptime_seconds() -> f64 {
    polter_win_system::clock::uptime_seconds()
}

/// Seconds since boot on the monotonic clock.
#[cfg(target_os = "linux")]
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

/// Wakes a blanked display. Windows wakes it through the power request of `polter-platform`
/// and the injected input itself, so there is nothing to do here.
#[cfg(target_os = "windows")]
pub fn rouse_display() {}

/// Wakes a blanked display. On X11 the screen saver is reset; on Wayland the injected input
/// itself wakes the outputs.
#[cfg(target_os = "linux")]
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
        #[cfg(target_os = "linux")]
        assert!(!secure_typing_active());
        let a = uptime_seconds();
        assert!(a > 0.0 && uptime_seconds() >= a);
    }
}
