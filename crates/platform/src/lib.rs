//! Display and system services of the macOS host: display enumeration and rows, display modes
//! and "match screen", the virtual display, Screen Recording and Accessibility permissions, and
//! display sleep prevention.
#![deny(unsafe_op_in_unsafe_fn)]

mod cg;
mod display_mode;
mod displays;
pub mod permissions;
pub mod power;
mod virtual_monitor;

use std::fmt;

pub use cg::{online_displays, CGDirectDisplayID};
pub use display_mode::{ModeChoice, PlatformDisplayMode};
pub use displays::{
    screen_display_ids, DisplayRow, DisplaySettings, DisplaySettingsStore, MemorySettingsStore,
    PlatformDisplays, VirtualSpec, VIRTUAL_DISPLAY_KEY,
};
pub use virtual_monitor::{VirtualMonitor, VirtualMonitorError};

/// Error with a user-visible message and the HTTP status the API answers with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformError {
    message: String,
    status: u16,
}

impl PlatformError {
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

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PlatformError {}
