//! Pointer position and image through GDI.

use std::sync::OnceLock;

use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorInfo, GetIconInfo, LoadCursorW, CURSORINFO, CURSOR_SHOWING, HCURSOR, ICONINFO,
    IDC_APPSTARTING, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM, IDC_NO, IDC_SIZEALL, IDC_SIZENESW,
    IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IDC_WAIT,
};

use super::{from_color, from_color_without_alpha, from_monochrome, CursorShape};

fn stock_cursors() -> &'static [(isize, &'static str)] {
    static TABLE: OnceLock<Vec<(isize, &'static str)>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let ids = [
            (IDC_ARROW, "default"),
            (IDC_IBEAM, "text"),
            (IDC_HAND, "pointer"),
            (IDC_SIZEWE, "ew-resize"),
            (IDC_SIZENS, "ns-resize"),
            (IDC_SIZENWSE, "nwse-resize"),
            (IDC_SIZENESW, "nesw-resize"),
            (IDC_SIZEALL, "move"),
            (IDC_WAIT, "wait"),
            (IDC_APPSTARTING, "progress"),
            (IDC_CROSS, "crosshair"),
            (IDC_NO, "not-allowed"),
        ];
        ids.iter()
            .filter_map(|(id, css)| {
                // SAFETY: loading a shared system cursor; no ownership.
                unsafe { LoadCursorW(None, *id) }
                    .ok()
                    .map(|c| (c.0 as isize, *css))
            })
            .collect()
    })
}

/// CSS name of a cursor handle (`default` when it is not a stock cursor).
pub fn css_name(cursor: HCURSOR) -> &'static str {
    stock_cursors()
        .iter()
        .find(|(h, _)| *h == cursor.0 as isize)
        .map(|(_, c)| *c)
        .unwrap_or("default")
}

/// The cursor now: handle, screen position, shown flag.
pub fn current() -> Option<(HCURSOR, POINT, bool)> {
    let mut ci = CURSORINFO {
        cbSize: std::mem::size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: sized struct.
    unsafe { GetCursorInfo(&mut ci) }.ok()?;
    Some((
        ci.hCursor,
        ci.ptScreenPos,
        ci.flags.0 & CURSOR_SHOWING.0 != 0 && !ci.hCursor.is_invalid(),
    ))
}

/// CSS name of the cursor currently shown, like `sample_cursor` on the other systems.
pub fn sample_cursor() -> &'static str {
    match current() {
        Some((h, _, true)) => css_name(h),
        _ => "default",
    }
}

fn bitmap_bits(bitmap: HBITMAP, bits_per_pixel: u16) -> Option<(u32, u32, Vec<u8>, usize)> {
    let mut bm = BITMAP::default();
    // SAFETY: valid bitmap handle and a sized struct.
    let n = unsafe {
        GetObjectW(
            HGDIOBJ(bitmap.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut _),
        )
    };
    if n == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 || bm.bmWidth > 512 || bm.bmHeight > 1024 {
        return None;
    }
    let (w, h) = (bm.bmWidth as u32, bm.bmHeight as u32);
    let pitch = ((w as usize * usize::from(bits_per_pixel)).div_ceil(32)) * 4;
    let mut data = vec![0u8; pitch * h as usize];
    #[repr(C)]
    struct Info {
        header: BITMAPINFOHEADER,
        colors: [u32; 2],
    }
    let mut info = Info {
        header: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: bits_per_pixel,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        colors: [0, 0x00ff_ffff],
    };
    // SAFETY: screen DC released below.
    let dc = unsafe { GetDC(None) };
    // SAFETY: `data` holds `h` rows of `pitch` bytes as described by the header.
    let lines = unsafe {
        GetDIBits(
            dc,
            bitmap,
            0,
            h,
            Some(data.as_mut_ptr().cast()),
            &mut info as *mut Info as *mut BITMAPINFO,
            DIB_RGB_COLORS,
        )
    };
    // SAFETY: DC from GetDC above.
    unsafe { ReleaseDC(None, dc) };
    (lines == h as i32).then_some((w, h, data, pitch))
}

/// Reads a cursor's image through GDI.
pub fn shape_of(cursor: HCURSOR) -> Option<CursorShape> {
    let mut info = ICONINFO::default();
    // SAFETY: valid cursor handle; the bitmaps it returns are deleted below.
    unsafe { GetIconInfo(cursor.into(), &mut info) }.ok()?;
    let result = (|| {
        if !info.hbmColor.is_invalid() {
            let (w, h, bgra, pitch) = bitmap_bits(info.hbmColor, 32)?;
            if bgra.chunks_exact(4).any(|p| p[3] != 0) {
                return from_color(w, h, pitch, &bgra).map(|rgba| (w, h, rgba));
            }
            let (_, _, mask, mask_pitch) = bitmap_bits(info.hbmMask, 1)?;
            from_color_without_alpha(w, h, &bgra, &mask, mask_pitch).map(|rgba| (w, h, rgba))
        } else {
            let (w, h2, bits, pitch) = bitmap_bits(info.hbmMask, 1)?;
            from_monochrome(w, h2 / 2, pitch, &bits).map(|rgba| (w, h2 / 2, rgba))
        }
    })();
    // SAFETY: bitmaps created by GetIconInfo, owned by us.
    unsafe {
        if !info.hbmColor.is_invalid() {
            let _ = DeleteObject(info.hbmColor.into());
        }
        if !info.hbmMask.is_invalid() {
            let _ = DeleteObject(info.hbmMask.into());
        }
    }
    let (w, h, rgba) = result?;
    Some(CursorShape::new(
        w,
        h,
        info.xHotspot,
        info.yHotspot,
        rgba,
        css_name(cursor),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real GDI cursors: the arrow (colour or monochrome depending on the system) and the
    /// I-beam both convert, and are named.
    #[test]
    fn reads_system_cursors() {
        // SAFETY: shared system cursors.
        let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap();
        let shape = shape_of(arrow).expect("arrow shape");
        assert!(
            shape.width >= 16 && shape.height >= 16,
            "{}x{}",
            shape.width,
            shape.height
        );
        assert_eq!(shape.rgba.len(), (shape.width * shape.height * 4) as usize);
        assert!(
            shape.rgba.chunks(4).any(|p| p[3] == 255),
            "arrow has opaque pixels"
        );
        assert!(
            shape.rgba.chunks(4).any(|p| p[3] == 0),
            "arrow has transparent pixels"
        );
        assert_eq!(shape.css, "default");
        // SAFETY: as above.
        let beam = unsafe { LoadCursorW(None, IDC_IBEAM) }.unwrap();
        let shape = shape_of(beam).expect("ibeam shape");
        assert_eq!(shape.css, "text");
        eprintln!("arrow hot spot and ibeam {}x{}", shape.width, shape.height);
    }
}
