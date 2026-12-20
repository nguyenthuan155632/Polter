//! Linux power and screen services: screen saver and display power control, the lock screen
//! and screen saver watch, and blacking out the displays. The display rows and modes (through
//! `polter-desktop`: RandR on X11, the wl_output list on Wayland), the permission report and
//! the virtual display stub are shared with Windows and live in the crate root.

pub mod blackout;
pub mod cover;
pub mod power;
mod wl_gamma;
