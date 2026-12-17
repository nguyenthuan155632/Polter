//! Linux implementations of the OS-specific media modules, re-exported by the crate root under
//! the same paths as on macOS.

pub(crate) mod backend;
pub mod capture;
pub mod clock;
mod convert;
pub mod cursor;
pub mod encoder;
mod gpu;
mod nvenc;
#[cfg(test)]
mod nvenc_fake;
mod nvenc_sys;
mod openh264;
pub mod pixel;
mod portal;
mod source;
mod vaapi;
#[cfg(test)]
mod vaapi_fake;
mod vaapi_headers;
mod vaapi_sys;
mod wlr;
mod x11;
