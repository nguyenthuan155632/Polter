//! Windows.Graphics.Capture of a monitor (Windows 10 1903 and later). Used when Desktop
//! Duplication is unavailable (some hybrid-GPU laptops, remote sessions). Frames arrive on a
//! free-threaded pool; the arrival event wakes `grab`.

use std::sync::mpsc::{self, Receiver};

use windows::core::Interface;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONULL};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use super::select::{Grab, Source, SourceError};
use super::Image;
use crate::clock::now_ns;
use crate::d3d::{find_output, texture_desc, Device, SharedPool, ToneMapper};
use crate::display::Display;

fn failed(step: &str) -> impl Fn(windows::core::Error) -> SourceError + '_ {
    move |e| SourceError::Failed(format!("{step}: HRESULT 0x{:08X}", e.code().0 as u32))
}

pub(crate) struct WgcSource {
    dev: Device,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    arrived: Receiver<()>,
    size: (u32, u32),
    hdr: bool,
    sdr_white_nits: f32,
    tonemap: Option<ToneMapper>,
    last: Option<ID3D11Texture2D>,
    shared: SharedPool,
}

impl WgcSource {
    pub(crate) fn open(d: &Display) -> Result<WgcSource, SourceError> {
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            return Err(SourceError::Failed(
                "Windows.Graphics.Capture is not supported".into(),
            ));
        }
        // SAFETY: plain lookup of the monitor under a point inside the display.
        let monitor = unsafe {
            MonitorFromPoint(
                POINT {
                    x: d.x + 1,
                    y: d.y + 1,
                },
                MONITOR_DEFAULTTONULL,
            )
        };
        if monitor.is_invalid() {
            return Err(SourceError::AccessLost("monitor not found".into()));
        }
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(failed("capture item factory"))?;
        // SAFETY: valid monitor handle.
        let item: GraphicsCaptureItem =
            unsafe { interop.CreateForMonitor(monitor) }.map_err(failed("CreateForMonitor"))?;
        let (adapter, _) = find_output(&d.gdi_name)
            .ok_or_else(|| SourceError::Failed("no adapter for the display".into()))?;
        let dev = Device::new(&adapter).map_err(SourceError::Failed)?;
        let dxgi: IDXGIDevice = dev.device.cast().map_err(failed("IDXGIDevice"))?;
        // SAFETY: live DXGI device.
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .map_err(failed("WinRT device"))?;
        let d3d: IDirect3DDevice = inspectable.cast().map_err(failed("IDirect3DDevice"))?;
        let size = item.Size().map_err(failed("item size"))?;
        let format = if d.hdr {
            DirectXPixelFormat::R16G16B16A16Float
        } else {
            DirectXPixelFormat::B8G8R8A8UIntNormalized
        };
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d, format, 2, size)
            .map_err(failed("frame pool"))?;
        let session = pool
            .CreateCaptureSession(&item)
            .map_err(failed("capture session"))?;
        let _ = session.SetIsCursorCaptureEnabled(false);
        // Windows 11 only; the yellow border is harmless where this fails.
        let _ = session.SetIsBorderRequired(false);
        let (tx, arrived) = mpsc::sync_channel(1);
        pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
            let _ = tx.try_send(());
            Ok(())
        }))
        .map_err(failed("FrameArrived"))?;
        session.StartCapture().map_err(failed("StartCapture"))?;
        let tonemap = if d.hdr {
            Some(ToneMapper::new(&dev).map_err(SourceError::Failed)?)
        } else {
            None
        };
        Ok(WgcSource {
            dev,
            pool,
            session,
            arrived,
            size: (size.Width.max(1) as u32, size.Height.max(1) as u32),
            hdr: d.hdr,
            sdr_white_nits: d.sdr_white_nits,
            tonemap,
            last: None,
            shared: SharedPool::new(),
        })
    }

    fn publish(&mut self) -> Result<Option<Image>, SourceError> {
        let Some(last) = self.last.clone() else {
            return Ok(None);
        };
        let Some(shared) = self
            .shared
            .take(&self.dev, self.size.0, self.size.1)
            .map_err(SourceError::Failed)?
        else {
            return Ok(None);
        };
        // SAFETY: same device, size and format.
        unsafe { self.dev.context.CopyResource(&shared.texture, &last) };
        shared.writer_publish();
        Ok(Some(Image::Gpu {
            texture: shared,
            rotation: 0,
        }))
    }
}

impl Source<Image> for WgcSource {
    fn grab(&mut self, timeout_ms: u32) -> Result<Grab<Image>, SourceError> {
        let _ = self
            .arrived
            .recv_timeout(std::time::Duration::from_millis(u64::from(timeout_ms)));
        // Take the newest frame; older ones are dropped.
        let mut newest = None;
        while let Ok(f) = self.pool.TryGetNextFrame() {
            newest = Some(f);
        }
        let Some(frame) = newest else {
            return Ok(Grab::nothing());
        };
        let content: SizeInt32 = frame.ContentSize().map_err(failed("content size"))?;
        if (content.Width.max(1) as u32, content.Height.max(1) as u32) != self.size {
            return Err(SourceError::AccessLost("display size changed".into()));
        }
        let surface = frame.Surface().map_err(failed("surface"))?;
        let access: IDirect3DDxgiInterfaceAccess =
            surface.cast().map_err(failed("surface access"))?;
        // SAFETY: the surface is a D3D11 texture on our device.
        let tex: ID3D11Texture2D =
            unsafe { access.GetInterface() }.map_err(failed("surface texture"))?;
        let desc = texture_desc(&tex);
        if self.last.is_none() {
            self.last = Some(
                self.dev
                    .texture(
                        desc.Width,
                        desc.Height,
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                        (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                        0,
                    )
                    .map_err(SourceError::Failed)?,
            );
        }
        let last = self
            .last
            .clone()
            .ok_or_else(|| SourceError::Failed("texture".into()))?;
        if self.hdr && desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
            let white = self.sdr_white_nits;
            if let Some(tm) = &mut self.tonemap {
                tm.run(&self.dev, &tex, &last, white)
                    .map_err(SourceError::Failed)?;
            }
        } else {
            // SAFETY: same device, size and format.
            unsafe { self.dev.context.CopyResource(&last, &tex) };
        }
        drop(frame);
        let image = self.publish()?.map(|i| (i, now_ns()));
        Ok(Grab { image, shape: None })
    }

    fn repeat(&mut self) -> Option<Image> {
        self.publish().ok().flatten()
    }
}

impl Drop for WgcSource {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
