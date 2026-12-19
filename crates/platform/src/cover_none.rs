//! The host does not follow the screen lock or screen saver on Linux and Windows: a shared
//! window always stays shown.

/// Whether the screen is locked or the screen saver is showing; never on this system.
pub fn screen_covered() -> bool {
    false
}
