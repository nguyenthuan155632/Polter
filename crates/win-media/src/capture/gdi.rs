//! GDI capture: `BitBlt` of the display into a DIB section, polled at the frame rate. The
//! last resort when there is no usable GPU path. Unchanged images are not reported, so an
//! idle screen produces no frames here either.

use std::sync::Arc;

use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HBITMAP, HDC,
    HGDIOBJ, SRCCOPY,
};

use super::select::{Grab, Source, SourceError};
use super::{CpuFrame, Image};
use crate::clock::now_ns;
use crate::display::Display;

pub(crate) struct GdiSource {
    screen: HDC,
    mem: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    last: Option<Arc<Vec<u8>>>,
    interval_ns: i64,
    next_ns: i64,
}

impl GdiSource {
    pub(crate) fn open(d: &Display) -> Result<GdiSource, SourceError> {
        let (width, height) = (d.pixel_width, d.pixel_height);
        if width == 0 || height == 0 {
            return Err(SourceError::Failed("empty display".into()));
        }
        // SAFETY: screen DC, released in Drop.
        let screen = unsafe { GetDC(None) };
        if screen.is_invalid() {
            return Err(SourceError::AccessLost("no screen DC".into()));
        }
        // SAFETY: compatible memory DC, deleted in Drop.
        let mem = unsafe { CreateCompatibleDC(Some(screen)) };
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: valid header; the section is owned and deleted in Drop.
        let bitmap =
            unsafe { CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0) };
        let bitmap = match bitmap {
            Ok(b) if !bits.is_null() => b,
            _ => {
                // SAFETY: created above.
                unsafe {
                    let _ = DeleteDC(mem);
                    ReleaseDC(None, screen);
                }
                return Err(SourceError::Failed("CreateDIBSection failed".into()));
            }
        };
        // SAFETY: select the section into the memory DC; restored in Drop.
        let old = unsafe { SelectObject(mem, bitmap.into()) };
        Ok(GdiSource {
            screen,
            mem,
            bitmap,
            old,
            bits: bits.cast(),
            x: d.x,
            y: d.y,
            width,
            height,
            last: None,
            interval_ns: 33_333_333,
            next_ns: 0,
        })
    }
}

impl Source<Image> for GdiSource {
    fn grab(&mut self, timeout_ms: u32) -> Result<Grab<Image>, SourceError> {
        let now = now_ns();
        if now < self.next_ns {
            let wait = ((self.next_ns - now) / 1_000_000).min(i64::from(timeout_ms));
            std::thread::sleep(std::time::Duration::from_millis(wait.max(0) as u64));
            if now_ns() < self.next_ns {
                return Ok(Grab::nothing());
            }
        }
        self.next_ns = now_ns() + self.interval_ns;
        // SAFETY: both DCs are live; the section matches the display size.
        let blit = unsafe {
            BitBlt(
                self.mem,
                0,
                0,
                self.width as i32,
                self.height as i32,
                Some(self.screen),
                self.x,
                self.y,
                SRCCOPY | CAPTUREBLT,
            )
        };
        if blit.is_err() {
            // Fails while a secure desktop is shown; that passes.
            return Err(SourceError::AccessLost("BitBlt failed".into()));
        }
        let len = self.width as usize * self.height as usize * 4;
        // SAFETY: the DIB section holds `len` bytes and GDI is done writing (BitBlt returned).
        let pixels = unsafe { std::slice::from_raw_parts(self.bits, len) };
        if self.last.as_ref().is_some_and(|l| l.as_slice() == pixels) {
            return Ok(Grab::nothing());
        }
        let bytes = Arc::new(pixels.to_vec());
        self.last = Some(bytes.clone());
        let frame = CpuFrame {
            width: self.width,
            height: self.height,
            stride: self.width as usize * 4,
            bytes,
        };
        Ok(Grab {
            image: Some((Image::Cpu(frame), now)),
            shape: None,
        })
    }

    fn repeat(&mut self) -> Option<Image> {
        let bytes = self.last.clone()?;
        Some(Image::Cpu(CpuFrame {
            width: self.width,
            height: self.height,
            stride: self.width as usize * 4,
            bytes,
        }))
    }

    fn set_fps(&mut self, fps: u32) {
        self.interval_ns = 1_000_000_000 / i64::from(fps.clamp(1, 240));
    }
}

impl Drop for GdiSource {
    fn drop(&mut self) {
        // SAFETY: objects created in `open`, released once in reverse order.
        unsafe {
            SelectObject(self.mem, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.mem);
            ReleaseDC(None, self.screen);
        }
    }
}
