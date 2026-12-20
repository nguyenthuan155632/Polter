//! Display and system services of the host: display enumeration and rows, display modes and
//! "match screen", the virtual display, capture and control permissions, display sleep
//! prevention, whether the screen is locked or showing the screen saver, and blacking out the
//! physical displays while a viewer works.
//!
//! macOS uses CoreGraphics, AppKit and IOKit. Linux and Windows list their displays and modes
//! through `polter-desktop` (RandR on X11, the output list of Wayland compositors, the display
//! list of `polter-win-media` on Windows); the display service and permission report they share
//! are in the crate root, with the virtual displays of Linux and the stub of Windows. Power
//! control lives in `src/linux/` and `src/windows/`. Everything is re-exported under the same
//! names.
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(target_os = "macos")]
mod blackout;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
#[path = "blackout_none.rs"]
mod blackout;
#[cfg(target_os = "macos")]
mod cg;
#[cfg(target_os = "macos")]
mod cover;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
#[path = "cover_none.rs"]
mod cover;
#[cfg(target_os = "macos")]
mod display_mode;
#[cfg(target_os = "macos")]
mod displays;
#[cfg(target_os = "linux")]
mod linux;
mod mode;
#[cfg(target_os = "macos")]
pub mod permissions;
#[cfg(not(target_os = "macos"))]
#[path = "permissions_plain.rs"]
pub mod permissions;
#[cfg(target_os = "macos")]
pub mod power;
#[cfg(not(target_os = "macos"))]
mod screens;
mod settings;
#[cfg(target_os = "linux")]
mod virtual_display;
#[cfg(target_os = "macos")]
mod virtual_monitor;
#[cfg(target_os = "windows")]
mod virtual_none;
#[cfg(target_os = "windows")]
mod windows;

use std::fmt;

#[cfg(target_os = "linux")]
use linux::{blackout, cover};

pub use blackout::{black_out, blackout_offered, light_up};
#[cfg(target_os = "linux")]
pub use blackout::{run_gamma_guard, GAMMA_GUARD_FLAG};
#[cfg(target_os = "macos")]
pub use cg::{connected_screens, CGDirectDisplayID};
pub use cover::screen_covered;
#[cfg(target_os = "macos")]
pub use displays::{screen_display_ids, ScreenSet};
#[cfg(target_os = "linux")]
pub use linux::power;
pub use mode::{ModeChoice, ScreenMode};
#[cfg(not(target_os = "macos"))]
pub use screens::{connected_screens, screen_display_ids, CGDirectDisplayID, ScreenSet};
pub use settings::{
    DisplayRow, DisplaySettings, DisplaySettingsStore, MemorySettingsStore, VirtualSize,
    VIRTUAL_DISPLAY_KEY,
};
#[cfg(target_os = "linux")]
pub use virtual_display::{VirtualMonitor, VirtualMonitorError, LARGEST_PIXELS};
#[cfg(target_os = "macos")]
pub use virtual_monitor::{VirtualMonitor, VirtualMonitorError, LARGEST_PIXELS};
#[cfg(target_os = "windows")]
pub use virtual_none::{VirtualMonitor, VirtualMonitorError};
#[cfg(target_os = "windows")]
pub use windows::power;

/// Error with a user-visible message and the HTTP status the API answers with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemError {
    message: String,
    status: u16,
}

impl SystemError {
    /// Creates an error with the given message and HTTP status.
    pub fn new(message: impl Into<String>, status: u16) -> Self {
        Self {
            message: message.into(),
            status,
        }
    }

    /// Creates an error with status 500.
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(message, 500)
    }

    /// User-visible message.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// HTTP status code.
    pub fn status(&self) -> u16 {
        self.status
    }
}

impl fmt::Display for SystemError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SystemError {}
