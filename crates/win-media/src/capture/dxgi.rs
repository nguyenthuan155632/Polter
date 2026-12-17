//! Desktop Duplication on the adapter that scans the display out.
//!
//! Each new desktop image is copied (or tone-mapped, on an HDR desktop) into a private BGRA
//! texture that also serves key-frame repeats, then into a shared texture for the encoder.
//! The duplicated frame is released right after the copy. The image is in scan-out
//! orientation; the frame carries the rotation.

use windows::core::Interface;
use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
    DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270, DXGI_MODE_ROTATION_ROTATE90,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIOutput5, IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_ACCESS_DENIED,
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
    DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, DXGI_ERROR_SESSION_DISCONNECTED, DXGI_ERROR_UNSUPPORTED,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
};

use super::select::{Grab, Source, SourceError};
use super::Image;
use crate::clock::{now_ns, qpc_to_ns};
use crate::cursor::{self, CursorShape};
use crate::d3d::{find_output, texture_desc, Device, SharedPool, ToneMapper};
use crate::display::Display;

pub(crate) struct DxgiSource {
    dev: Device,
    dup: IDXGIOutputDuplication,
    rotation: u32,
    size: (u32, u32),
    hdr_format: bool,
    sdr_white_nits: f32,
    tonemap: Option<ToneMapper>,
    scratch: Option<ID3D11Texture2D>,
    last: Option<ID3D11Texture2D>,
    pool: SharedPool,
    shape_buf: Vec<u8>,
    held: bool,
}

/// Maps a duplication error to the recovery the selector should take.
pub(crate) fn classify(e: &windows::core::Error, step: &str) -> SourceError {
    let text = format!("{step}: HRESULT 0x{:08X}", e.code().0 as u32);
    let c = e.code();
    if c == DXGI_ERROR_DEVICE_REMOVED || c == DXGI_ERROR_DEVICE_RESET {
        SourceError::DeviceLost(text)
    } else if c == DXGI_ERROR_ACCESS_LOST
        || c == DXGI_ERROR_ACCESS_DENIED
        || c == E_ACCESSDENIED
        || c == DXGI_ERROR_NOT_CURRENTLY_AVAILABLE
        || c == DXGI_ERROR_SESSION_DISCONNECTED
    {
        SourceError::AccessLost(text)
    } else {
        SourceError::Failed(text)
    }
}

impl DxgiSource {
    pub(crate) fn open(d: &Display) -> Result<DxgiSource, SourceError> {
        let (adapter, output) = find_output(&d.gdi_name)
            .ok_or_else(|| SourceError::Failed(format!("no DXGI output for {}", d.gdi_name)))?;
        let dev = Device::new(&adapter).map_err(SourceError::Failed)?;
        let mut hdr_format = false;
        let dup = if d.hdr {
            // FP16 scRGB keeps the HDR desktop intact for the tone map.
            let formats: [DXGI_FORMAT; 1] = [DXGI_FORMAT_R16G16B16A16_FLOAT];
            match output.cast::<IDXGIOutput5>().ok().map(|o5| {
                // SAFETY: live output and device; formats array lives across the call.
                unsafe { o5.DuplicateOutput1(&dev.device, 0, &formats) }
            }) {
                Some(Ok(dup)) => {
                    hdr_format = true;
                    dup
                }
                _ => {
                    // SAFETY: as above.
                    unsafe { output.DuplicateOutput(&dev.device) }
                        .map_err(|e| classify(&e, "DuplicateOutput"))?
                }
            }
        } else {
            // SAFETY: live output and device.
            unsafe { output.DuplicateOutput(&dev.device) }.map_err(|e| {
                if e.code() == DXGI_ERROR_UNSUPPORTED {
                    SourceError::Failed(
                        "Desktop Duplication unsupported (hybrid GPU or remote session)".into(),
                    )
                } else {
                    classify(&e, "DuplicateOutput")
                }
            })?
        };
        // SAFETY: live duplication.
        let desc = unsafe { dup.GetDesc() };
        let rotation = match desc.Rotation {
            r if r == DXGI_MODE_ROTATION_ROTATE90 => 90,
            r if r == DXGI_MODE_ROTATION_ROTATE180 => 180,
            r if r == DXGI_MODE_ROTATION_ROTATE270 => 270,
            _ => 0,
        };
        let tonemap = if hdr_format {
            Some(ToneMapper::new(&dev).map_err(SourceError::Failed)?)
        } else {
            None
        };
        Ok(DxgiSource {
            dev,
            dup,
            rotation,
            size: (desc.ModeDesc.Width, desc.ModeDesc.Height),
            hdr_format,
            sdr_white_nits: d.sdr_white_nits,
            tonemap,
            scratch: None,
            last: None,
            pool: SharedPool::new(),
            shape_buf: Vec::new(),
            held: false,
        })
    }

    fn release_frame(&mut self) {
        if self.held {
            // SAFETY: a frame is held.
            let _ = unsafe { self.dup.ReleaseFrame() };
            self.held = false;
        }
    }

    fn pointer_shape(&mut self, size: u32) -> Option<CursorShape> {
        self.shape_buf.resize(size as usize, 0);
        let mut needed = 0u32;
        let mut info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
        // SAFETY: buffer of `size` bytes and out pointers.
        unsafe {
            self.dup.GetFramePointerShape(
                size,
                self.shape_buf.as_mut_ptr().cast(),
                &mut needed,
                &mut info,
            )
        }
        .ok()?;
        let buf = &self.shape_buf[..needed as usize];
        let pitch = info.Pitch as usize;
        let (w, h, rgba) = match info.Type {
            t if t == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32 => (
                info.Width,
                info.Height,
                cursor::from_color(info.Width, info.Height, pitch, buf)?,
            ),
            t if t == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 => (
                info.Width,
                info.Height,
                cursor::from_masked_color(info.Width, info.Height, pitch, buf)?,
            ),
            t if t == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 => (
                info.Width,
                info.Height / 2,
                cursor::from_monochrome(info.Width, info.Height / 2, pitch, buf)?,
            ),
            _ => return None,
        };
        let css = cursor::current()
            .map(|(h, _, _)| cursor::css_name(h))
            .unwrap_or("default");
        Some(CursorShape::new(
            w,
            h,
            info.HotSpot.x.max(0) as u32,
            info.HotSpot.y.max(0) as u32,
            rgba,
            css,
        ))
    }

    fn ensure_last(&mut self) -> Result<ID3D11Texture2D, SourceError> {
        if let Some(t) = &self.last {
            return Ok(t.clone());
        }
        let t = self
            .dev
            .texture(
                self.size.0,
                self.size.1,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                0,
            )
            .map_err(SourceError::Failed)?;
        self.last = Some(t.clone());
        Ok(t)
    }

    /// Copies the private last image into a shared texture for the encoder.
    fn publish(&mut self) -> Result<Option<Image>, SourceError> {
        let Some(last) = self.last.clone() else {
            return Ok(None);
        };
        let Some(shared) = self
            .pool
            .take(&self.dev, self.size.0, self.size.1)
            .map_err(SourceError::Failed)?
        else {
            // Every shared texture is still with the encoder: drop this image.
            return Ok(None);
        };
        // SAFETY: same device, same size and format.
        unsafe { self.dev.context.CopyResource(&shared.texture, &last) };
        shared.writer_publish();
        Ok(Some(Image::Gpu {
            texture: shared,
            rotation: self.rotation,
        }))
    }
}

impl Source<Image> for DxgiSource {
    fn grab(&mut self, timeout_ms: u32) -> Result<Grab<Image>, SourceError> {
        self.release_frame();
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: valid out pointers.
        match unsafe {
            self.dup
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
        } {
            Ok(()) => self.held = true,
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Grab::nothing()),
            Err(e) => return Err(classify(&e, "AcquireNextFrame")),
        }
        let shape = if info.PointerShapeBufferSize > 0 {
            self.pointer_shape(info.PointerShapeBufferSize)
        } else {
            None
        };
        let new_image = info.LastPresentTime != 0 || info.AccumulatedFrames > 0;
        let mut image = None;
        if new_image {
            let tex: ID3D11Texture2D = resource
                .ok_or_else(|| SourceError::Failed("no desktop image".into()))?
                .cast()
                .map_err(|e| classify(&e, "desktop texture"))?;
            let desc = texture_desc(&tex);
            if (desc.Width, desc.Height) != self.size {
                // The mode changed under us; reopen with the new size.
                self.release_frame();
                return Err(SourceError::AccessLost("desktop size changed".into()));
            }
            let last = self.ensure_last()?;
            if self.hdr_format && desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                // Duplication textures cannot always be bound as shader input: copy first.
                if self.scratch.is_none() {
                    self.scratch = Some(
                        self.dev
                            .texture(
                                self.size.0,
                                self.size.1,
                                DXGI_FORMAT_R16G16B16A16_FLOAT,
                                D3D11_BIND_SHADER_RESOURCE.0 as u32,
                                0,
                            )
                            .map_err(SourceError::Failed)?,
                    );
                }
                let scratch = self
                    .scratch
                    .clone()
                    .ok_or_else(|| SourceError::Failed("scratch".into()))?;
                // SAFETY: same size and format.
                unsafe { self.dev.context.CopyResource(&scratch, &tex) };
                self.release_frame();
                let white = self.sdr_white_nits;
                if let Some(tm) = &mut self.tonemap {
                    tm.run(&self.dev, &scratch, &last, white)
                        .map_err(SourceError::Failed)?;
                }
            } else if desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM {
                // SAFETY: same size and format.
                unsafe { self.dev.context.CopyResource(&last, &tex) };
                self.release_frame();
            } else {
                self.release_frame();
                return Err(SourceError::AccessLost(format!(
                    "unexpected desktop format {}",
                    desc.Format.0
                )));
            }
            let ts = if info.LastPresentTime != 0 {
                qpc_to_ns(info.LastPresentTime)
            } else {
                now_ns()
            };
            image = self.publish()?.map(|i| (i, ts));
        }
        self.release_frame();
        Ok(Grab { image, shape })
    }

    fn repeat(&mut self) -> Option<Image> {
        self.publish().ok().flatten()
    }
}

impl Drop for DxgiSource {
    fn drop(&mut self) {
        self.release_frame();
    }
}
