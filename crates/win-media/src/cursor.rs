//! Cursor position and shape, sent apart from the video so the viewer draws the pointer.
//!
//! Shapes come from Desktop Duplication (`GetFramePointerShape`) or from GDI (`GetIconInfo`),
//! in one of three Windows forms, all turned into straight RGBA here:
//! - colour: 32-bit BGRA with alpha;
//! - monochrome: an AND mask over an XOR mask, one bit per pixel;
//! - masked colour: 32-bit BGR whose alpha byte is a mask (0: replace, 0xFF: XOR the screen).
//!
//! Pixels that invert the screen (the text I-beam, for one) cannot be shown as RGBA; they
//! become black with a white outline, readable on light and dark backgrounds.

#[cfg(target_os = "windows")]
mod system;
#[cfg(target_os = "windows")]
pub use system::{css_name, current, sample_cursor, shape_of};

/// Pointer position relative to the captured display, in its pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorPosition {
    /// Hot spot x.
    pub x: i32,
    /// Hot spot y.
    pub y: i32,
    /// Whether the pointer is shown (and on this display).
    pub visible: bool,
}

/// A pointer image in straight (not premultiplied) RGBA.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorShape {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Hot spot x.
    pub hot_x: u32,
    /// Hot spot y.
    pub hot_y: u32,
    /// `width * height * 4` bytes, rows top to bottom.
    pub rgba: Vec<u8>,
    /// Content hash, to skip resending an unchanged shape.
    pub digest: u64,
    /// CSS cursor name when the shape is a stock system cursor, else `default`.
    pub css: &'static str,
}

impl CursorShape {
    /// Builds a shape and its digest.
    pub fn new(
        width: u32,
        height: u32,
        hot_x: u32,
        hot_y: u32,
        rgba: Vec<u8>,
        css: &'static str,
    ) -> CursorShape {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for v in [width, height, hot_x, hot_y] {
            for b in v.to_le_bytes() {
                h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        for &b in &rgba {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        CursorShape {
            width,
            height,
            hot_x: hot_x.min(width.saturating_sub(1)),
            hot_y: hot_y.min(height.saturating_sub(1)),
            rgba,
            digest: h,
            css,
        }
    }
}

const INVERT: [u8; 4] = [1, 2, 3, 4]; // marker, replaced by `outline_inverted`

/// Colour cursor: BGRA rows with `pitch` bytes each.
pub fn from_color(width: u32, height: u32, pitch: usize, bgra: &[u8]) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if pitch < w * 4 || bgra.len() < pitch * h.saturating_sub(1) + w * 4 {
        return None;
    }
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for p in bgra[y * pitch..y * pitch + w * 4].as_chunks::<4>().0 {
            out.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    Some(out)
}

/// Monochrome cursor: `2 * height` rows of 1-bit pixels, the AND mask then the XOR mask.
/// `height` is the image height (half the bitmap).
pub fn from_monochrome(width: u32, height: u32, pitch: usize, bits: &[u8]) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if pitch * 8 < w || bits.len() < pitch * 2 * h {
        return None;
    }
    let bit = |row: usize, x: usize| bits[row * pitch + x / 8] & (0x80 >> (x % 8)) != 0;
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let px = match (bit(y, x), bit(y + h, x)) {
                (false, false) => [0, 0, 0, 255],
                (false, true) => [255, 255, 255, 255],
                (true, false) => [0, 0, 0, 0],
                (true, true) => INVERT,
            };
            out.extend_from_slice(&px);
        }
    }
    outline_inverted(w, h, &mut out);
    Some(out)
}

/// Masked colour cursor: BGRX rows whose fourth byte is 0 (opaque colour) or 0xFF (XOR).
pub fn from_masked_color(width: u32, height: u32, pitch: usize, bgrm: &[u8]) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if pitch < w * 4 || bgrm.len() < pitch * h.saturating_sub(1) + w * 4 {
        return None;
    }
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for p in bgrm[y * pitch..y * pitch + w * 4].as_chunks::<4>().0 {
            let px = if p[3] == 0 {
                [p[2], p[1], p[0], 255]
            } else if p[0] == 0 && p[1] == 0 && p[2] == 0 {
                [0, 0, 0, 0]
            } else if p[0] == 0xff && p[1] == 0xff && p[2] == 0xff {
                INVERT
            } else {
                // XOR with a colour: show the colour itself.
                [p[2], p[1], p[0], 255]
            };
            out.extend_from_slice(&px);
        }
    }
    outline_inverted(w, h, &mut out);
    Some(out)
}

/// Turns inverting pixels black and gives them a white outline in the transparent pixels
/// around them.
fn outline_inverted(w: usize, h: usize, rgba: &mut [u8]) {
    let inverted: Vec<bool> = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| *p == INVERT)
        .collect();
    if !inverted.iter().any(|&v| v) {
        return;
    }
    for (i, &inv) in inverted.iter().enumerate() {
        if inv {
            rgba[i * 4..i * 4 + 4].copy_from_slice(&[0, 0, 0, 255]);
        }
    }
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            if rgba[i * 4 + 3] != 0 {
                continue;
            }
            let near = (y.saturating_sub(1)..=(y + 1).min(h - 1)).any(|ny| {
                (x.saturating_sub(1)..=(x + 1).min(w - 1)).any(|nx| inverted[ny * w + nx])
            });
            if near {
                rgba[i * 4..i * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
    }
}

/// Colour bitmap with an all-zero alpha channel (old-style icons): the AND mask decides
/// transparency, as a masked colour cursor.
pub fn from_color_without_alpha(
    width: u32,
    height: u32,
    bgra: &[u8],
    and_mask: &[u8],
    mask_pitch: usize,
) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if bgra.len() < w * h * 4 || and_mask.len() < mask_pitch * h {
        return None;
    }
    let mut masked = bgra[..w * h * 4].to_vec();
    for y in 0..h {
        for x in 0..w {
            let and = and_mask[y * mask_pitch + x / 8] & (0x80 >> (x % 8)) != 0;
            masked[(y * w + x) * 4 + 3] = if and { 0xff } else { 0 };
        }
    }
    from_masked_color(width, height, w * 4, &masked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_swaps_channels() {
        let rgba = from_color(1, 1, 4, &[10, 20, 30, 40]).unwrap();
        assert_eq!(rgba, vec![30, 20, 10, 40]);
        assert!(from_color(2, 1, 4, &[0; 8]).is_none());
    }

    #[test]
    fn monochrome_has_all_four_cases() {
        // 4x1 image, pitch 1: AND = 0011, XOR = 0101.
        let bits = [0b0011_0000, 0b0101_0000];
        let rgba = from_monochrome(4, 1, 1, &bits).unwrap();
        let px: Vec<&[u8]> = rgba.chunks(4).collect();
        assert_eq!(px[0], [0, 0, 0, 255]); // black
        assert_eq!(px[1], [255, 255, 255, 255]); // white
                                                 // transparent next to an inverted pixel gets the outline
        assert_eq!(px[2], [255, 255, 255, 255]);
        assert_eq!(px[3], [0, 0, 0, 255]); // inverted -> black
    }

    #[test]
    fn masked_colour_rules() {
        let data = [
            1, 2, 3, 0, // opaque colour
            0, 0, 0, 0xff, // transparent
            0xff, 0xff, 0xff, 0xff, // invert
            9, 9, 9, 0xff, // xor colour
        ];
        let rgba = from_masked_color(4, 1, 16, &data).unwrap();
        let px: Vec<&[u8]> = rgba.chunks(4).collect();
        assert_eq!(px[0], [3, 2, 1, 255]);
        assert_eq!(px[1], [255, 255, 255, 255]); // outline beside the inverted pixel
        assert_eq!(px[2], [0, 0, 0, 255]);
        assert_eq!(px[3], [9, 9, 9, 255]);
    }

    #[test]
    fn digest_tracks_content() {
        let a = CursorShape::new(1, 1, 0, 0, vec![1, 2, 3, 4], "default");
        let b = CursorShape::new(1, 1, 0, 0, vec![1, 2, 3, 5], "default");
        assert_ne!(a.digest, b.digest);
        assert_eq!(CursorShape::new(1, 1, 5, 5, vec![0; 4], "default").hot_x, 0);
    }
}
