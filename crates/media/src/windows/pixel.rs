//! Captured picture handed from capture to the encoder: a frame of `polter-win-media` (a BGRA
//! texture on the capture adapter, or BGRX rows in memory) and the size the encoder makes of it.
//! Scaling happens in the encoder's video processor, so resizing only changes that size.

use std::sync::Arc;

use polter_win_media::capture::{CpuFrame, Frame, Pixels};

/// A captured picture; cheap to clone, immutable once built.
#[derive(Clone)]
pub struct PixelBuffer {
    pixels: Pixels,
    /// Size of the pixels as shown (rotation applied).
    shown: (u32, u32),
    /// Size the encoder produces.
    width: usize,
    height: usize,
    display_id: u32,
}

impl PixelBuffer {
    /// Wraps BGRX rows of `stride` bytes, with the same rule as the Linux buffer for sizes
    /// that do not fit `bytes`.
    pub fn from_bgrx(
        width: usize,
        height: usize,
        stride: usize,
        bytes: Arc<Vec<u8>>,
    ) -> PixelBuffer {
        let (width, height, stride) = crate::bgrx::fitted(width, height, stride, bytes.len());
        let (w, h) = (
            u32::try_from(width).unwrap_or(0),
            u32::try_from(height).unwrap_or(0),
        );
        PixelBuffer {
            pixels: Pixels::Cpu(CpuFrame {
                width: w,
                height: h,
                stride,
                bytes,
            }),
            shown: (w, h),
            width,
            height,
            display_id: 0,
        }
    }

    /// Wraps a captured frame at its own size.
    pub fn from_frame(frame: &Frame) -> PixelBuffer {
        PixelBuffer {
            pixels: frame.pixels.clone(),
            shown: (frame.width, frame.height),
            width: frame.width as usize,
            height: frame.height as usize,
            display_id: frame.display_id,
        }
    }

    /// The same pixels, to be encoded at `width` x `height`.
    pub fn sized(&self, width: usize, height: usize) -> PixelBuffer {
        PixelBuffer {
            width,
            height,
            ..self.clone()
        }
    }

    /// Width the encoder produces, in pixels.
    pub fn width(&self) -> usize {
        self.width
    }

    /// Height the encoder produces, in pixels.
    pub fn height(&self) -> usize {
        self.height
    }

    /// LUID of the adapter holding the texture; 0 for pixels in memory.
    pub fn adapter_luid(&self) -> i64 {
        match &self.pixels {
            Pixels::Gpu { texture, .. } => texture.adapter_luid(),
            Pixels::Cpu(_) => 0,
        }
    }

    /// The frame for the encoder of `polter-win-media`, which scales it to the coded size.
    pub(crate) fn frame(&self, timestamp_ns: i64, key: bool) -> Frame {
        Frame {
            display_id: self.display_id,
            timestamp_ns,
            key,
            width: self.shown.0,
            height: self.shown.1,
            pixels: self.pixels.clone(),
        }
    }
}

impl std::fmt::Debug for PixelBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PixelBuffer({}x{})", self.width, self.height)
    }
}
