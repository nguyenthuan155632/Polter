//! Captured picture handed from capture to the encoder: 32-bit BGRX rows in shared memory.

use std::sync::Arc;

/// A BGRX picture (bytes B, G, R, unused per pixel); cheap to clone, immutable once built.
#[derive(Clone)]
pub struct PixelBuffer {
    width: usize,
    height: usize,
    stride: usize,
    bytes: Arc<Vec<u8>>,
}

impl PixelBuffer {
    /// Wraps BGRX rows of `stride` bytes. Sizes that do not fit `bytes` are reduced to the
    /// part that does, so readers can index rows without further checks.
    pub fn from_bgrx(
        width: usize,
        height: usize,
        stride: usize,
        bytes: Arc<Vec<u8>>,
    ) -> PixelBuffer {
        let stride = stride.max(width.saturating_mul(4));
        let rows = if stride == 0 {
            0
        } else if bytes.len() >= stride.saturating_mul(height) {
            height
        } else {
            // The last row only needs `width * 4` bytes.
            (bytes.len().saturating_sub(width * 4) / stride + 1).min(height)
        };
        let width = if bytes.len() < width * 4 { 0 } else { width };
        PixelBuffer {
            width,
            height: if width == 0 { 0 } else { rows },
            stride,
            bytes,
        }
    }

    /// Width in pixels.
    pub fn width(&self) -> usize {
        self.width
    }

    /// Height in pixels.
    pub fn height(&self) -> usize {
        self.height
    }

    /// Bytes from the start of one row to the next.
    pub fn stride(&self) -> usize {
        self.stride
    }

    /// The rows; row `y` starts at `y * stride` and holds `width * 4` bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The shared storage.
    pub fn shared_bytes(&self) -> &Arc<Vec<u8>> {
        &self.bytes
    }
}

impl std::fmt::Debug for PixelBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PixelBuffer({}x{})", self.width, self.height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_buffers_are_cropped() {
        let p = PixelBuffer::from_bgrx(4, 4, 16, Arc::new(vec![0; 64]));
        assert_eq!((p.width(), p.height(), p.stride()), (4, 4, 16));
        let p = PixelBuffer::from_bgrx(4, 4, 20, Arc::new(vec![0; 20 * 2 + 16]));
        assert_eq!(p.height(), 3);
        let p = PixelBuffer::from_bgrx(4, 4, 8, Arc::new(vec![0; 64]));
        assert_eq!(p.stride(), 16);
        let p = PixelBuffer::from_bgrx(4, 4, 16, Arc::new(vec![0; 3]));
        assert_eq!((p.width(), p.height()), (0, 0));
    }
}
