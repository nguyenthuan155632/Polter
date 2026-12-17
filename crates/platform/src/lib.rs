//! Display and system services of the host: display enumeration and rows, display modes and
//! "match screen", the virtual display, capture and control permissions, and display sleep
//! prevention.
//!
//! macOS uses CoreGraphics, AppKit and IOKit. Linux uses RandR on X11 and the output list of
//! Wayland compositors (through `polter-desktop`); its modules live in `src/linux/` and are
//! re-exported under the same names.
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(target_os = "macos")]
mod cg;
#[cfg(target_os = "macos")]
mod display_mode;
#[cfg(target_os = "macos")]
mod displays;
#[cfg(target_os = "linux")]
mod linux;
mod mode;
#[cfg(target_os = "macos")]
pub mod permissions;
#[cfg(target_os = "macos")]
pub mod power;
mod settings;
#[cfg(target_os = "macos")]
mod virtual_monitor;

use std::fmt;

#[cfg(target_os = "macos")]
pub use cg::{connected_screens, CGDirectDisplayID};
#[cfg(target_os = "macos")]
pub use displays::{screen_display_ids, ScreenSet};
#[cfg(target_os = "linux")]
pub use linux::{
    connected_screens, permissions, power, screen_display_ids, CGDirectDisplayID, ScreenSet,
    VirtualMonitor, VirtualMonitorError,
};
pub use mode::{ModeChoice, ScreenMode};
pub use settings::{
    DisplayRow, DisplaySettings, DisplaySettingsStore, MemorySettingsStore, VirtualSize,
    VIRTUAL_DISPLAY_KEY,
};
#[cfg(target_os = "macos")]
pub use virtual_monitor::{VirtualMonitor, VirtualMonitorError};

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
