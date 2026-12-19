//! Pixel formats of the colour comparisons: RGB content converted to what ScreenCaptureKit or
//! VideoToolbox would hold, and copied into IOSurface-backed CoreVideo buffers.

use std::ptr::NonNull;

use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_video::{
    kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2,
    kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_sRGB,
    kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey, kCVPixelFormatType_32BGRA,
    kCVPixelFormatType_420YpCbCr10BiPlanarFullRange,
    kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
    kCVPixelFormatType_444YpCbCr10BiPlanarFullRange,
    kCVPixelFormatType_444YpCbCr10BiPlanarVideoRange,
    kCVPixelFormatType_444YpCbCr8BiPlanarFullRange,
    kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange, CVAttachmentMode, CVPixelBuffer,
    CVPixelBufferGetBaseAddress, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferPool, CVPixelBufferUnlockBaseAddress,
};
use polter_media::PixelBuffer;

/// A pixel layout a picture can be held in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Bi-planar Y'CbCr: `bits` 8 or 10, `444` or 4:2:0 chroma, full or video range.
    Ycc {
        bits: u8,
        full444: bool,
        full_range: bool,
    },
    /// 8-bit BGRA, as ScreenCaptureKit delivers by default.
    Bgra,
    /// Planar 4:4:4 10-bit full-range Y'CbCr, little endian: the scoring reference.
    Reference,
}

impl Format {
    pub const NV12_VIDEO: Format = Format::Ycc {
        bits: 8,
        full444: false,
        full_range: false,
    };

    /// CoreVideo four-character code (none for the reference).
    pub fn fourcc(self) -> u32 {
        match self {
            Format::Bgra => kCVPixelFormatType_32BGRA,
            Format::Reference => 0,
            Format::Ycc {
                bits,
                full444,
                full_range,
            } => match (bits, full444, full_range) {
                (8, false, false) => kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                (8, false, true) => kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                (8, true, false) => kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange,
                (8, true, true) => kCVPixelFormatType_444YpCbCr8BiPlanarFullRange,
                (_, false, false) => kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
                (_, false, true) => kCVPixelFormatType_420YpCbCr10BiPlanarFullRange,
                (_, true, false) => kCVPixelFormatType_444YpCbCr10BiPlanarVideoRange,
                (_, true, true) => kCVPixelFormatType_444YpCbCr10BiPlanarFullRange,
            },
        }
    }

    /// The four characters of the CoreVideo code, e.g. `420v`.
    pub fn name(self) -> String {
        if self == Format::Reference {
            return "ref".into();
        }
        fourcc_text(self.fourcc())
    }

    /// Planes as (bytes per pixel per row, rows per picture row numerator / denominator).
    fn planes(self) -> Vec<(usize, usize, usize)> {
        match self {
            Format::Bgra => vec![(4, 1, 1)],
            Format::Reference => vec![(2, 1, 1), (2, 1, 1), (2, 1, 1)],
            Format::Ycc { bits, full444, .. } => {
                let bytes = if bits == 8 { 1 } else { 2 };
                if full444 {
                    vec![(bytes, 1, 1), (bytes * 2, 1, 1)]
                } else {
                    // Interleaved CbCr at half width: one pair of samples per two pixels.
                    vec![(bytes, 1, 1), (bytes, 1, 2)]
                }
            }
        }
    }
}

/// The text of a four-character code.
pub fn fourcc_text(code: u32) -> String {
    code.to_be_bytes()
        .iter()
        .map(|&b| if b.is_ascii_graphic() { b as char } else { '?' })
        .collect()
}

/// BT.709 Y'CbCr of an sRGB-coded colour, as unit luma and chroma in -0.5..0.5.
pub fn ycc_709(rgb: [f32; 3]) -> (f32, f32, f32) {
    let [r, g, b] = rgb;
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    (y, (b - y) / 1.8556, (r - y) / 1.5748)
}

/// Code values of unit luma and chroma at a bit depth and range.
fn quantize(bits: u8, full_range: bool, y: f32, cb: f32, cr: f32) -> (u16, u16, u16) {
    let max = f32::from((1u16 << bits) - 1);
    let mid = f32::from(1u16 << (bits - 1));
    let scale = f32::from(1u16 << (bits - 8));
    let (y_lo, y_span, c_span) = if full_range {
        (0.0, max, max)
    } else {
        (16.0 * scale, 219.0 * scale, 224.0 * scale)
    };
    let q = |v: f32| v.round().clamp(0.0, max) as u16;
    (
        q(y_lo + y_span * y),
        q(mid + c_span * cb),
        q(mid + c_span * cr),
    )
}

/// A picture held in one format: its planes, each `rows` rows of `row_bytes` bytes.
#[derive(Clone)]
pub struct Planes {
    pub format: Format,
    pub width: usize,
    pub data: Vec<Vec<u8>>,
}

fn put_sample(row: &mut [u8], at: usize, bytes: usize, value: u16, bits: u8) {
    if bytes == 1 {
        row[at] = value as u8;
    } else {
        // 10-bit samples sit in the high bits of little-endian 16-bit words (except in the
        // planar reference, which keeps them low like ffmpeg's yuv444p10le).
        let word = if bits == 16 { value } else { value << 6 };
        row[at..at + 2].copy_from_slice(&word.to_le_bytes());
    }
}

impl Planes {
    /// Converts an sRGB picture (`rgb` row-major, `width` x `height`, height even).
    pub fn from_rgb(format: Format, width: usize, height: usize, rgb: &[[u8; 3]]) -> Planes {
        let layout = format.planes();
        let mut data: Vec<Vec<u8>> = layout
            .iter()
            .map(|&(bpp, num, den)| vec![0u8; width * bpp * height * num / den])
            .collect();
        let unit = |px: [u8; 3]| {
            [
                f32::from(px[0]) / 255.0,
                f32::from(px[1]) / 255.0,
                f32::from(px[2]) / 255.0,
            ]
        };
        match format {
            Format::Bgra => {
                for (i, px) in rgb.iter().enumerate() {
                    data[0][i * 4..i * 4 + 4].copy_from_slice(&[px[2], px[1], px[0], 255]);
                }
            }
            Format::Reference => {
                for (i, px) in rgb.iter().enumerate() {
                    let (y, cb, cr) = ycc_709(unit(*px));
                    let (y, cb, cr) = quantize(10, true, y, cb, cr);
                    for (plane, value) in [y, cb, cr].into_iter().enumerate() {
                        put_sample(&mut data[plane], i * 2, 2, value, 16);
                    }
                }
            }
            Format::Ycc {
                bits,
                full444,
                full_range,
            } => {
                let bytes = if bits == 8 { 1 } else { 2 };
                for (i, px) in rgb.iter().enumerate() {
                    let (y, cb, cr) = ycc_709(unit(*px));
                    let (y, cb, cr) = quantize(bits, full_range, y, cb, cr);
                    put_sample(&mut data[0], i * bytes, bytes, y, bits);
                    if full444 {
                        put_sample(&mut data[1], i * 2 * bytes, bytes, cb, bits);
                        put_sample(&mut data[1], (i * 2 + 1) * bytes, bytes, cr, bits);
                    }
                }
                if !full444 {
                    for cy in 0..height / 2 {
                        for cx in 0..width / 2 {
                            let mut sum = [0f32; 3];
                            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                                let px = unit(rgb[(cy * 2 + dy) * width + cx * 2 + dx]);
                                for c in 0..3 {
                                    sum[c] += px[c] / 4.0;
                                }
                            }
                            let (y, cb, cr) = ycc_709(sum);
                            let (_, cb, cr) = quantize(bits, full_range, y, cb, cr);
                            let at = (cy * width + cx * 2) * bytes;
                            put_sample(&mut data[1], at, bytes, cb, bits);
                            put_sample(&mut data[1], at + bytes, bytes, cr, bits);
                        }
                    }
                }
            }
        }
        Planes {
            format,
            width,
            data,
        }
    }

    /// Bytes of one row of plane `plane`.
    pub fn row_bytes(&self, plane: usize) -> usize {
        self.width * self.format.planes()[plane].0
    }

    /// Picture rows per row of plane `plane` (2 for 4:2:0 chroma).
    pub fn row_step(&self, plane: usize) -> usize {
        let (_, num, den) = self.format.planes()[plane];
        den / num
    }

    /// Row `row` of plane `plane`, wrapping around the plane's height.
    pub fn row(&self, plane: usize, row: usize) -> &[u8] {
        let bytes = self.row_bytes(plane);
        let rows = self.data[plane].len() / bytes;
        let row = row % rows;
        &self.data[plane][row * bytes..(row + 1) * bytes]
    }
}

/// Writes rows of `picture` built by `fill(plane, row, out_row)`.
pub fn fill_rows(
    planes: usize,
    rows: &dyn Fn(usize) -> usize,
    fill: &mut dyn FnMut(usize, usize, &mut [u8]),
    buffer: &CVPixelBuffer,
) {
    // SAFETY: Locking a live buffer for writing.
    unsafe { CVPixelBufferLockBaseAddress(buffer, CVPixelBufferLockFlags(0)) };
    for plane in 0..planes {
        let (base, stride) =
            if planes == 1 && objc2_core_video::CVPixelBufferGetPlaneCount(buffer) == 0 {
                (
                    CVPixelBufferGetBaseAddress(buffer).cast::<u8>(),
                    CVPixelBufferGetBytesPerRow(buffer),
                )
            } else {
                (
                    CVPixelBufferGetBaseAddressOfPlane(buffer, plane).cast::<u8>(),
                    CVPixelBufferGetBytesPerRowOfPlane(buffer, plane),
                )
            };
        for row in 0..rows(plane) {
            // SAFETY: The plane holds `rows(plane)` rows of `stride` bytes while locked.
            let out = unsafe { std::slice::from_raw_parts_mut(base.add(row * stride), stride) };
            fill(plane, row, out);
        }
    }
    // SAFETY: Balances the lock above.
    unsafe { CVPixelBufferUnlockBaseAddress(buffer, CVPixelBufferLockFlags(0)) };
}

/// IOSurface-backed pictures of one format, like the ones ScreenCaptureKit delivers.
pub struct FormatPool {
    pub format: Format,
    /// Tag pictures as sRGB (BT.709 primaries, sRGB transfer), as ScreenCaptureKit tags BGRA
    /// pictures of an sRGB capture.
    pub srgb_tags: bool,
    pub height: usize,
    pool: CFRetained<CVPixelBufferPool>,
}

impl FormatPool {
    pub fn new(format: Format, width: usize, height: usize) -> FormatPool {
        // SAFETY: Reading immutable CoreVideo key constants.
        let (format_key, width_key, height_key, iosurface_key) = unsafe {
            (
                kCVPixelBufferPixelFormatTypeKey,
                kCVPixelBufferWidthKey,
                kCVPixelBufferHeightKey,
                kCVPixelBufferIOSurfacePropertiesKey,
            )
        };
        let fourcc = CFNumber::new_i64(i64::from(format.fourcc()));
        let w = CFNumber::new_i64(width as i64);
        let h = CFNumber::new_i64(height as i64);
        let iosurface = CFDictionary::<CFString, CFType>::empty();
        let attrs = CFDictionary::<CFString, CFType>::from_slices(
            &[format_key, width_key, height_key, iosurface_key],
            &[&fourcc, &w, &h, &iosurface],
        );
        let mut out: *mut CVPixelBufferPool = std::ptr::null_mut();
        // SAFETY: Valid attributes and out-pointer.
        let status = unsafe {
            CVPixelBufferPool::create(None, None, Some(attrs.as_opaque()), NonNull::from(&mut out))
        };
        assert_eq!(status, 0, "pixel buffer pool for {}", format.name());
        FormatPool {
            format,
            srgb_tags: false,
            height,
            // SAFETY: A created pool is returned +1.
            pool: unsafe { CFRetained::from_raw(NonNull::new(out).expect("pool")) },
        }
    }

    /// A new picture whose plane rows come from `fill(plane, row, out_row)`.
    pub fn picture(&self, fill: &mut dyn FnMut(usize, usize, &mut [u8])) -> PixelBuffer {
        let mut out: *mut CVPixelBuffer = std::ptr::null_mut();
        // SAFETY: Valid pool and out-pointer.
        let status = unsafe {
            CVPixelBufferPool::create_pixel_buffer(None, &self.pool, NonNull::from(&mut out))
        };
        assert_eq!(status, 0, "pixel buffer");
        // SAFETY: A created buffer is returned +1.
        let buffer = unsafe { CFRetained::from_raw(NonNull::new(out).expect("buffer")) };
        let layout = self.format.planes();
        let height = self.height;
        let rows = move |plane: usize| height * layout[plane].1 / layout[plane].2;
        fill_rows(self.format.planes().len(), &rows, fill, &buffer);
        if self.srgb_tags {
            // SAFETY: Attaching immutable CoreVideo constants to a buffer we own.
            unsafe {
                buffer.set_attachment(
                    kCVImageBufferColorPrimariesKey,
                    kCVImageBufferColorPrimaries_ITU_R_709_2,
                    CVAttachmentMode::ShouldPropagate,
                );
                buffer.set_attachment(
                    kCVImageBufferTransferFunctionKey,
                    kCVImageBufferTransferFunction_sRGB,
                    CVAttachmentMode::ShouldPropagate,
                );
            }
        }
        PixelBuffer::new(buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_values_per_range() {
        assert_eq!(quantize(8, false, 0.0, 0.0, 0.0), (16, 128, 128));
        assert_eq!(quantize(8, false, 1.0, 0.5, -0.5), (235, 240, 16));
        assert_eq!(quantize(8, true, 1.0, 0.0, 0.0), (255, 128, 128));
        assert_eq!(quantize(10, false, 1.0, 0.0, 0.0), (940, 512, 512));
        assert_eq!(quantize(10, true, 0.0, 0.0, 0.0), (0, 512, 512));
    }

    #[test]
    fn fourcc_names() {
        assert_eq!(Format::NV12_VIDEO.name(), "420v");
        assert_eq!(Format::Bgra.name(), "BGRA");
    }
}
