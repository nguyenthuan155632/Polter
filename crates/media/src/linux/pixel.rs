//! Captured picture handed from capture to the encoder: 32-bit BGRX rows in shared memory, or
//! a DMA-BUF in GPU memory with the size the encoder makes of it (see `dmabuf.rs`).

use std::sync::Arc;

use super::dmabuf::DmaBufFrame;

/// A BGRX picture (bytes B, G, R, unused per pixel); cheap to clone, immutable once built.
///
/// A DMA-BUF picture has no bytes: only an encoder that imports it reads it, scaling it to
/// [`Self::width`] x [`Self::height`] on the GPU; everything else asks for [`Self::to_memory`].
#[derive(Clone)]
pub struct PixelBuffer {
    width: usize,
    height: usize,
    stride: usize,
    bytes: Arc<Vec<u8>>,
    dmabuf: Option<Arc<DmaBufFrame>>,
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
        let (width, height, stride) = crate::bgrx::fitted(width, height, stride, bytes.len());
        PixelBuffer {
            width,
            height,
            stride,
            bytes,
            dmabuf: None,
        }
    }

    /// Wraps a DMA-BUF picture at its own size.
    pub(crate) fn from_dmabuf(frame: Arc<DmaBufFrame>) -> PixelBuffer {
        PixelBuffer {
            width: frame.width as usize,
            height: frame.height as usize,
            stride: 0,
            bytes: Arc::new(Vec::new()),
            dmabuf: Some(frame),
        }
    }

    /// The same DMA-BUF picture, to be encoded at `width` x `height` (the encoder scales it).
    /// A picture in memory is returned unchanged: scale it with `convert::scale`.
    pub(crate) fn sized(&self, width: usize, height: usize) -> PixelBuffer {
        if self.dmabuf.is_none() {
            return self.clone();
        }
        PixelBuffer {
            width,
            height,
            ..self.clone()
        }
    }

    /// The DMA-BUF of a picture in GPU memory.
    pub(crate) fn dmabuf(&self) -> Option<&Arc<DmaBufFrame>> {
        self.dmabuf.as_ref()
    }

    /// The picture in memory at its size: itself, or a DMA-BUF picture read back when its
    /// layout lets the CPU read it (linear), then scaled. `None` when it cannot be read.
    pub(crate) fn to_memory(&self) -> Option<PixelBuffer> {
        let Some(frame) = &self.dmabuf else {
            return Some(self.clone());
        };
        let bytes = frame.read_linear()?;
        let (w, h) = (frame.width as usize, frame.height as usize);
        let full = PixelBuffer::from_bgrx(w, h, w * 4, Arc::new(bytes));
        Some(super::convert::scale(
            &full,
            self.width,
            self.height,
            &mut super::convert::BufferPool::default(),
        ))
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

    /// The rows; row `y` starts at `y * stride` and holds `width * 4` bytes. Empty for a
    /// DMA-BUF picture.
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
        match &self.dmabuf {
            Some(frame) => write!(
                f,
                "PixelBuffer({}x{} of {frame:?})",
                self.width, self.height
            ),
            None => write!(f, "PixelBuffer({}x{})", self.width, self.height),
        }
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
