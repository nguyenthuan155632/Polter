//! Linux clipboard backends: X11 selections and the Wayland data-control protocols.

pub(crate) mod backend;
pub(crate) mod files;
mod portal;
mod wayland;
mod x11;
