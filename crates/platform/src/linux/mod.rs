//! Linux display services: output rows and modes through `polter-desktop` (RandR on X11, the
//! wl_output list on Wayland), screen saver and display power control, and the permission
//! report.

mod displays;
pub mod permissions;
pub mod power;
mod virtual_monitor;

pub use displays::{connected_screens, screen_display_ids, CGDirectDisplayID, ScreenSet};
pub use virtual_monitor::{VirtualMonitor, VirtualMonitorError};
