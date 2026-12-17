//! BGRX to NV12 (BT.709, limited range) on the CPU, with bilinear scaling, for frames that
//! are in system memory (GDI capture) going to the software encoder.

#[derive(Clone, Copy)]
struct Tap {
    i0: usize,
    i1: usize,
    w: u32,
}

fn tap(dst: usize, src_len: usize, dst_len: usize) -> Tap {
    // Sample centres: (2d + 1) * src / (2 * dst) - 0.5, in 1/256 steps.
    let num = ((2 * dst + 1) * src_len).saturating_sub(dst_len) as u64;
    let max = (2 * (src_len - 1) * dst_len) as u64;
    let pos = (num.min(max) << 8) / (2 * dst_len as u64);
    let i0 = (pos >> 8) as usize;
    Tap {
        i0,
        i1: (i0 + 1).min(src_len - 1),
        w: (pos & 0xff) as u32,
    }
}

fn luma(r: u32, g: u32, b: u32) -> u8 {
    (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16).clamp(16, 235) as u8
}

/// Converts `src` (BGRX rows of `stride` bytes, `sw` x `sh`) into NV12 of `dw` x `dh` (both
/// even) in `out`, which is resized to `dw * dh * 3 / 2`. Returns false on bad sizes.
pub fn bgrx_to_nv12(
    src: &[u8],
    stride: usize,
    sw: usize,
    sh: usize,
    dw: usize,
    dh: usize,
    out: &mut Vec<u8>,
) -> bool {
    if sw < 2
        || sh < 2
        || dw < 2
        || dh < 2
        || !dw.is_multiple_of(2)
        || !dh.is_multiple_of(2)
        || stride < sw * 4
        || src.len() < stride * (sh - 1) + sw * 4
    {
        return false;
    }
    out.resize(dw * dh * 3 / 2, 0);
    let (y_plane, uv_plane) = out.split_at_mut(dw * dh);
    let xt: Vec<Tap> = (0..dw).map(|x| tap(x, sw, dw)).collect();
    let sample = |row0: usize, row1: usize, wy: u32, t: Tap| -> (u32, u32, u32) {
        let p = |row: usize, i: usize, c: usize| u32::from(src[row * stride + i * 4 + c]);
        let mix = |c: usize| {
            let top = p(row0, t.i0, c) * (256 - t.w) + p(row0, t.i1, c) * t.w;
            let bot = p(row1, t.i0, c) * (256 - t.w) + p(row1, t.i1, c) * t.w;
            (top * (256 - wy) + bot * wy + 32768) >> 16
        };
        (mix(2), mix(1), mix(0))
    };
    for y in (0..dh).step_by(2) {
        let t0 = tap(y, sh, dh);
        let t1 = tap(y + 1, sh, dh);
        for x in (0..dw).step_by(2) {
            let px = [
                sample(t0.i0, t0.i1, t0.w, xt[x]),
                sample(t0.i0, t0.i1, t0.w, xt[x + 1]),
                sample(t1.i0, t1.i1, t1.w, xt[x]),
                sample(t1.i0, t1.i1, t1.w, xt[x + 1]),
            ];
            y_plane[y * dw + x] = luma(px[0].0, px[0].1, px[0].2);
            y_plane[y * dw + x + 1] = luma(px[1].0, px[1].1, px[1].2);
            y_plane[(y + 1) * dw + x] = luma(px[2].0, px[2].1, px[2].2);
            y_plane[(y + 1) * dw + x + 1] = luma(px[3].0, px[3].1, px[3].2);
            let r = (px.iter().map(|p| p.0).sum::<u32>() + 2) >> 2;
            let g = (px.iter().map(|p| p.1).sum::<u32>() + 2) >> 2;
            let b = (px.iter().map(|p| p.2).sum::<u32>() + 2) >> 2;
            let (r, g, b) = (r as i32, g as i32, b as i32);
            let uv = (y / 2) * dw + x;
            uv_plane[uv] = (((-26 * r - 86 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
            uv_plane[uv + 1] =
                (((112 * r - 102 * g - 10 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: usize, h: usize, bgr: [u8; 3]) -> Vec<u8> {
        (0..w * h)
            .flat_map(|_| [bgr[0], bgr[1], bgr[2], 0])
            .collect()
    }

    #[test]
    fn bt709_limited_range_values() {
        let mut out = Vec::new();
        assert!(bgrx_to_nv12(
            &solid(4, 4, [255, 255, 255]),
            16,
            4,
            4,
            4,
            4,
            &mut out
        ));
        assert_eq!(out[0], 235);
        assert_eq!(out[16], 128);
        assert!(bgrx_to_nv12(
            &solid(4, 4, [0, 0, 0]),
            16,
            4,
            4,
            4,
            4,
            &mut out
        ));
        assert_eq!(out[0], 16);
        // Pure red: BT.709 Y = 16 + 219 * 0.2126 = 62.6, Cr near 240.
        assert!(bgrx_to_nv12(
            &solid(4, 4, [0, 0, 255]),
            16,
            4,
            4,
            4,
            4,
            &mut out
        ));
        assert!((62..=64).contains(&out[0]), "{}", out[0]);
        assert!(out[17] >= 238, "{}", out[17]);
    }

    #[test]
    fn scaling_keeps_flat_colour_and_rejects_bad_sizes() {
        let mut out = Vec::new();
        assert!(bgrx_to_nv12(
            &solid(1920, 1080, [10, 200, 30]),
            1920 * 4,
            1920,
            1080,
            1280,
            720,
            &mut out
        ));
        assert_eq!(out.len(), 1280 * 720 * 3 / 2);
        assert!(out[..1280 * 720].iter().all(|&v| v == out[0]));
        assert!(!bgrx_to_nv12(&[0; 16], 8, 2, 2, 3, 2, &mut out));
        assert!(!bgrx_to_nv12(&[0; 8], 8, 2, 2, 2, 2, &mut out));
    }
}
