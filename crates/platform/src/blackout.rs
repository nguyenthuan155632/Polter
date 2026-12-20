//! Blacks out the physical displays while the picture sent to viewers stays as it is.
//!
//! Every online display but the host's own virtual display gets an all-black gamma formula
//! (`CGSetDisplayTransferByFormula` with zero maximum); `CGDisplayRestoreColorSyncSettings`
//! puts the ColorSync profiles back. Screen capture reads the frame buffer before the display's
//! transfer table, so the stream is unchanged. macOS drops the gamma changes of a process when
//! it exits, so a crash or quit lights the displays up again by itself.
//!
//! Night Shift, True Tone, a display reconfiguration or waking from sleep can reset the table,
//! and a display attached later starts lit: the caller calls [`black_out`] again from time to
//! time while the screen should stay dark.

use objc2_core_graphics::{
    CGDisplayModelNumber, CGDisplayRestoreColorSyncSettings, CGDisplayVendorNumber, CGError,
    CGSetDisplayTransferByFormula,
};

use crate::cg::{connected_screens, CGDirectDisplayID};

/// Vendor and product number of the host's virtual display (see `VirtualMonitor::new`).
const OWN_VIRTUAL_DISPLAY: (u32, u32) = (0x5456, 1);

/// Whether this system can black out its displays; always on macOS.
pub fn blackout_offered() -> bool {
    true
}

/// Turns every physical display black; the number of displays that took it.
pub fn black_out() -> usize {
    connected_screens()
        .into_iter()
        .filter(|&id| is_physical(CGDisplayVendorNumber(id), CGDisplayModelNumber(id)))
        .filter(|&id| darken(id))
        .count()
}

/// Puts every display's ColorSync colours back.
pub fn light_up() {
    CGDisplayRestoreColorSyncSettings();
}

/// Sets an all-black transfer formula on one display.
fn darken(id: CGDirectDisplayID) -> bool {
    CGSetDisplayTransferByFormula(id, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0)
        == CGError::Success
}

/// Whether a display with this vendor and product number shows on a real screen.
fn is_physical(vendor: u32, product: u32) -> bool {
    (vendor, product) != OWN_VIRTUAL_DISPLAY
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_own_virtual_display_is_left_alone() {
        assert!(!is_physical(0x5456, 1));
        assert!(is_physical(0x610, 0xa050));
        assert!(is_physical(0x5456, 2));
    }
}
