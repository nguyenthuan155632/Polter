//! Virtual displays need compositor support that Linux desktops do not offer to other programs,
//! and an indirect display driver on Windows that the host does not ship, so creating one always
//! fails with [`VirtualMonitorError::Unsupported`].

use std::fmt;

use crate::screens::CGDirectDisplayID;

/// Name of the system in messages.
#[cfg(target_os = "linux")]
pub(crate) const SYSTEM_NAME: &str = "Linux";
/// Name of the system in messages.
#[cfg(target_os = "windows")]
pub(crate) const SYSTEM_NAME: &str = "Windows";

/// Why the virtual display could not be created or configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualMonitorError {
    /// This system has no virtual display support.
    Unsupported,
}

impl fmt::Display for VirtualMonitorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "virtual displays are not available on {SYSTEM_NAME}")
    }
}

impl std::error::Error for VirtualMonitorError {}

/// A virtual monitor; never created on this system.
#[derive(Debug)]
pub struct VirtualMonitor {
    id: CGDirectDisplayID,
}

impl VirtualMonitor {
    /// Always fails: see the module documentation.
    pub fn new(_name: &str) -> Result<Self, VirtualMonitorError> {
        Err(VirtualMonitorError::Unsupported)
    }

    /// Display id of the virtual display.
    pub fn display_id(&self) -> CGDirectDisplayID {
        self.id
    }

    /// Always fails: see the module documentation.
    pub fn configure(
        &self,
        _width: usize,
        _height: usize,
        _retina: bool,
    ) -> Result<bool, VirtualMonitorError> {
        Err(VirtualMonitorError::Unsupported)
    }
}
