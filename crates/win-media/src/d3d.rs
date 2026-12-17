//! Direct3D 11 helpers: devices on a chosen adapter, textures shared between devices with a
//! keyed mutex, the video processor (BGRA to NV12, scaling, rotation) and the HDR tone map.

use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use windows::core::{Interface, PCSTR};
use windows::Win32::Foundation::{HANDLE, HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL,
    D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

use crate::wide::from_wide;

/// `(high << 32) | low` of an adapter LUID.
pub(crate) fn luid_key(luid: windows::Win32::Foundation::LUID) -> i64 {
    (i64::from(luid.HighPart) << 32) | i64::from(luid.LowPart)
}

pub(crate) fn hr(step: &str, e: windows::core::Error) -> String {
    format!("{step} failed (HRESULT 0x{:08X})", e.code().0 as u32)
}

/// A device and its immediate context. The context is used from several threads, so the
/// device is multithread protected.
#[derive(Clone)]
pub(crate) struct Device {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub luid: i64,
}

// SAFETY: the device is free threaded and its context is multithread protected (set below).
unsafe impl Send for Device {}
// SAFETY: as above.
unsafe impl Sync for Device {}

pub(crate) fn factory() -> Result<IDXGIFactory1, String> {
    // SAFETY: plain factory creation.
    unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }.map_err(|e| hr("CreateDXGIFactory1", e))
}

/// Hardware adapters (software ones skipped).
pub(crate) fn adapters() -> Vec<IDXGIAdapter1> {
    let Ok(f) = factory() else { return Vec::new() };
    let mut list = Vec::new();
    for i in 0..16 {
        // SAFETY: index enumeration; stops at DXGI_ERROR_NOT_FOUND.
        let Ok(a) = (unsafe { f.EnumAdapters1(i) }) else {
            break;
        };
        // SAFETY: live adapter.
        if let Ok(d) = unsafe { a.GetDesc1() } {
            if d.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) == 0 {
                list.push(a);
            }
        }
    }
    list
}

pub(crate) fn adapter_by_luid(luid: i64) -> Option<IDXGIAdapter1> {
    adapters().into_iter().find(|a| {
        // SAFETY: live adapter.
        unsafe { a.GetDesc1() }
            .map(|d| luid_key(d.AdapterLuid) == luid)
            .unwrap_or(false)
    })
}

/// The adapter and output that scan out a GDI display (`\\.\DISPLAYn`).
pub(crate) fn find_output(gdi_name: &str) -> Option<(IDXGIAdapter1, IDXGIOutput1)> {
    for a in adapters() {
        for j in 0..16 {
            // SAFETY: index enumeration.
            let Ok(o) = (unsafe { a.EnumOutputs(j) }) else {
                break;
            };
            // SAFETY: live output.
            let Ok(d) = (unsafe { o.GetDesc() }) else {
                continue;
            };
            if from_wide(&d.DeviceName).eq_ignore_ascii_case(gdi_name) {
                if let Ok(o1) = o.cast::<IDXGIOutput1>() {
                    return Some((a, o1));
                }
            }
        }
    }
    None
}

impl Device {
    /// Creates a video-capable device on `adapter`.
    pub(crate) fn new(adapter: &IDXGIAdapter1) -> Result<Device, String> {
        let levels: [D3D_FEATURE_LEVEL; 4] = [
            D3D_FEATURE_LEVEL_11_1,
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];
        let mut device = None;
        let mut context = None;
        // SAFETY: valid adapter and out pointers.
        unsafe {
            D3D11CreateDevice(
                &adapter
                    .cast::<IDXGIAdapter>()
                    .map_err(|e| hr("adapter", e))?,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .map_err(|e| hr("D3D11CreateDevice", e))?;
        let device: ID3D11Device = device.ok_or("no device")?;
        let context: ID3D11DeviceContext = context.ok_or("no context")?;
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            // SAFETY: live interface.
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }
        // SAFETY: live adapter.
        let desc = unsafe { adapter.GetDesc1() }.map_err(|e| hr("adapter description", e))?;
        Ok(Device {
            device,
            context,
            luid: luid_key(desc.AdapterLuid),
        })
    }

    pub(crate) fn texture(
        &self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
        bind: u32,
        misc: u32,
    ) -> Result<ID3D11Texture2D, String> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind,
            CPUAccessFlags: 0,
            MiscFlags: misc,
        };
        let mut tex = None;
        // SAFETY: valid description and out pointer.
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut tex)) }
            .map_err(|e| hr("CreateTexture2D", e))?;
        tex.ok_or_else(|| "no texture".into())
    }

    pub(crate) fn staging(
        &self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> Result<ID3D11Texture2D, String> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut tex = None;
        // SAFETY: valid description and out pointer.
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut tex)) }
            .map_err(|e| hr("CreateTexture2D (staging)", e))?;
        tex.ok_or_else(|| "no texture".into())
    }
}

pub(crate) fn texture_desc(t: &ID3D11Texture2D) -> D3D11_TEXTURE2D_DESC {
    let mut d = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: live texture and out pointer.
    unsafe { t.GetDesc(&mut d) };
    d
}

/// Acquires a keyed mutex; `false` on timeout or error. (`AcquireSync` reports a timeout as a
/// success code, so the raw HRESULT is checked.)
pub(crate) fn acquire(m: &IDXGIKeyedMutex, key: u64, ms: u32) -> bool {
    // SAFETY: direct vtable call on a live interface with plain arguments.
    let code = unsafe { (Interface::vtable(m).AcquireSync)(Interface::as_raw(m), key, ms) };
    // WAIT_TIMEOUT (0x102) and WAIT_ABANDONED (0x80) are success codes too.
    code.0 == 0
}

pub(crate) fn release(m: &IDXGIKeyedMutex, key: u64) {
    // SAFETY: live interface; releasing a held mutex.
    let _ = unsafe { m.ReleaseSync(key) };
}

/// A BGRA texture on the capture device shared with the encoder device.
///
/// Keyed mutex protocol: key 0 lets the capture side write, key 1 lets the encoder read.
/// The encoder hands it back with key 0; a frame dropped unread stays at key 1, which
/// `writer_key` remembers so the capture side can take it back.
pub struct SharedTexture {
    pub(crate) texture: ID3D11Texture2D,
    pub(crate) mutex: IDXGIKeyedMutex,
    pub(crate) handle: HANDLE,
    pub(crate) writer_key: AtomicU64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) luid: i64,
}

// SAFETY: D3D11 resources are free threaded; access is ordered by the keyed mutex.
unsafe impl Send for SharedTexture {}
// SAFETY: as above.
unsafe impl Sync for SharedTexture {}

impl SharedTexture {
    pub(crate) fn new(dev: &Device, width: u32, height: u32) -> Result<SharedTexture, String> {
        let texture = dev.texture(
            width,
            height,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0 as u32,
        )?;
        let mutex = texture
            .cast::<IDXGIKeyedMutex>()
            .map_err(|e| hr("keyed mutex", e))?;
        // SAFETY: live resource.
        let handle = unsafe {
            texture
                .cast::<IDXGIResource>()
                .map_err(|e| hr("resource", e))?
                .GetSharedHandle()
        }
        .map_err(|e| hr("GetSharedHandle", e))?;
        Ok(SharedTexture {
            texture,
            mutex,
            handle,
            writer_key: AtomicU64::new(0),
            width,
            height,
            luid: dev.luid,
        })
    }

    /// Pixel size.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// LUID of the adapter that owns it.
    pub fn adapter_luid(&self) -> i64 {
        self.luid
    }

    pub(crate) fn writer_acquire(&self) -> bool {
        acquire(&self.mutex, self.writer_key.load(Ordering::Acquire), 0)
    }

    pub(crate) fn writer_publish(&self) {
        self.writer_key.store(1, Ordering::Release);
        release(&self.mutex, 1);
    }
}

/// A shared texture opened on another device, for reading.
pub(crate) struct OpenedTexture {
    pub texture: ID3D11Texture2D,
    pub mutex: IDXGIKeyedMutex,
}

/// Opens shared textures on a reader device, once per handle.
#[derive(Default)]
pub(crate) struct SharedOpener {
    cache: HashMap<isize, OpenedTexture>,
}

impl SharedOpener {
    pub(crate) fn open(
        &mut self,
        dev: &Device,
        shared: &SharedTexture,
    ) -> Result<&OpenedTexture, String> {
        let key = shared.handle.0 as isize;
        if !self.cache.contains_key(&key) {
            if self.cache.len() > 32 {
                self.cache.clear();
            }
            // SAFETY: a legacy shared handle from GetSharedHandle on the same adapter.
            let mut opened: Option<ID3D11Texture2D> = None;
            // SAFETY: a legacy shared handle from GetSharedHandle on the same adapter.
            unsafe { dev.device.OpenSharedResource(shared.handle, &mut opened) }
                .map_err(|e| hr("OpenSharedResource", e))?;
            let texture = opened.ok_or("no shared texture")?;
            let mutex = texture
                .cast::<IDXGIKeyedMutex>()
                .map_err(|e| hr("keyed mutex", e))?;
            self.cache.insert(key, OpenedTexture { texture, mutex });
        }
        self.cache.get(&key).ok_or_else(|| "shared texture".into())
    }
}

/// Reads a shared frame on the reader device: waits for key 1, runs `f`, hands it back.
pub(crate) fn read_shared<T>(
    opened: &OpenedTexture,
    shared: &SharedTexture,
    f: impl FnOnce(&ID3D11Texture2D) -> T,
) -> Result<T, String> {
    if !acquire(&opened.mutex, 1, 100) {
        return Err("shared frame not ready".into());
    }
    let r = f(&opened.texture);
    shared.writer_key.store(0, Ordering::Release);
    release(&opened.mutex, 0);
    Ok(r)
}

/// Video processor colour conversion on one device: any supported RGB input to NV12 BT.709
/// limited range, with scaling and rotation.
pub(crate) struct VideoConverter {
    video: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    in_size: (u32, u32),
    out_size: (u32, u32),
    inputs: HashMap<usize, ID3D11VideoProcessorInputView>,
    outputs: HashMap<usize, ID3D11VideoProcessorOutputView>,
}

impl VideoConverter {
    pub(crate) fn new(
        dev: &Device,
        in_size: (u32, u32),
        out_size: (u32, u32),
    ) -> Result<VideoConverter, String> {
        let video = dev
            .device
            .cast::<ID3D11VideoDevice>()
            .map_err(|e| hr("video device", e))?;
        let vctx = dev
            .context
            .cast::<ID3D11VideoContext>()
            .map_err(|e| hr("video context", e))?;
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            InputWidth: in_size.0,
            InputHeight: in_size.1,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            OutputWidth: out_size.0,
            OutputHeight: out_size.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        // SAFETY: valid description.
        let enumerator = unsafe { video.CreateVideoProcessorEnumerator(&content) }
            .map_err(|e| hr("video processor formats", e))?;
        // SAFETY: valid enumerator.
        let processor = unsafe { video.CreateVideoProcessor(&enumerator, 0) }
            .map_err(|e| hr("video processor", e))?;
        // SAFETY: plain state setters on live objects.
        unsafe {
            vctx.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            vctx.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            if let Ok(v1) = vctx.cast::<ID3D11VideoContext1>() {
                v1.VideoProcessorSetStreamColorSpace1(
                    &processor,
                    0,
                    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                );
                v1.VideoProcessorSetOutputColorSpace1(
                    &processor,
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
                );
            } else {
                let mut input = D3D11_VIDEO_PROCESSOR_COLOR_SPACE::default();
                input._bitfield = 0; // RGB, full range (nominal range bits set below)
                input._bitfield |= 2 << 4; // Nominal_Range = 0-255
                vctx.VideoProcessorSetStreamColorSpace(&processor, 0, &input);
                let mut output = D3D11_VIDEO_PROCESSOR_COLOR_SPACE::default();
                output._bitfield = 0b10; // YCbCr_Matrix = BT.709
                output._bitfield |= 1 << 4; // Nominal_Range = 16-235
                vctx.VideoProcessorSetOutputColorSpace(&processor, &output);
            }
            let full = RECT {
                left: 0,
                top: 0,
                right: out_size.0 as i32,
                bottom: out_size.1 as i32,
            };
            vctx.VideoProcessorSetOutputTargetRect(&processor, true, Some(&full));
        }
        Ok(VideoConverter {
            video,
            vctx,
            enumerator,
            processor,
            in_size,
            out_size,
            inputs: HashMap::new(),
            outputs: HashMap::new(),
        })
    }

    pub(crate) fn fits(&self, in_size: (u32, u32), out_size: (u32, u32)) -> bool {
        self.in_size == in_size && self.out_size == out_size
    }

    /// Converts `input` into the NV12 `output`, rotating clockwise by `rotation` degrees.
    pub(crate) fn convert(
        &mut self,
        input: &ID3D11Texture2D,
        output: &ID3D11Texture2D,
        rotation: u32,
    ) -> Result<(), String> {
        let ikey = input.as_raw() as usize;
        if !self.inputs.contains_key(&ikey) {
            if self.inputs.len() > 16 {
                self.inputs.clear();
            }
            let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: 0,
                    },
                },
            };
            let mut view = None;
            // SAFETY: valid texture, enumerator and description.
            unsafe {
                self.video.CreateVideoProcessorInputView(
                    input,
                    &self.enumerator,
                    &desc,
                    Some(&mut view),
                )
            }
            .map_err(|e| hr("video processor input view", e))?;
            self.inputs.insert(ikey, view.ok_or("no input view")?);
        }
        let okey = output.as_raw() as usize;
        if !self.outputs.contains_key(&okey) {
            if self.outputs.len() > 16 {
                self.outputs.clear();
            }
            let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            let mut view = None;
            // SAFETY: as above.
            unsafe {
                self.video.CreateVideoProcessorOutputView(
                    output,
                    &self.enumerator,
                    &desc,
                    Some(&mut view),
                )
            }
            .map_err(|e| hr("video processor output view", e))?;
            self.outputs.insert(okey, view.ok_or("no output view")?);
        }
        let rot = match rotation {
            90 => D3D11_VIDEO_PROCESSOR_ROTATION_90,
            180 => D3D11_VIDEO_PROCESSOR_ROTATION_180,
            270 => D3D11_VIDEO_PROCESSOR_ROTATION_270,
            _ => D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY,
        };
        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            OutputIndex: 0,
            InputFrameOrField: 0,
            PastFrames: 0,
            FutureFrames: 0,
            ppPastSurfaces: std::ptr::null_mut(),
            pInputSurface: ManuallyDrop::new(self.inputs.get(&ikey).cloned()),
            ppFutureSurfaces: std::ptr::null_mut(),
            ppPastSurfacesRight: std::ptr::null_mut(),
            pInputSurfaceRight: ManuallyDrop::new(None),
            ppFutureSurfacesRight: std::ptr::null_mut(),
        };
        let out_view = self.outputs.get(&okey).cloned().ok_or("no output view")?;
        // SAFETY: live processor and views; the stream array lives across the call.
        let r = unsafe {
            self.vctx.VideoProcessorSetStreamRotation(
                &self.processor,
                0,
                rot != D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY,
                rot,
            );
            self.vctx
                .VideoProcessorBlt(&self.processor, &out_view, 0, &[stream.clone()])
        };
        // The stream struct holds an extra reference in a ManuallyDrop; release it.
        let mut stream = stream;
        // SAFETY: drops the clone held by the local stream exactly once.
        unsafe { ManuallyDrop::drop(&mut stream.pInputSurface) };
        r.map_err(|e| hr("VideoProcessorBlt", e))
    }
}

const TONEMAP_HLSL: &str = r#"
Texture2D src : register(t0);
cbuffer P : register(b0) { float whiteScale; float3 pad; };
float4 vs(uint id : SV_VertexID) : SV_Position {
    float2 uv = float2((id << 1) & 2, id & 2);
    return float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
}
float3 toSrgb(float3 c) {
    float3 lo = 12.92 * c;
    float3 hi = 1.055 * pow(max(c, 0.0031308), 1.0 / 2.4) - 0.055;
    return lerp(lo, hi, step(0.0031308, c));
}
float4 ps(float4 pos : SV_Position) : SV_Target {
    // scRGB: 1.0 is 80 nits. After scaling, 1.0 is the SDR white the user chose.
    float3 c = max(src.Load(int3(int2(pos.xy), 0)).rgb, 0.0) * whiteScale;
    float m = max(c.r, max(c.g, c.b));
    if (m > 0.8) {
        // Highlights above 80% of SDR white roll off towards 1.0 instead of clipping.
        float t = m - 0.8;
        float mapped = 0.8 + t / (1.0 + t / 0.2);
        c *= mapped / m;
    }
    return float4(toSrgb(saturate(c)), 1.0);
}
"#;

fn compile(entry: &str, target: &str) -> Result<ID3DBlob, String> {
    let entry = std::ffi::CString::new(entry).unwrap_or_default();
    let target = std::ffi::CString::new(target).unwrap_or_default();
    let mut blob = None;
    let mut errors = None;
    // SAFETY: the source and names outlive the call.
    unsafe {
        D3DCompile(
            TONEMAP_HLSL.as_ptr().cast(),
            TONEMAP_HLSL.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry.as_ptr().cast()),
            PCSTR(target.as_ptr().cast()),
            0,
            0,
            &mut blob,
            Some(&mut errors),
        )
    }
    .map_err(|e| hr("D3DCompile", e))?;
    blob.ok_or_else(|| "no shader".into())
}

fn blob_bytes(b: &ID3DBlob) -> &[u8] {
    // SAFETY: the blob owns this many bytes for its lifetime.
    unsafe { std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()) }
}

/// Converts an scRGB (FP16 linear) desktop to SDR BGRA, scaled to the SDR white level with a
/// soft highlight roll-off, so HDR desktops look as they do on an SDR screen.
pub(crate) struct ToneMapper {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    params: ID3D11Buffer,
    white_scale: f32,
}

impl ToneMapper {
    pub(crate) fn new(dev: &Device) -> Result<ToneMapper, String> {
        let vsb = compile("vs", "vs_4_0")?;
        let psb = compile("ps", "ps_4_0")?;
        let mut vs = None;
        let mut ps = None;
        // SAFETY: bytecode from D3DCompile.
        unsafe {
            dev.device
                .CreateVertexShader(blob_bytes(&vsb), None, Some(&mut vs))
                .map_err(|e| hr("vertex shader", e))?;
            dev.device
                .CreatePixelShader(blob_bytes(&psb), None, Some(&mut ps))
                .map_err(|e| hr("pixel shader", e))?;
        }
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: 16,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut params = None;
        // SAFETY: valid description.
        unsafe { dev.device.CreateBuffer(&desc, None, Some(&mut params)) }
            .map_err(|e| hr("constant buffer", e))?;
        Ok(ToneMapper {
            vs: vs.ok_or("vs")?,
            ps: ps.ok_or("ps")?,
            params: params.ok_or("cb")?,
            white_scale: 0.0,
        })
    }

    /// Draws `src` (any float or UNORM RGB format with SRV binding, same size) into `dst`.
    pub(crate) fn run(
        &mut self,
        dev: &Device,
        src: &ID3D11Texture2D,
        dst: &ID3D11Texture2D,
        sdr_white_nits: f32,
    ) -> Result<(), String> {
        let d = texture_desc(dst);
        let scale = 80.0 / sdr_white_nits.max(80.0);
        // SAFETY: live device objects; state is reset at the end.
        unsafe {
            if (scale - self.white_scale).abs() > f32::EPSILON {
                let data = [scale, 0.0, 0.0, 0.0];
                dev.context
                    .UpdateSubresource(&self.params, 0, None, data.as_ptr().cast(), 0, 0);
                self.white_scale = scale;
            }
            let mut srv = None;
            dev.device
                .CreateShaderResourceView(src, None, Some(&mut srv))
                .map_err(|e| hr("shader resource view", e))?;
            let mut rtv = None;
            dev.device
                .CreateRenderTargetView(dst, None, Some(&mut rtv))
                .map_err(|e| hr("render target view", e))?;
            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: d.Width as f32,
                Height: d.Height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let ctx = &dev.context;
            ctx.IASetInputLayout(None);
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.RSSetViewports(Some(&[vp]));
            ctx.OMSetRenderTargets(Some(&[rtv.clone()]), None);
            ctx.VSSetShader(&self.vs, None);
            ctx.PSSetShader(&self.ps, None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(self.params.clone())]));
            ctx.PSSetShaderResources(0, Some(&[srv.clone()]));
            ctx.Draw(3, 0);
            ctx.PSSetShaderResources(0, Some(&[None]));
            ctx.OMSetRenderTargets(Some(&[None]), None);
        }
        Ok(())
    }
}

/// Pool of shared frames on the capture device. A texture is reused once no frame refers to
/// it and its keyed mutex can be taken back.
pub(crate) struct SharedPool {
    textures: Vec<Arc<SharedTexture>>,
    size: (u32, u32),
}

impl SharedPool {
    pub(crate) fn new() -> SharedPool {
        SharedPool {
            textures: Vec::new(),
            size: (0, 0),
        }
    }

    /// A texture acquired for writing, or `None` when all are busy and the pool is full.
    pub(crate) fn take(
        &mut self,
        dev: &Device,
        width: u32,
        height: u32,
    ) -> Result<Option<Arc<SharedTexture>>, String> {
        if self.size != (width, height) {
            self.textures.clear();
            self.size = (width, height);
        }
        for t in &self.textures {
            if Arc::strong_count(t) == 1 && t.writer_acquire() {
                return Ok(Some(t.clone()));
            }
        }
        if self.textures.len() >= 4 {
            return Ok(None);
        }
        let t = Arc::new(SharedTexture::new(dev, width, height)?);
        if !t.writer_acquire() {
            return Err("new shared texture not acquirable".into());
        }
        self.textures.push(t.clone());
        Ok(Some(t))
    }
}
