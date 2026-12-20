//! Linux implementations of the OS-specific media modules, re-exported by the crate root under
//! the same paths as on macOS.
//!
//! Windows builds the system-neutral ones too: the capture feed, the encoder thread, the
//! backend interface and the source seam. Everything else here is Linux only.

pub(crate) mod backend;
pub mod capture;
#[cfg(target_os = "linux")]
pub mod clock;
#[cfg(target_os = "linux")]
mod convert;
#[cfg(target_os = "linux")]
pub mod cursor;
#[cfg(target_os = "linux")]
pub(crate) mod dmabuf;
pub mod encoder;
#[cfg(target_os = "linux")]
mod egl;
#[cfg(all(test, target_os = "linux"))]
mod egl_fake;
#[cfg(target_os = "linux")]
mod ext_capture;
#[cfg(target_os = "linux")]
mod gbm;
#[cfg(all(test, target_os = "linux"))]
mod gbm_fake;
#[cfg(target_os = "linux")]
mod gpu;
#[cfg(target_os = "linux")]
mod jpeg;
#[cfg(target_os = "linux")]
mod nvenc;
#[cfg(all(test, target_os = "linux"))]
mod nvenc_dmabuf_fake;
#[cfg(all(test, target_os = "linux"))]
mod nvenc_fake;
#[cfg(target_os = "linux")]
mod nvenc_sys;
#[cfg(target_os = "linux")]
mod openh264;
#[cfg(target_os = "linux")]
pub mod pixel;
#[cfg(target_os = "linux")]
mod portal;
pub(crate) mod source;
#[cfg(target_os = "linux")]
pub(crate) mod screen_watch;
#[cfg(target_os = "linux")]
pub mod still;
#[cfg(target_os = "linux")]
pub mod toplevel;
#[cfg(target_os = "linux")]
mod vaapi;
#[cfg(all(test, target_os = "linux"))]
mod vaapi_fake;
#[cfg(target_os = "linux")]
mod vaapi_headers;
#[cfg(target_os = "linux")]
mod vaapi_sys;
#[cfg(target_os = "linux")]
mod wl_dmabuf;
#[cfg(target_os = "linux")]
mod wlr;
#[cfg(target_os = "linux")]
mod x11;
#[cfg(all(test, target_os = "linux"))]
mod xvfb;
