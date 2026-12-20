//! Cursor shapes on Linux. X11 names its cursors after the cursor theme (`left_ptr`, `xterm`,
//! `hand2`, or CSS names in newer themes); those names map to the CSS cursor names the viewer
//! knows. Wayland compositors hand out the cursor picture instead (the portal's cursor
//! metadata, ext-image-copy-capture cursor sessions): it goes to the viewer as a small PNG.
//! Where neither is available the cursor is drawn into the video.

use std::sync::{Arc, Mutex};

use super::convert::{ByteOrder, Transform};
use crate::policy::{CursorImage, CURSOR_SCALE_ONE};

/// Largest cursor picture sent to the viewer; browsers ignore larger cursor images.
pub(crate) const CURSOR_IMAGE_LIMIT: u32 = 128;

static LAST_SHAPE: Mutex<&'static str> = Mutex::new("default");

/// Records the shape the newest capture reported.
pub(crate) fn note_shape(shape: &'static str) {
    *LAST_SHAPE.lock().unwrap_or_else(|p| p.into_inner()) = shape;
}

/// CSS cursor name of the cursor last reported by a capture (`default` when none runs).
pub fn sample_cursor() -> &'static str {
    *LAST_SHAPE.lock().unwrap_or_else(|p| p.into_inner())
}

/// FNV-1a fingerprint of a cursor image with its size and hot spot.
pub(crate) fn image_fingerprint(
    width: u16,
    height: u16,
    xhot: u16,
    yhot: u16,
    argb: &[u32],
) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut fold = |bytes: &[u8]| {
        for b in bytes {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for v in [width, height, xhot, yhot] {
        fold(&v.to_le_bytes());
    }
    for px in argb {
        fold(&px.to_le_bytes());
    }
    hash
}

/// CSS cursor name of an unnamed X cursor: the core cursor font glyphs in their default
/// black and white, which X servers without a cursor theme show.
pub(crate) fn css_from_core_cursor(fingerprint: u64) -> &'static str {
    match fingerprint {
        0xd28b_84d2_9fa8_f208 => "text",
        0x25a3_1807_98f1_17d8 | 0x2241_6568_0093_97b5 => "pointer",
        0xdd85_6cd8_9b33_0e7c | 0x9361_08ce_b0a0_b07e | 0x3d8c_decc_2248_5b0d => "ew-resize",
        0x3ace_4c8d_a215_a654 | 0x9d65_44b6_9e6f_3835 | 0x8542_09d0_6860_a9ee => "ns-resize",
        0x1ede_f418_09f6_84c8 | 0x2cf8_f4e6_774f_06e0 => "nwse-resize",
        0x89a1_df84_29ce_87a3 | 0x1467_764e_e302_25fb => "nesw-resize",
        0x1c42_9e71_f318_49c1 => "move",
        0x8a9b_e0da_9dad_4156 => "wait",
        0xb2e3_9590_7c75_d530 | 0x62f7_6f1c_d10a_4fd1 | 0xdc1d_ec14_3e31_6168 => "crosshair",
        0x9b68_d009_9cb5_d275 | 0x95ea_607c_722f_6a9d => "not-allowed",
        _ => "default",
    }
}

/// CSS cursor name of an X cursor theme name (`default` when unknown).
pub fn css_from_xcursor_name(name: &str) -> &'static str {
    match name {
        "text" | "xterm" | "ibeam" | "vertical-text" => "text",
        "pointer"
        | "hand1"
        | "hand2"
        | "pointing_hand"
        | "e29285e634086352946a0e7090d73106"
        | "9d800788f1b08800ae810202380a0822" => "pointer",
        "ew-resize"
        | "col-resize"
        | "sb_h_double_arrow"
        | "h_double_arrow"
        | "size_hor"
        | "split_h"
        | "left_side"
        | "right_side"
        | "e-resize"
        | "w-resize"
        | "028006030e0e7ebffc7f7070c0600140"
        | "14fef782d02440884392942c11205230" => "ew-resize",
        "ns-resize"
        | "row-resize"
        | "sb_v_double_arrow"
        | "v_double_arrow"
        | "size_ver"
        | "split_v"
        | "top_side"
        | "bottom_side"
        | "n-resize"
        | "s-resize"
        | "00008160000006810000408080010102"
        | "2870a09082c103050810ffdffffe0204" => "ns-resize",
        "nwse-resize"
        | "size_fdiag"
        | "fd_double_arrow"
        | "top_left_corner"
        | "bottom_right_corner"
        | "nw-resize"
        | "se-resize"
        | "c7088f0f3e6c8088236ef8e1e3e70000" => "nwse-resize",
        "nesw-resize"
        | "size_bdiag"
        | "bd_double_arrow"
        | "top_right_corner"
        | "bottom_left_corner"
        | "ne-resize"
        | "sw-resize"
        | "fcf1c3c7cd4491d801f1e1c78f100000" => "nesw-resize",
        "move"
        | "fleur"
        | "all-scroll"
        | "size_all"
        | "4498f0e0c1937ffe01fd06f973665830"
        | "9081237383d90e509aa00f00170e968f" => "move",
        "wait" | "watch" | "clock" => "wait",
        "progress"
        | "left_ptr_watch"
        | "half-busy"
        | "08e8e1c95fe2fc01f976f1e063a24ccd"
        | "3ecb610c1bf2410f44200f48c40d3599" => "progress",
        "crosshair" | "cross" | "tcross" | "cross_reverse" | "diamond_cross" => "crosshair",
        "not-allowed"
        | "no-drop"
        | "crossed_circle"
        | "forbidden"
        | "circle"
        | "03b6e0fcb3499374a867c041f52298f0" => "not-allowed",
        "grab" | "openhand" | "5aca4d189052212118709018842178c0" => "grab",
        "grabbing"
        | "closedhand"
        | "dnd-move"
        | "dnd-none"
        | "208530c400c041818281048008011002" => "grabbing",
        _ => "default",
    }
}

/// Pixels per point (in 120ths, as [`CursorImage::scale`]) of a picture `pixels` in size that
/// shows an area `logical` points in size; 1 when either is unknown. Width and height are
/// added up so a picture turned by a quarter still gives the right scale.
pub(crate) fn picture_scale(pixels: (u32, u32), logical: (u32, u32)) -> u32 {
    let pixels = u64::from(pixels.0) + u64::from(pixels.1);
    let points = u64::from(logical.0) + u64::from(logical.1);
    if pixels == 0 || points == 0 {
        return CURSOR_SCALE_ONE;
    }
    let scale = (pixels * u64::from(CURSOR_SCALE_ONE) + points / 2) / points;
    // Within a 120th of a whole scale (logical sizes are rounded): that scale.
    let whole = (scale + 60) / 120 * 120;
    let scale = if scale.abs_diff(whole) <= 1 {
        whole
    } else {
        scale
    };
    scale.clamp(30, 960) as u32
}

/// The viewer's cursor picture for a `width` x `height` BGRA image with its hot spot, drawn at
/// `scale` pixels per host point (120ths); `None` when it is empty or larger than
/// [`CURSOR_IMAGE_LIMIT`]. `premultiplied` alpha (as GNOME and wlroots give it) is undone for
/// the PNG.
pub(crate) fn cursor_image(
    width: u32,
    height: u32,
    hot_x: i32,
    hot_y: i32,
    bgra: &[u8],
    premultiplied: bool,
    scale: u32,
) -> Option<Arc<CursorImage>> {
    if width == 0
        || height == 0
        || width > CURSOR_IMAGE_LIMIT
        || height > CURSOR_IMAGE_LIMIT
        || bgra.len() < (width * height * 4) as usize
    {
        return None;
    }
    let pixels = &bgra[..(width * height * 4) as usize];
    let hot_x = hot_x.clamp(0, width as i32 - 1) as u32;
    let hot_y = hot_y.clamp(0, height as i32 - 1) as u32;
    let argb: Vec<u32> = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| u32::from_le_bytes(*p))
        .collect();
    let mut id = image_fingerprint(
        width as u16,
        height as u16,
        hot_x as u16,
        hot_y as u16,
        &argb,
    );
    // The same picture at another scale is another cursor on the viewer.
    if scale != CURSOR_SCALE_ONE {
        for b in scale.to_le_bytes() {
            id ^= u64::from(b);
            id = id.wrapping_mul(0x0100_0000_01b3);
        }
    }
    let mut rgba = Vec::with_capacity(pixels.len());
    for &[b, g, r, a] in pixels.as_chunks::<4>().0 {
        let straight = |c: u8| match a {
            0 => 0,
            255 => c,
            _ if premultiplied => {
                ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8
            }
            _ => c,
        };
        rgba.extend_from_slice(&[straight(r), straight(g), straight(b), a]);
    }
    Some(Arc::new(CursorImage {
        id,
        hot_x,
        hot_y,
        png_base64: base64(&png_rgba(width, height, &rgba)),
        scale,
    }))
}

/// The viewer's cursor picture from a compositor's cursor buffer (ext-image-copy-capture cursor
/// sessions): `height` rows `stride` bytes apart of `width` pixels in `order`, with alpha in
/// the fourth byte when `alpha` (else opaque) and premultiplied as Wayland buffers are. The
/// picture is turned upright by undoing `transform` and cut down to its visible part plus the
/// hot spot `hot` (buffer pixels): cursor planes are often 64x64 or 256x256 with a small cursor
/// in a corner. A wholly transparent (hidden) cursor becomes one transparent pixel. `scale` is
/// the buffer's pixels per host point (120ths). `None` when the visible part is larger than
/// [`CURSOR_IMAGE_LIMIT`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn cursor_from_buffer(
    src: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    order: ByteOrder,
    alpha: bool,
    transform: Transform,
    hot: (i32, i32),
    scale: u32,
) -> Option<Arc<CursorImage>> {
    if width == 0
        || height == 0
        || stride < width * 4
        || src.len() < stride * (height - 1) + width * 4
    {
        return None;
    }
    let (w, h) = if transform.swaps() {
        (height, width)
    } else {
        (width, height)
    };
    let mut upright = vec![0u8; w * h * 4];
    let mut hot_up = (hot.0.clamp(0, w as i32 - 1), hot.1.clamp(0, h as i32 - 1));
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for y in 0..h {
        for x in 0..w {
            let (sx, sy) = transform.source(x, y, w, h);
            if (sx as i32, sy as i32) == hot {
                hot_up = (x as i32, y as i32);
            }
            let p = &src[sy * stride + sx * 4..sy * stride + sx * 4 + 4];
            let a = if alpha { p[3] } else { 255 };
            let bgra = match order {
                ByteOrder::Bgrx => [p[0], p[1], p[2], a],
                ByteOrder::Rgbx => [p[2], p[1], p[0], a],
            };
            upright[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&bgra);
            if a != 0 {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
            }
        }
    }
    if x0 >= x1 {
        return cursor_image(1, 1, 0, 0, &[0; 4], true, scale);
    }
    let (hx, hy) = (hot_up.0 as usize, hot_up.1 as usize);
    let (x0, y0, x1, y1) = (x0.min(hx), y0.min(hy), x1.max(hx + 1), y1.max(hy + 1));
    let (cw, ch) = (x1 - x0, y1 - y0);
    if cw > CURSOR_IMAGE_LIMIT as usize || ch > CURSOR_IMAGE_LIMIT as usize {
        return None;
    }
    let mut cut = Vec::with_capacity(cw * ch * 4);
    for y in y0..y1 {
        cut.extend_from_slice(&upright[(y * w + x0) * 4..(y * w + x1) * 4]);
    }
    cursor_image(
        cw as u32,
        ch as u32,
        (hx - x0) as i32,
        (hy - y0) as i32,
        &cut,
        true,
        scale,
    )
}

/// CRC-32 (ISO-HDLC) as PNG chunks use it.
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for part in parts {
        for &byte in *part {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
    }
    !crc
}

/// An 8-bit RGBA PNG of `rgba`, stored without compression (cursors are small).
pub(crate) fn png_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let row = width as usize * 4;
    let mut raw = Vec::with_capacity((row + 1) * height as usize);
    for line in rgba.chunks_exact(row).take(height as usize) {
        raw.push(0);
        raw.extend_from_slice(line);
    }
    // zlib stream of stored deflate blocks.
    let mut zlib = vec![0x78, 0x01];
    let blocks = raw.chunks(0xffff);
    let count = blocks.len().max(1);
    if raw.is_empty() {
        zlib.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
    }
    for (i, block) in raw.chunks(0xffff).enumerate() {
        zlib.push(u8::from(i + 1 == count));
        let len = block.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8; 4], data: &[u8]| {
        png.extend_from_slice(&(data.len() as u32).to_be_bytes());
        png.extend_from_slice(kind);
        png.extend_from_slice(data);
        png.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
    };
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(b"IHDR", &header);
    chunk(b"IDAT", &zlib);
    chunk(b"IEND", &[]);
    png
}

/// Standard base64 with padding.
pub(crate) fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let n = (u32::from(group[0]) << 16)
            | (u32::from(*group.get(1).unwrap_or(&0)) << 8)
            | u32::from(*group.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= group.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: u32 = CURSOR_SCALE_ONE;

    #[test]
    fn base64_matches_reference() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn png_is_well_formed() {
        // A 1x1 transparent picture, checked against a known-good encoding of the same data.
        let png = png_rgba(1, 1, &[0, 0, 0, 0]);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(crc32(&[b"IEND"]), 0xae42_6082);
        assert_eq!(&png[png.len() - 4..], &0xae42_6082u32.to_be_bytes());
        // IDAT: zlib header, one final stored block of 5 bytes, Adler-32 of [0, 0, 0, 0, 0].
        let idat = png.windows(4).position(|w| w == b"IDAT").unwrap() + 4;
        assert_eq!(
            &png[idat..idat + 16],
            &[0x78, 0x01, 1, 5, 0, 0xfa, 0xff, 0, 0, 0, 0, 0, 0, 0x05, 0, 0x01]
        );
    }

    #[test]
    fn cursor_pictures_are_bounded_and_straightened() {
        assert!(cursor_image(129, 4, 0, 0, &vec![0; 129 * 16], true, ONE).is_none());
        assert!(cursor_image(0, 4, 0, 0, &[], true, ONE).is_none());
        // Half-transparent premultiplied white comes out as straight white.
        let a = cursor_image(1, 1, 5, -1, &[128, 128, 128, 128], true, ONE).unwrap();
        assert_eq!((a.hot_x, a.hot_y), (0, 0));
        let b = cursor_image(1, 1, 0, 0, &[128, 128, 128, 128], true, ONE).unwrap();
        assert_eq!(a.id, b.id);
        let c = cursor_image(1, 1, 0, 0, &[128, 128, 128, 255], true, ONE).unwrap();
        assert_ne!(a.id, c.id);
        assert_ne!(a.png_base64, c.png_base64);
    }

    #[test]
    fn scales_come_from_picture_and_logical_sizes() {
        assert_eq!(picture_scale((1920, 1080), (1920, 1080)), 120);
        assert_eq!(picture_scale((2560, 1440), (1280, 720)), 240);
        // Turned by a quarter, the scale is the same.
        assert_eq!(picture_scale((1440, 2560), (1280, 720)), 240);
        // A scale of 1.5 with the logical size rounded; 1.25.
        assert_eq!(picture_scale((2560, 1440), (1707, 960)), 180);
        assert_eq!(picture_scale((1920, 1200), (1536, 960)), 150);
        // Rounded to a whole scale when that close.
        assert_eq!(picture_scale((2560, 1440), (1283, 722)), 240);
        assert_eq!(picture_scale((0, 0), (1280, 720)), 120);
        assert_eq!(picture_scale((1280, 720), (0, 0)), 120);
    }

    #[test]
    fn the_same_picture_at_another_scale_is_another_cursor() {
        let one = cursor_image(2, 2, 1, 1, &[255; 16], true, ONE).unwrap();
        let two = cursor_image(2, 2, 1, 1, &[255; 16], true, 240).unwrap();
        assert_eq!(two.scale, 240);
        assert_eq!(one.png_base64, two.png_base64);
        assert_ne!(one.id, two.id);
        // Scale 1 keeps the ids pictures had before scales were sent.
        let argb = [u32::MAX; 4];
        assert_eq!(one.id, image_fingerprint(2, 2, 1, 1, &argb));
        let half = cursor_from_buffer(
            &[255; 16],
            2,
            2,
            8,
            ByteOrder::Bgrx,
            true,
            Transform::Normal,
            (1, 1),
            180,
        )
        .unwrap();
        assert_eq!(half.scale, 180);
        assert_ne!(half.id, one.id);
    }

    #[test]
    fn cursor_buffers_are_cut_to_the_visible_part() {
        // A 64x64 plane with a 2x3 opaque red block at (1, 2) and the hot spot at (1, 2).
        let (w, h, stride) = (64, 64, 64 * 4 + 16);
        let mut plane = vec![0u8; stride * h];
        for y in 2..5 {
            for x in 1..3 {
                plane[y * stride + x * 4..y * stride + x * 4 + 4]
                    .copy_from_slice(&[0, 0, 255, 255]);
            }
        }
        let image = |order, alpha, transform, hot| {
            cursor_from_buffer(&plane, w, h, stride, order, alpha, transform, hot, ONE).unwrap()
        };
        let red = image(ByteOrder::Bgrx, true, Transform::Normal, (1, 2));
        assert_eq!((red.hot_x, red.hot_y), (0, 0));
        assert_eq!(
            red.id,
            cursor_image(2, 3, 0, 0, &[0, 0, 255, 255].repeat(6), true, ONE)
                .unwrap()
                .id
        );
        // The hot spot stays inside the picture even off the visible part.
        let wide = image(ByteOrder::Bgrx, true, Transform::Normal, (0, 0));
        assert_eq!((wide.hot_x, wide.hot_y), (0, 0));
        assert_ne!(wide.id, red.id);
        // The other byte order is blue; a rotated plane keeps the hot spot on the same pixel.
        let blue = image(ByteOrder::Rgbx, true, Transform::Normal, (1, 2));
        assert_eq!(
            blue.id,
            cursor_image(2, 3, 0, 0, &[255, 0, 0, 255].repeat(6), true, ONE)
                .unwrap()
                .id
        );
        let turned = image(ByteOrder::Bgrx, true, Transform::R90, (1, 2));
        assert_ne!(turned.id, red.id);
        assert!(turned.hot_x < 3 && turned.hot_y < 2);
        // Without alpha the whole plane is visible; too large a cursor has no picture; a
        // hidden cursor is one clear pixel.
        assert!(cursor_from_buffer(
            &plane,
            w,
            h,
            stride,
            ByteOrder::Bgrx,
            false,
            Transform::Normal,
            (0, 0),
            ONE
        )
        .is_some());
        let big = vec![255u8; 200 * 4 * 200];
        assert!(cursor_from_buffer(
            &big,
            200,
            200,
            800,
            ByteOrder::Bgrx,
            true,
            Transform::Normal,
            (0, 0),
            ONE
        )
        .is_none());
        let hidden = cursor_from_buffer(
            &[0; 64],
            4,
            4,
            16,
            ByteOrder::Bgrx,
            true,
            Transform::Normal,
            (2, 2),
            ONE,
        )
        .unwrap();
        assert_eq!(
            hidden.id,
            cursor_image(1, 1, 0, 0, &[0; 4], true, ONE).unwrap().id
        );
    }

    #[test]
    fn theme_names_map_to_css() {
        assert_eq!(css_from_xcursor_name("left_ptr"), "default");
        assert_eq!(css_from_xcursor_name("xterm"), "text");
        assert_eq!(css_from_xcursor_name("hand2"), "pointer");
        assert_eq!(css_from_xcursor_name("sb_h_double_arrow"), "ew-resize");
        assert_eq!(css_from_xcursor_name("bottom_right_corner"), "nwse-resize");
        assert_eq!(css_from_xcursor_name("fleur"), "move");
        assert_eq!(css_from_xcursor_name("watch"), "wait");
        assert_eq!(css_from_xcursor_name(""), "default");
        assert_eq!(css_from_xcursor_name("something-new"), "default");
    }
}
