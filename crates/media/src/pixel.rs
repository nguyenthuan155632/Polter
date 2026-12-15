//! Thread-safe handle to a captured CoreVideo pixel buffer.

use objc2_core_foundation::CFRetained;
use objc2_core_video::{CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetWidth};

/// A retained `CVPixelBuffer` that can move between the capture queue and the encoder.
#[derive(Clone)]
pub struct PixelBuffer(CFRetained<CVPixelBuffer>);

// SAFETY: CoreVideo buffers are reference counted with atomic retain/release and the capture
// pipeline never writes to a buffer after it was delivered, so sharing the handle across threads
// is sound (VideoToolbox and ScreenCaptureKit hand the same buffers between their own threads).
unsafe impl Send for PixelBuffer {}
// SAFETY: See the `Send` implementation; shared access only reads immutable properties.
unsafe impl Sync for PixelBuffer {}

impl PixelBuffer {
    /// Wraps a retained pixel buffer.
    pub fn new(buffer: CFRetained<CVPixelBuffer>) -> PixelBuffer {
        PixelBuffer(buffer)
    }

    /// The underlying CoreVideo buffer.
    pub fn as_cv(&self) -> &CVPixelBuffer {
        &self.0
    }

    /// Width in pixels.
    pub fn width(&self) -> usize {
        CVPixelBufferGetWidth(&self.0)
    }

    /// Height in pixels.
    pub fn height(&self) -> usize {
        CVPixelBufferGetHeight(&self.0)
    }
}

impl std::fmt::Debug for PixelBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PixelBuffer({}x{})", self.width(), self.height())
    }
}
