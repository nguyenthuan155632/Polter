//! Linux power services: screen saver and display power control. The display rows and modes
//! (through `polter-desktop`: RandR on X11, the wl_output list on Wayland), the permission
//! report and the virtual display stub are shared with Windows and live in the crate root.

pub mod power;
