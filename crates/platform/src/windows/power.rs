//! Wakes the display when a viewer connects and keeps it (and the system) awake while viewers
//! are connected, through a power request of `polter-win-media`.

pub use polter_win_media::power::{holds_awake, rouse_display};

/// Keeps the screen awake while at least one remote viewer is active.
pub fn keep_awake(active: bool) {
    if let Err(e) = polter_win_media::power::keep_awake(active) {
        eprintln!("Cannot keep the display awake: {e}");
    }
}
