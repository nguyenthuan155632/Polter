//! Virtual displays on Linux, made by the display server through `polter-desktop`: on X11 a
//! spare output or a widened Xvfb or Xvnc screen, on Sway, Hyprland and Wayfire a headless
//! output, on GNOME a Mutter virtual monitor, on KDE Plasma a KWin virtual output. The display
//! stays while its [`VirtualMonitor`] lives; one a crashed run left behind is found again with
//! [`VirtualMonitor::adopt`] (GNOME and KDE remove theirs with the process, so there is nothing
//! to find there).

use std::fmt;

use polter_desktop::{Desktop, VirtualSlot};

use crate::screens::CGDirectDisplayID;

/// Largest side of a virtual display in pixels.
pub const LARGEST_PIXELS: u32 = 8192;

/// Why the virtual display could not be created or configured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VirtualMonitorError {
    /// This desktop cannot make virtual displays.
    Unsupported,
    /// The display server refused; the text says why.
    Refused(String),
}

impl VirtualMonitorError {
    /// HTTP status the API answers with.
    pub fn status(&self) -> u16 {
        match self {
            VirtualMonitorError::Unsupported => 501,
            VirtualMonitorError::Refused(_) => 500,
        }
    }
}

impl fmt::Display for VirtualMonitorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VirtualMonitorError::Unsupported => f.write_str(
                "This desktop cannot make a virtual display: it needs an X server with a free \
                 output (or Xvfb or Xvnc with room to grow), Sway 1.8 or later, Hyprland, \
                 Wayfire 0.9 or later with its ipc and ipc-rules plugins, GNOME on Wayland, or \
                 KDE Plasma 6 compositing with OpenGL and Polter installed from its package \
                 (KDE gives virtual displays only to programs its menu entries name).",
            ),
            VirtualMonitorError::Refused(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for VirtualMonitorError {}

/// A virtual display; removed when dropped.
#[derive(Debug)]
pub struct VirtualMonitor {
    desktop: Desktop,
    slot: VirtualSlot,
    id: CGDirectDisplayID,
    kept: bool,
}

impl VirtualMonitor {
    /// Makes the display of `slot` at `width` x `height` points (twice the pixels with
    /// `retina` where the desktop scales outputs), or takes over and resizes the one there is.
    pub fn open(
        slot: VirtualSlot,
        width: usize,
        height: usize,
        retina: bool,
    ) -> Result<Self, VirtualMonitorError> {
        let desktop = polter_desktop::detect();
        if polter_desktop::virtual_output(&desktop, slot).is_none()
            && !polter_desktop::virtual_offered(&desktop)
        {
            return Err(VirtualMonitorError::Unsupported);
        }
        let mut monitor = VirtualMonitor {
            desktop,
            slot,
            id: 0,
            kept: false,
        };
        monitor.configure(width, height, retina)?;
        Ok(monitor)
    }

    /// The display of `slot` a run before this one left behind, if any.
    pub fn adopt(slot: VirtualSlot) -> Option<Self> {
        let desktop = polter_desktop::detect();
        let id = polter_desktop::virtual_output(&desktop, slot)?;
        Some(VirtualMonitor {
            desktop,
            slot,
            id,
            kept: false,
        })
    }

    /// Display id of the virtual display.
    pub fn display_id(&self) -> CGDirectDisplayID {
        self.id
    }

    /// Resizes the display; true when it has the new size.
    pub fn configure(
        &mut self,
        width: usize,
        height: usize,
        retina: bool,
    ) -> Result<bool, VirtualMonitorError> {
        let side = |v: usize| u32::try_from(v).unwrap_or(u32::MAX);
        let id = polter_desktop::add_virtual(
            &self.desktop,
            self.slot,
            side(width),
            side(height),
            retina,
        )
        .map_err(VirtualMonitorError::Refused)?;
        self.id = id;
        Ok(true)
    }

    /// Removes the display now, reporting what went wrong.
    pub fn close(mut self) -> Result<(), VirtualMonitorError> {
        self.kept = true;
        polter_desktop::remove_virtual(&self.desktop, self.slot)
            .map_err(VirtualMonitorError::Refused)
    }
}

impl Drop for VirtualMonitor {
    fn drop(&mut self) {
        if !self.kept {
            let _ = polter_desktop::remove_virtual(&self.desktop, self.slot);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_carry_their_status() {
        assert_eq!(VirtualMonitorError::Unsupported.status(), 501);
        let refused = VirtualMonitorError::Refused("no room".into());
        assert_eq!(refused.status(), 500);
        assert_eq!(refused.to_string(), "no room");
    }
}
