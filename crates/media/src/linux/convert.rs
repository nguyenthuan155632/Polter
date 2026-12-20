//! Picture copies shared by the capture backends: byte order, output transforms, the vertical
//! flip of screencopy, down-scaling to the negotiated size and drawing the cursor in.

use std::sync::Arc;

use crate::pixel::PixelBuffer;

/// Byte order of a 32-bit pixel in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ByteOrder {
    /// B, G, R, X (`XRGB8888` / `ARGB8888` little-endian): the encoder's order.
    Bgrx,
    /// R, G, B, X (`XBGR8888` / `ABGR8888` little-endian).
    Rgbx,
}

/// Output transform with the values of `wl_output.transform`: rotations counter-clockwise,
/// the flipped ones mirrored around the vertical axis first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Transform {
    #[default]
    Normal,
    R90,
    R180,
    R270,
    Flipped,
    Flipped90,
    Flipped180,
    Flipped270,
}

impl Transform {
    pub(crate) fn from_wayland(value: u32) -> Transform {
        match value {
            1 => Transform::R90,
            2 => Transform::R180,
            3 => Transform::R270,
            4 => Transform::Flipped,
            5 => Transform::Flipped90,
            6 => Transform::Flipped180,
            7 => Transform::Flipped270,
            _ => Transform::Normal,
        }
    }

    /// Whether width and height swap between the buffer and the picture.
    pub(crate) fn swaps(self) -> bool {
        matches!(
            self,
            Transform::R90 | Transform::R270 | Transform::Flipped90 | Transform::Flipped270
        )
    }

    /// Buffer position of picture pixel (x, y) of a `w` x `h` picture.
    pub(super) fn source(self, x: usize, y: usize, w: usize, h: usize) -> (usize, usize) {
        match self {
            Transform::Normal => (x, y),
            Transform::R90 => (y, w - 1 - x),
            Transform::R180 => (w - 1 - x, h - 1 - y),
            Transform::R270 => (h - 1 - y, x),
            Transform::Flipped => (w - 1 - x, y),
            Transform::Flipped90 => (y, x),
            Transform::Flipped180 => (x, h - 1 - y),
            Transform::Flipped270 => (h - 1 - y, w - 1 - x),
        }
    }
}

/// Reuses picture storage once the encoder has let go of it.
#[derive(Default)]
pub(crate) struct BufferPool {
    slots: Vec<Arc<Vec<u8>>>,
}

impl BufferPool {
    /// Storage of exactly `len` bytes (contents unspecified), owned by nobody else.
    pub(crate) fn take(&mut self, len: usize) -> Arc<Vec<u8>> {
        self.slots.retain(|s| s.len() == len);
        match self.slots.iter().position(|s| Arc::strong_count(s) == 1) {
            Some(pos) => self.slots.swap_remove(pos),
            None => Arc::new(vec![0u8; len]),
        }
    }

    /// Keeps a reference to `storage` so it can be reused once every other user dropped it.
    pub(crate) fn keep(&mut self, storage: &Arc<Vec<u8>>) {
        if self.slots.len() < 4 {
            self.slots.push(Arc::clone(storage));
        }
    }
}

/// Copies a captured buffer into a tightly packed BGRX picture of the size the user sees.
/// `src` holds `bh` rows of `stride` bytes for a `bw` x `bh` buffer.
#[allow(clippy::too_many_arguments)]
pub(crate) fn picture_from_buffer(
    src: &[u8],
    bw: usize,
    bh: usize,
    stride: usize,
    order: ByteOrder,
    transform: Transform,
    y_invert: bool,
    pool: &mut BufferPool,
) -> Option<PixelBuffer> {
    if bw == 0 || bh == 0 || stride < bw * 4 || src.len() < stride * (bh - 1) + bw * 4 {
        return None;
    }
    let (w, h) = if transform.swaps() {
        (bh, bw)
    } else {
        (bw, bh)
    };
    let mut storage = pool.take(w * h * 4);
    let dst = Arc::get_mut(&mut storage)?;
    let row = |y: usize| if y_invert { bh - 1 - y } else { y };
    if transform == Transform::Normal {
        for y in 0..h {
            let s = &src[row(y) * stride..row(y) * stride + w * 4];
            let d = &mut dst[y * w * 4..(y + 1) * w * 4];
            match order {
                ByteOrder::Bgrx => d.copy_from_slice(s),
                ByteOrder::Rgbx => {
                    for (dp, sp) in d
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .zip(s.as_chunks::<4>().0)
                    {
                        dp[0] = sp[2];
                        dp[1] = sp[1];
                        dp[2] = sp[0];
                        dp[3] = 0xff;
                    }
                }
            }
        }
    } else {
        for y in 0..h {
            for x in 0..w {
                let (sx, sy) = transform.source(x, y, w, h);
                let o = row(sy) * stride + sx * 4;
                let d = (y * w + x) * 4;
                let p = &src[o..o + 4];
                match order {
                    ByteOrder::Bgrx => dst[d..d + 4].copy_from_slice(p),
                    ByteOrder::Rgbx => {
                        dst[d] = p[2];
                        dst[d + 1] = p[1];
                        dst[d + 2] = p[0];
                        dst[d + 3] = 0xff;
                    }
                }
            }
        }
    }
    pool.keep(&storage);
    Some(PixelBuffer::from_bgrx(w, h, w * 4, storage))
}

/// Scales a picture to `dw` x `dh` (area average when shrinking, bilinear-free and exact for
/// integer factors). Returns the input when the size already matches.
pub(crate) fn scale(
    image: &PixelBuffer,
    dw: usize,
    dh: usize,
    pool: &mut BufferPool,
) -> PixelBuffer {
    let (sw, sh) = (image.width(), image.height());
    if (sw, sh) == (dw, dh) || dw == 0 || dh == 0 || sw == 0 || sh == 0 {
        return image.clone();
    }
    let mut storage = pool.take(dw * dh * 4);
    let Some(dst) = Arc::get_mut(&mut storage) else {
        return image.clone();
    };
    let src = image.bytes();
    let stride = image.stride();
    if sw == dw * 2 && sh == dh * 2 {
        // Exact halving (4K to 1080p): average 2x2 blocks.
        for dy in 0..dh {
            let r0 = &src[2 * dy * stride..2 * dy * stride + sw * 4];
            let r1 = &src[(2 * dy + 1) * stride..(2 * dy + 1) * stride + sw * 4];
            let out = &mut dst[dy * dw * 4..(dy + 1) * dw * 4];
            for ((o, a), b) in out
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(r0.as_chunks::<8>().0)
                .zip(r1.as_chunks::<8>().0)
            {
                for c in 0..3 {
                    let sum = u16::from(a[c])
                        + u16::from(a[c + 4])
                        + u16::from(b[c])
                        + u16::from(b[c + 4]);
                    o[c] = ((sum + 2) / 4) as u8;
                }
                o[3] = 0xff;
            }
        }
        pool.keep(&storage);
        return PixelBuffer::from_bgrx(dw, dh, dw * 4, storage);
    }
    // Source span of each destination column, in source pixels.
    let spans = |d: usize, s: usize| -> Vec<(usize, usize)> {
        (0..d)
            .map(|i| {
                let a = i * s / d;
                let b = ((i + 1) * s / d).max(a + 1).min(s);
                (a, b)
            })
            .collect()
    };
    let xs = spans(dw, sw);
    let ys = spans(dh, sh);
    // Sums each destination row's source rows column-span by column-span.
    let mut acc = vec![0u32; dw * 3];
    for (dy, &(y0, y1)) in ys.iter().enumerate() {
        acc.iter_mut().for_each(|a| *a = 0);
        for y in y0..y1 {
            let row = &src[y * stride..y * stride + sw * 4];
            for (a, &(x0, x1)) in acc.as_chunks_mut::<3>().0.iter_mut().zip(&xs) {
                for p in row[x0 * 4..x1 * 4].as_chunks::<4>().0 {
                    a[0] += u32::from(p[0]);
                    a[1] += u32::from(p[1]);
                    a[2] += u32::from(p[2]);
                }
            }
        }
        let rows = (y1 - y0) as u32;
        let out = &mut dst[dy * dw * 4..(dy + 1) * dw * 4];
        for ((o, a), &(x0, x1)) in out
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(acc.as_chunks::<3>().0)
            .zip(&xs)
        {
            let n = rows * (x1 - x0) as u32;
            o[0] = ((a[0] + n / 2) / n) as u8;
            o[1] = ((a[1] + n / 2) / n) as u8;
            o[2] = ((a[2] + n / 2) / n) as u8;
            o[3] = 0xff;
        }
    }
    pool.keep(&storage);
    PixelBuffer::from_bgrx(dw, dh, dw * 4, storage)
}

/// A premultiplied ARGB cursor image (one `u32` per pixel, as XFixes sends it) placed with its
/// top-left corner at (`left`, `top`) of the picture.
pub(crate) struct CursorSprite<'a> {
    pub pixels: &'a [u32],
    pub width: usize,
    pub height: usize,
    pub left: i64,
    pub top: i64,
}

/// Draws `sprite` over a BGRX picture of `width` x `height` with `stride` bytes per row.
pub(crate) fn blend_cursor(
    dst: &mut [u8],
    width: usize,
    height: usize,
    stride: usize,
    sprite: &CursorSprite<'_>,
) {
    let CursorSprite {
        pixels: cursor,
        width: cw,
        height: ch,
        left,
        top,
    } = *sprite;
    if cursor.len() < cw * ch {
        return;
    }
    for cy in 0..ch {
        let y = top + cy as i64;
        if y < 0 || y >= height as i64 {
            continue;
        }
        for cx in 0..cw {
            let x = left + cx as i64;
            if x < 0 || x >= width as i64 {
                continue;
            }
            let argb = cursor[cy * cw + cx];
            let a = argb >> 24;
            if a == 0 {
                continue;
            }
            let o = y as usize * stride + x as usize * 4;
            let Some(px) = dst.get_mut(o..o + 3) else {
                continue;
            };
            let inv = 255 - a;
            let channels = [argb & 0xff, (argb >> 8) & 0xff, (argb >> 16) & 0xff];
            for (d, c) in px.iter_mut().zip(channels) {
                *d = (c + (u32::from(*d) * inv + 127) / 255).min(255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 3x2 buffer whose pixel (x, y) has blue = 10*y + x.
    fn buffer() -> Vec<u8> {
        let mut v = Vec::new();
        for y in 0..2u8 {
            for x in 0..3u8 {
                v.extend_from_slice(&[10 * y + x, 0, 0, 0]);
            }
            v.extend_from_slice(&[0xee; 4]); // padding: stride 16
        }
        v
    }

    fn sprite(pixels: &[u32], left: i64, top: i64) -> CursorSprite<'_> {
        CursorSprite {
            pixels,
            width: 2,
            height: 2,
            left,
            top,
        }
    }

    fn blues(p: &PixelBuffer) -> Vec<u8> {
        p.bytes().as_chunks::<4>().0.iter().map(|c| c[0]).collect()
    }

    #[test]
    fn transforms_and_flip() {
        let mut pool = BufferPool::default();
        let src = buffer();
        let normal = picture_from_buffer(
            &src,
            3,
            2,
            16,
            ByteOrder::Bgrx,
            Transform::Normal,
            false,
            &mut pool,
        )
        .unwrap();
        assert_eq!(blues(&normal), vec![0, 1, 2, 10, 11, 12]);
        let flipped = picture_from_buffer(
            &src,
            3,
            2,
            16,
            ByteOrder::Bgrx,
            Transform::Normal,
            true,
            &mut pool,
        )
        .unwrap();
        assert_eq!(blues(&flipped), vec![10, 11, 12, 0, 1, 2]);
        let r180 = picture_from_buffer(
            &src,
            3,
            2,
            16,
            ByteOrder::Bgrx,
            Transform::R180,
            false,
            &mut pool,
        )
        .unwrap();
        assert_eq!(blues(&r180), vec![12, 11, 10, 2, 1, 0]);
        let r90 = picture_from_buffer(
            &src,
            3,
            2,
            16,
            ByteOrder::Bgrx,
            Transform::R90,
            false,
            &mut pool,
        )
        .unwrap();
        assert_eq!((r90.width(), r90.height()), (2, 3));
        // Every buffer pixel appears exactly once.
        let mut all = blues(&r90);
        all.sort();
        assert_eq!(all, vec![0, 1, 2, 10, 11, 12]);
    }

    #[test]
    fn rgbx_is_swapped() {
        let mut pool = BufferPool::default();
        let src = [1u8, 2, 3, 0];
        let p = picture_from_buffer(
            &src,
            1,
            1,
            4,
            ByteOrder::Rgbx,
            Transform::Normal,
            false,
            &mut pool,
        )
        .unwrap();
        assert_eq!(p.bytes(), &[3, 2, 1, 0xff]);
    }

    #[test]
    fn scale_averages() {
        let mut pool = BufferPool::default();
        let src = PixelBuffer::from_bgrx(
            2,
            2,
            8,
            Arc::new(vec![
                0, 0, 0, 0, 100, 100, 100, 0, 200, 200, 200, 0, 100, 100, 100, 0,
            ]),
        );
        let s = scale(&src, 1, 1, &mut pool);
        assert_eq!(&s.bytes()[..3], &[100, 100, 100]);
    }

    #[test]
    fn cursor_blends_and_clips() {
        let mut dst = vec![0u8; 2 * 2 * 4];
        let cursor = [0xff00_00ffu32, 0x8000_0080, 0, 0];
        blend_cursor(&mut dst, 2, 2, 8, &sprite(&cursor, 1, 1));
        assert_eq!(&dst[12..15], &[0xff, 0, 0]);
        blend_cursor(&mut dst, 2, 2, 8, &sprite(&cursor, -1, 0));
        assert_eq!(&dst[0..3], &[0x80, 0, 0]);
    }

    #[test]
    fn pool_reuses_released_storage() {
        let mut pool = BufferPool::default();
        let a = pool.take(16);
        let ptr = Arc::as_ptr(&a);
        pool.keep(&a);
        assert_ne!(Arc::as_ptr(&pool.take(16)), ptr);
        drop(a);
        assert_eq!(Arc::as_ptr(&pool.take(16)), ptr);
    }

    /// Times the copies at 1920x1080; run with `--release --ignored --nocapture`.
    #[test]
    #[ignore = "timing"]
    fn copy_timing() {
        let (w, h) = (1920, 1080);
        let src = vec![0x5au8; w * h * 4];
        let mut pool = BufferPool::default();
        let cases = [
            ("BGRX", ByteOrder::Bgrx, Transform::Normal, false),
            ("BGRX y-invert", ByteOrder::Bgrx, Transform::Normal, true),
            ("RGBX", ByteOrder::Rgbx, Transform::Normal, false),
            ("BGRX rotated 90", ByteOrder::Bgrx, Transform::R90, false),
        ];
        for (name, order, transform, flip) in cases {
            let start = std::time::Instant::now();
            for _ in 0..30 {
                let p = picture_from_buffer(&src, w, h, w * 4, order, transform, flip, &mut pool);
                assert!(p.is_some());
            }
            println!(
                "{name}: {:.2} ms",
                start.elapsed().as_secs_f64() * 1000.0 / 30.0
            );
        }
        let big =
            PixelBuffer::from_bgrx(3840, 2160, 3840 * 4, Arc::new(vec![0x5a; 3840 * 2160 * 4]));
        let start = std::time::Instant::now();
        for _ in 0..10 {
            let _ = scale(&big, w, h, &mut pool);
        }
        println!(
            "scale 3840x2160 to 1920x1080: {:.2} ms",
            start.elapsed().as_secs_f64() * 100.0
        );
        let start = std::time::Instant::now();
        for _ in 0..10 {
            let _ = scale(&big, 2560, 1440, &mut pool);
        }
        println!(
            "scale 3840x2160 to 2560x1440: {:.2} ms",
            start.elapsed().as_secs_f64() * 100.0
        );
    }
}
