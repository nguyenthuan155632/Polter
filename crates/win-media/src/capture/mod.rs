//! Screen capture of one display on a dedicated thread.
//!
//! Backends: Desktop Duplication on the adapter that scans the display out (images stay on
//! the GPU), Windows.Graphics.Capture, then GDI (system memory). See `select` for how they
//! are chosen and recovered and `pacer` for frame timing. The pointer is never drawn into the
//! image: its position and shape go out as separate events.

#[cfg(target_os = "windows")]
mod dxgi;
#[cfg(target_os = "windows")]
mod gdi;
pub(crate) mod pacer;
#[cfg(target_os = "windows")]
mod screen;
pub(crate) mod select;
#[cfg(target_os = "windows")]
mod wgc;

use std::sync::Arc;

use crate::cursor::{CursorPosition, CursorShape};
#[cfg(target_os = "windows")]
pub use crate::d3d::SharedTexture;
#[cfg(target_os = "windows")]
pub(crate) use screen::Image;
#[cfg(target_os = "windows")]
pub use screen::ScreenCapture;

/// Stand-in for the GPU texture type where there is no Direct3D; it has no values, so
/// `Pixels::Gpu` cannot occur there.
#[cfg(not(target_os = "windows"))]
#[derive(Debug)]
pub enum SharedTexture {}

/// Capture backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BackendKind {
    /// DXGI Desktop Duplication.
    Dxgi = 0,
    /// Windows.Graphics.Capture.
    Wgc = 1,
    /// GDI `BitBlt`.
    Gdi = 2,
}

/// BGRX pixels in system memory.
#[derive(Clone)]
pub struct CpuFrame {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Bytes per row.
    pub stride: usize,
    /// `stride * height` bytes.
    pub bytes: Arc<Vec<u8>>,
}

impl std::fmt::Debug for CpuFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CpuFrame({}x{})", self.width, self.height)
    }
}

/// Where a frame's pixels are.
#[derive(Clone)]
pub enum Pixels {
    /// SDR BGRA texture on the capture adapter, shared with other devices on that adapter.
    /// The image is in the output's scan-out orientation: rotate by `rotation` degrees
    /// clockwise to show it (the encoder's video processor does).
    Gpu {
        /// The texture.
        texture: Arc<SharedTexture>,
        /// Clockwise rotation to apply.
        rotation: u32,
    },
    /// System memory, already as shown.
    Cpu(CpuFrame),
}

/// One captured frame.
#[derive(Clone)]
pub struct Frame {
    /// Display it shows.
    pub display_id: u32,
    /// Capture time, host nanoseconds.
    pub timestamp_ns: i64,
    /// The encoder should make this an IDR (first frame, backend change, key request).
    pub key: bool,
    /// Width as shown.
    pub width: u32,
    /// Height as shown.
    pub height: u32,
    /// Pixels.
    pub pixels: Pixels,
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let place = match &self.pixels {
            Pixels::Gpu { rotation, .. } => format!("gpu rot {rotation}"),
            Pixels::Cpu(_) => "cpu".into(),
        };
        write!(
            f,
            "Frame({}x{} {place} key={} t={})",
            self.width, self.height, self.key, self.timestamp_ns
        )
    }
}

/// Everything the capture thread reports.
#[derive(Debug, Clone)]
pub enum CaptureEvent {
    /// A new frame.
    Frame(Frame),
    /// The pointer moved, appeared or hid.
    Cursor(CursorPosition),
    /// The pointer image changed.
    CursorShape(Arc<CursorShape>),
    /// Capturing with this backend now.
    Backend(BackendKind),
    /// Capture stopped working for now; the text says why. Recovery is automatic.
    Interrupted(String),
    /// A backend could not be opened and was passed over (the text says why).
    Unavailable(BackendKind, String),
    /// The input desktop is (true) or is no longer (false) a secure desktop (UAC, lock,
    /// Ctrl+Alt+Del), which a process in the user session may not be able to capture.
    SecureDesktop(bool),
}

/// Settings of a capture.
#[derive(Debug, Clone)]
pub struct CaptureConfig {
    /// Display to capture.
    pub display_id: u32,
    /// Frame rate limit.
    pub fps: u32,
    /// Backends to try, in order (all three by default).
    pub backends: Vec<BackendKind>,
}

impl CaptureConfig {
    /// Defaults for a display: 30 fps, every backend.
    pub fn new(display_id: u32) -> CaptureConfig {
        CaptureConfig {
            display_id,
            fps: 30,
            backends: vec![BackendKind::Dxgi, BackendKind::Wgc, BackendKind::Gdi],
        }
    }
}
