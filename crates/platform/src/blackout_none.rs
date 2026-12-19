//! Linux and Windows cannot black out their displays for a viewer: the screen stays lit.

/// Whether this system can black out its displays; never on this system.
pub const BLACKOUT_OFFERED: bool = false;

/// Turns every physical display black; does nothing on this system.
pub fn black_out() -> usize {
    0
}

/// Puts every display's colours back; nothing to do on this system.
pub fn light_up() {}
