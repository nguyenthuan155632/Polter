//! Linux clipboard backends (X11 selections and the Wayland data-control protocols) and the
//! drag sources (XDND on X11, the core data device on Sway). The seam and the file lists are shared with Windows.

pub(crate) mod backend;
pub(crate) mod files;
#[cfg(target_os = "linux")]
mod portal;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
pub(crate) mod wl_drag;
#[cfg(target_os = "linux")]
mod x11;
#[cfg(target_os = "linux")]
pub(crate) mod xdnd;
