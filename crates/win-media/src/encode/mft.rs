//! Media Foundation encoder sessions.
//!
//! Hardware: the asynchronous H.264/HEVC MFT of the capture adapter (found with `MFTEnum2` and
//! the adapter LUID; the same code serves NVIDIA, Intel and AMD), fed with NV12 textures made
//! by the video processor on that adapter, so frames never leave the GPU. Software: the
//! Microsoft H.264 MFT, fed with NV12 in system memory.
//!
//! Settings: CBR at the target bitrate (changeable live), low-latency mode, no B-frames, a
//! long GOP (IDRs on request), BT.709 limited-range colour signalling, profile and level
//! from the negotiated SDP.

use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VARIANT;

use super::backend::{BackendError, EncoderBackend, OpenParams, RawUnit};
use super::nv12::bgrx_to_nv12;
use super::profile::{CodecProfile, H264Profile};
use crate::capture::{Frame, Pixels};
use crate::d3d::{adapter_by_luid, read_shared, Device, SharedOpener, VideoConverter};

/// `CLSID_MSH264EncoderMFT`.
const CLSID_MS_H264_ENCODER: GUID = GUID::from_u128(0x6ca50344_051a_4ded_9779_a43305165e35);
const MF_VERSION_LITE: u32 = 0x0002_0070;
const ME_ERROR: u32 = 1;
const ME_NEED_INPUT: u32 = 601;
const ME_HAVE_OUTPUT: u32 = 602;

fn failed(step: &str) -> impl Fn(windows::core::Error) -> BackendError + '_ {
    move |e| BackendError::Failed(format!("{step}: HRESULT 0x{:08X}", e.code().0 as u32))
}

/// Joins the calling thread to the multithreaded COM apartment once, so sessions open on
/// threads their caller made (an encoder thread, a probe thread) without relying on another
/// thread keeping the apartment alive. Never undone: it ends with the thread.
fn join_com_apartment() {
    thread_local! {
        static JOINED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    JOINED.with(|joined| {
        if !joined.get() {
            // SAFETY: plain initialisation call with no reserved pointer; an apartment of
            // another kind already on this thread only makes it fail, which is ignored.
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            joined.set(true);
        }
    });
}

/// Starts Media Foundation once for the process (never shut down: sessions come and go).
pub(crate) fn mf_startup() -> Result<(), BackendError> {
    static RESULT: OnceLock<Result<(), String>> = OnceLock::new();
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: plain startup call.
        let r = unsafe { MFStartup(MF_VERSION_LITE, MFSTARTUP_LITE) }
            .map_err(|e| format!("MFStartup: {e}"));
        let _ = RESULT.set(r);
    });
    RESULT
        .get()
        .cloned()
        .unwrap_or(Err("MFStartup".into()))
        .map_err(BackendError::Unavailable)
}

fn set_u32(api: &ICodecAPI, key: &GUID, v: u32) -> bool {
    let value = VARIANT::from(v);
    // SAFETY: live interface, valid GUID and VARIANT.
    unsafe { api.SetValue(key, &value) }.is_ok()
}

fn set_bool(api: &ICodecAPI, key: &GUID, v: bool) -> bool {
    let value = VARIANT::from(v);
    // SAFETY: as above.
    unsafe { api.SetValue(key, &value) }.is_ok()
}

struct SendEvents(IMFMediaEventGenerator);
// SAFETY: asynchronous MFTs are free threaded; the generator is used by one thread at a time.
unsafe impl Send for SendEvents {}

/// Reads MFT events on a thread of its own, so waiting has a timeout and a stuck MFT only
/// strands that thread. It ends when the MFT is shut down.
fn event_thread(events: IMFMediaEventGenerator) -> Receiver<(u32, i32)> {
    let (tx, rx) = mpsc::channel();
    let ev = SendEvents(events);
    let _ = std::thread::Builder::new()
        .name("mft-events".into())
        .spawn(move || {
            let ev = ev;
            loop {
                // SAFETY: blocking wait on a live generator.
                let Ok(e) = (unsafe { ev.0.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) })
                else {
                    return;
                };
                // SAFETY: live event.
                let kind = unsafe { e.GetType() }.unwrap_or(0);
                // SAFETY: as above.
                let status = unsafe { e.GetStatus() }.map(|h| h.0).unwrap_or(0);
                if tx.send((kind, status)).is_err() {
                    return;
                }
            }
        });
    rx
}

/// Which encoder to open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flavor {
    Hardware,
    Software,
}

enum Input {
    /// NV12 textures for a hardware MFT.
    Texture {
        dev: Device,
        pool: Vec<ID3D11Texture2D>,
        next: usize,
    },
    /// NV12 in memory for the software MFT; `gpu` reads GPU frames back.
    Memory {
        gpu: Option<(Device, ID3D11Texture2D, ID3D11Texture2D)>,
        nv12: Vec<u8>,
    },
}

/// One Media Foundation encoder session.
pub(crate) struct MftEncoder {
    transform: IMFTransform,
    codec_api: Option<ICodecAPI>,
    events: Option<Receiver<(u32, i32)>>,
    _manager: Option<IMFDXGIDeviceManager>,
    in_id: u32,
    out_id: u32,
    provides_samples: bool,
    out_size: u32,
    need_input: u32,
    stalls: u32,
    name: String,
    flavor: Flavor,
    params: OpenParams,
    input: Input,
    converter: Option<VideoConverter>,
    opener: SharedOpener,
    upload: Option<ID3D11Texture2D>,
    times: VecDeque<(i64, i64)>,
    header: Option<Vec<u8>>,
    header_sent: bool,
}

// SAFETY: the session is used by one worker thread at a time; MF and D3D11 objects here are
// free threaded (MTA) and the D3D11 device is multithread protected.
unsafe impl Send for MftEncoder {}

fn friendly_name(a: &IMFActivate) -> String {
    let mut p = PWSTR::null();
    let mut len = 0u32;
    // SAFETY: out pointers; the string is freed below.
    if unsafe { a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut len) }.is_ok()
        && !p.is_null()
    {
        // SAFETY: NUL-terminated string from the activation object.
        let s = unsafe { p.to_string() }.unwrap_or_default();
        // SAFETY: allocated with CoTaskMemAlloc.
        unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
        return s;
    }
    String::new()
}

/// Hardware encoder activations for a codec on one adapter, best first.
fn hardware_activates(subtype: GUID, luid: i64) -> Result<Vec<IMFActivate>, BackendError> {
    // SAFETY: attribute store creation.
    let attrs = unsafe {
        let mut a = None;
        MFCreateAttributes(&mut a, 1).map_err(failed("MFCreateAttributes"))?;
        a.ok_or_else(|| BackendError::Failed("attributes".into()))?
    };
    let luid_bytes = luid.to_le_bytes();
    let mut raw = [0u8; 8];
    // LUID is { LowPart: u32, HighPart: i32 }.
    raw[..4].copy_from_slice(&luid_bytes[..4]);
    raw[4..].copy_from_slice(&luid_bytes[4..]);
    if luid != 0 {
        // SAFETY: blob of a LUID's size.
        unsafe { attrs.SetBlob(&MFT_ENUM_ADAPTER_LUID, &raw) }.map_err(failed("adapter LUID"))?;
    }
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: out pointers; the array is freed below.
    unsafe {
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &attrs,
            &mut list,
            &mut count,
        )
    }
    .map_err(failed("MFTEnum2"))?;
    let mut out = Vec::new();
    for i in 0..count as usize {
        // SAFETY: `count` entries; each is taken out once.
        if let Some(a) = unsafe { std::ptr::read(list.add(i)) } {
            out.push(a);
        }
    }
    if !list.is_null() {
        // SAFETY: array allocated by MFTEnum2.
        unsafe { CoTaskMemFree(Some(list as *const _)) };
    }
    Ok(out)
}

fn media_type(major_sub: GUID, p: &OpenParams) -> Result<IMFMediaType, BackendError> {
    // SAFETY: plain creation and setters on a new attribute store.
    unsafe {
        let t = MFCreateMediaType().map_err(failed("MFCreateMediaType"))?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(failed("major type"))?;
        t.SetGUID(&MF_MT_SUBTYPE, &major_sub)
            .map_err(failed("subtype"))?;
        t.SetUINT64(
            &MF_MT_FRAME_SIZE,
            (u64::from(p.width) << 32) | u64::from(p.height),
        )
        .map_err(failed("frame size"))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, (u64::from(p.fps.max(1)) << 32) | 1)
            .map_err(failed("frame rate"))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)
            .map_err(failed("aspect"))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(failed("interlace"))?;
        // BT.709 primaries, transfer and matrix, limited range: as the other hosts signal.
        let _ = t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
        let _ = t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
        let _ = t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
        let _ = t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
        Ok(t)
    }
}

/// Profile values to try in order for the negotiated profile.
fn profile_candidates(profile: CodecProfile) -> Vec<u32> {
    match profile {
        CodecProfile::Hevc { .. } => vec![1], // eAVEncH265VProfile_Main_420_8
        CodecProfile::H264 {
            profile: H264Profile::Baseline,
            ..
        } => vec![256, 66], // constrained base, base
        CodecProfile::H264 {
            profile: H264Profile::Main,
            ..
        } => vec![77],
        CodecProfile::H264 {
            profile: H264Profile::High,
            ..
        } => vec![100],
    }
}

fn level_value(profile: CodecProfile) -> u32 {
    // eAVEncH264VLevel* and eAVEncH265VLevel* equal level_idc.
    match profile {
        CodecProfile::H264 { level_idc, .. } | CodecProfile::Hevc { level_idc } => {
            u32::from(level_idc)
        }
    }
}

impl MftEncoder {
    pub(crate) fn open(flavor: Flavor, p: &OpenParams) -> Result<MftEncoder, BackendError> {
        join_com_apartment();
        mf_startup()?;
        if p.width < 2 || p.height < 2 || p.width % 2 != 0 || p.height % 2 != 0 {
            return Err(BackendError::Failed(format!(
                "odd size {}x{}",
                p.width, p.height
            )));
        }
        let subtype = if p.profile.is_hevc() {
            MFVideoFormat_HEVC
        } else {
            MFVideoFormat_H264
        };
        let (transform, name, dev) = match flavor {
            Flavor::Hardware => {
                let adapter = if p.adapter_luid != 0 {
                    adapter_by_luid(p.adapter_luid)
                } else {
                    crate::d3d::adapters().into_iter().next()
                };
                let adapter = adapter.ok_or_else(|| {
                    BackendError::Unavailable("no GPU adapter for the encoder".into())
                })?;
                let dev = Device::new(&adapter).map_err(BackendError::Unavailable)?;
                let acts = hardware_activates(subtype, dev.luid)?;
                let mut picked = None;
                let mut last = String::from("no hardware encoder for this codec on the adapter");
                for a in acts {
                    // SAFETY: live activation object.
                    match unsafe { a.ActivateObject::<IMFTransform>() } {
                        Ok(t) => {
                            picked = Some((t, friendly_name(&a)));
                            break;
                        }
                        Err(e) => last = format!("ActivateObject: {e}"),
                    }
                }
                let (t, n) = picked.ok_or(BackendError::Unavailable(last))?;
                (t, n, Some(dev))
            }
            Flavor::Software => {
                if p.profile.is_hevc() {
                    return Err(BackendError::Unavailable("no software HEVC encoder".into()));
                }
                // SAFETY: in-process COM object creation.
                let t: IMFTransform =
                    unsafe { CoCreateInstance(&CLSID_MS_H264_ENCODER, None, CLSCTX_INPROC_SERVER) }
                        .map_err(|e| {
                            BackendError::Unavailable(format!("Microsoft H.264 encoder: {e}"))
                        })?;
                (t, "Microsoft H.264 Encoder MFT".to_string(), None)
            }
        };
        let mut events = None;
        // SAFETY: live transform; attribute reads and writes.
        unsafe {
            if let Ok(attrs) = transform.GetAttributes() {
                if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    attrs
                        .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                        .map_err(failed("async unlock"))?;
                    let generator: IMFMediaEventGenerator =
                        transform.cast().map_err(failed("event generator"))?;
                    events = Some(event_thread(generator));
                }
            }
        }
        let mut manager = None;
        if let Some(dev) = &dev {
            let mut token = 0u32;
            let mut m = None;
            // SAFETY: out pointers, live device.
            unsafe {
                MFCreateDXGIDeviceManager(&mut token, &mut m)
                    .map_err(failed("MFCreateDXGIDeviceManager"))?;
                let m = m.ok_or_else(|| BackendError::Failed("device manager".into()))?;
                m.ResetDevice(&dev.device, token)
                    .map_err(failed("ResetDevice"))?;
                transform
                    .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, m.as_raw() as usize)
                    .map_err(failed("SET_D3D_MANAGER"))?;
                manager = Some(m);
            }
        }
        let (mut in_id, mut out_id) = (0u32, 0u32);
        {
            let mut i = [0u32; 1];
            let mut o = [0u32; 1];
            // SAFETY: arrays of one id each; E_NOTIMPL means ids are 0.
            if unsafe { transform.GetStreamIDs(&mut i, &mut o) }.is_ok() {
                in_id = i[0];
                out_id = o[0];
            }
        }
        let codec_api: Option<ICodecAPI> = transform.cast().ok();
        let mut enc = MftEncoder {
            transform,
            codec_api,
            events,
            _manager: manager,
            in_id,
            out_id,
            provides_samples: false,
            out_size: 0,
            need_input: 0,
            stalls: 0,
            name,
            flavor,
            params: *p,
            input: match dev {
                Some(dev) => Input::Texture {
                    dev,
                    pool: Vec::new(),
                    next: 0,
                },
                None => Input::Memory {
                    gpu: None,
                    nv12: Vec::new(),
                },
            },
            converter: None,
            opener: SharedOpener::default(),
            upload: None,
            times: VecDeque::new(),
            header: None,
            header_sent: false,
        };
        enc.configure(subtype)?;
        Ok(enc)
    }

    fn apply_rate_control(&self) {
        let Some(api) = &self.codec_api else { return };
        let p = &self.params;
        set_u32(api, &CODECAPI_AVEncCommonRateControlMode, 0); // CBR
        set_u32(api, &CODECAPI_AVEncCommonMeanBitRate, p.bitrate_bps);
        set_u32(
            api,
            &CODECAPI_AVEncCommonBufferSize,
            (p.bitrate_bps / 2).max(1),
        );
        set_bool(api, &CODECAPI_AVLowLatencyMode, true);
        set_u32(api, &CODECAPI_AVEncMPVDefaultBPictureCount, 0);
        set_u32(api, &CODECAPI_AVEncMPVGOPSize, 7200);
        set_u32(api, &CODECAPI_AVEncCommonQualityVsSpeed, 50);
    }

    fn configure(&mut self, subtype: GUID) -> Result<(), BackendError> {
        self.apply_rate_control();
        let p = self.params;
        let out = media_type(subtype, &p)?;
        // SAFETY: setters on a live media type.
        unsafe {
            out.SetUINT32(&MF_MT_AVG_BITRATE, p.bitrate_bps)
                .map_err(failed("bitrate"))?;
            let level = level_value(p.profile);
            if level != 0 {
                let _ = out.SetUINT32(&MF_MT_MPEG2_LEVEL, level);
            }
        }
        let mut set = Err(BackendError::Failed("SetOutputType".into()));
        for profile in profile_candidates(p.profile) {
            // SAFETY: live type and transform.
            unsafe {
                let _ = out.SetUINT32(&MF_MT_MPEG2_PROFILE, profile);
                set = self
                    .transform
                    .SetOutputType(self.out_id, &out, 0)
                    .map_err(failed("SetOutputType"));
            }
            if set.is_ok() {
                break;
            }
        }
        if set.is_err() && level_value(p.profile) != 0 {
            // Some encoders refuse an explicit level; let them choose.
            // SAFETY: as above.
            unsafe {
                let _ = out.DeleteItem(&MF_MT_MPEG2_LEVEL);
                set = self
                    .transform
                    .SetOutputType(self.out_id, &out, 0)
                    .map_err(failed("SetOutputType"));
            }
        }
        set?;
        let input = media_type(MFVideoFormat_NV12, &p)?;
        // SAFETY: live transform and type.
        unsafe { self.transform.SetInputType(self.in_id, &input, 0) }
            .map_err(failed("SetInputType"))?;
        // Some encoders reset codec settings when the types are set.
        self.apply_rate_control();
        self.refresh_stream_info()?;
        self.read_header();
        // SAFETY: plain messages.
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(failed("BEGIN_STREAMING"))?;
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(failed("START_OF_STREAM"))?;
        }
        Ok(())
    }

    fn refresh_stream_info(&mut self) -> Result<(), BackendError> {
        // SAFETY: live transform.
        let info = unsafe { self.transform.GetOutputStreamInfo(self.out_id) }
            .map_err(failed("GetOutputStreamInfo"))?;
        let flags = MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32
            | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32;
        self.provides_samples = info.dwFlags & flags != 0;
        self.out_size = info
            .cbSize
            .max(self.params.width * self.params.height * 3 / 2)
            .max(1 << 20);
        Ok(())
    }

    fn read_header(&mut self) {
        // SAFETY: live transform and type; the blob is copied out.
        unsafe {
            let Ok(t) = self.transform.GetOutputCurrentType(self.out_id) else {
                return;
            };
            let Ok(size) = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) else {
                return;
            };
            let mut buf = vec![0u8; size as usize];
            let mut got = 0u32;
            if t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut buf, Some(&mut got))
                .is_ok()
            {
                buf.truncate(got as usize);
                if !buf.is_empty() && self.header.as_deref() != Some(&buf[..]) {
                    self.header = Some(buf);
                    self.header_sent = false;
                }
            }
        }
    }

    /// Converts a frame to an input sample; `None` when the frame must be skipped.
    fn make_sample(&mut self, frame: &Frame) -> Result<Option<IMFSample>, BackendError> {
        let (w, h) = (self.params.width, self.params.height);
        // SAFETY: new sample.
        let sample = unsafe { MFCreateSample() }.map_err(failed("MFCreateSample"))?;
        let buffer: IMFMediaBuffer = match &mut self.input {
            Input::Texture { dev, pool, next } => {
                if pool.is_empty() {
                    for _ in 0..6 {
                        pool.push(
                            dev.texture(
                                w,
                                h,
                                DXGI_FORMAT_NV12,
                                (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                                0,
                            )
                            .map_err(BackendError::Failed)?,
                        );
                    }
                }
                let target = pool[*next % pool.len()].clone();
                *next += 1;
                let dev = dev.clone();
                if !convert_on(
                    &dev,
                    frame,
                    &target,
                    (w, h),
                    &mut self.converter,
                    &mut self.opener,
                    &mut self.upload,
                )? {
                    return Ok(None);
                }
                // SAFETY: NV12 texture on the encoder's device.
                let b =
                    unsafe { MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &target, 0, false) }
                        .map_err(failed("MFCreateDXGISurfaceBuffer"))?;
                if let Ok(b2) = b.cast::<IMF2DBuffer>() {
                    // SAFETY: live buffer.
                    if let Ok(len) = unsafe { b2.GetContiguousLength() } {
                        // SAFETY: as above.
                        let _ = unsafe { b.SetCurrentLength(len) };
                    }
                }
                b
            }
            Input::Memory { gpu, nv12 } => {
                match &frame.pixels {
                    Pixels::Cpu(c) => {
                        if !bgrx_to_nv12(
                            &c.bytes,
                            c.stride,
                            c.width as usize,
                            c.height as usize,
                            w as usize,
                            h as usize,
                            nv12,
                        ) {
                            return Err(BackendError::Failed("frame conversion".into()));
                        }
                    }
                    Pixels::Gpu { texture, .. } => {
                        let luid = texture.adapter_luid();
                        if gpu.as_ref().is_none_or(|g| g.0.luid != luid) {
                            let adapter = adapter_by_luid(luid)
                                .ok_or_else(|| BackendError::Failed("frame adapter gone".into()))?;
                            let dev = Device::new(&adapter).map_err(BackendError::Failed)?;
                            let target = dev
                                .texture(
                                    w,
                                    h,
                                    DXGI_FORMAT_NV12,
                                    D3D11_BIND_RENDER_TARGET.0 as u32,
                                    0,
                                )
                                .map_err(BackendError::Failed)?;
                            let staging = dev
                                .staging(w, h, DXGI_FORMAT_NV12)
                                .map_err(BackendError::Failed)?;
                            *gpu = Some((dev, target, staging));
                            self.converter = None;
                            self.opener = SharedOpener::default();
                        }
                        let Some((dev, target, staging)) = gpu.as_ref() else {
                            return Ok(None);
                        };
                        if !convert_on(
                            dev,
                            frame,
                            target,
                            (w, h),
                            &mut self.converter,
                            &mut self.opener,
                            &mut self.upload,
                        )? {
                            return Ok(None);
                        }
                        read_nv12(dev, target, staging, w, h, nv12)?;
                    }
                }
                let len = nv12.len() as u32;
                // SAFETY: new buffer of `len` bytes, filled while locked.
                unsafe {
                    let b = MFCreateMemoryBuffer(len).map_err(failed("MFCreateMemoryBuffer"))?;
                    let mut ptr = std::ptr::null_mut();
                    b.Lock(&mut ptr, None, None).map_err(failed("Lock"))?;
                    std::ptr::copy_nonoverlapping(nv12.as_ptr(), ptr, nv12.len());
                    let _ = b.Unlock();
                    b.SetCurrentLength(len)
                        .map_err(failed("SetCurrentLength"))?;
                    b
                }
            }
        };
        let t100 = frame.timestamp_ns / 100;
        // SAFETY: live sample and buffer.
        unsafe {
            sample.AddBuffer(&buffer).map_err(failed("AddBuffer"))?;
            sample
                .SetSampleTime(t100)
                .map_err(failed("SetSampleTime"))?;
            sample
                .SetSampleDuration(10_000_000 / i64::from(self.params.fps.max(1)))
                .map_err(failed("SetSampleDuration"))?;
        }
        self.times.push_back((t100, frame.timestamp_ns));
        if self.times.len() > 64 {
            self.times.pop_front();
        }
        Ok(Some(sample))
    }

    /// Pulls one output buffer. `Ok(false)` when the MFT needs more input.
    fn take_output(&mut self, out: &mut Vec<RawUnit>) -> Result<bool, BackendError> {
        let own = if self.provides_samples {
            None
        } else {
            // SAFETY: new sample and buffer.
            unsafe {
                let s = MFCreateSample().map_err(failed("MFCreateSample"))?;
                let b =
                    MFCreateMemoryBuffer(self.out_size).map_err(failed("MFCreateMemoryBuffer"))?;
                s.AddBuffer(&b).map_err(failed("AddBuffer"))?;
                Some(s)
            }
        };
        let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: self.out_id,
            pSample: ManuallyDrop::new(own.clone()),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        // SAFETY: one output buffer description.
        let r = unsafe { self.transform.ProcessOutput(0, &mut buffers, &mut status) };
        let [mut b] = buffers;
        // SAFETY: take ownership of what ProcessOutput left in the struct, once.
        let sample = unsafe { ManuallyDrop::take(&mut b.pSample) };
        // SAFETY: as above.
        drop(unsafe { ManuallyDrop::take(&mut b.pEvents) });
        match r {
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(false),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                // SAFETY: renegotiate the output type the encoder proposes.
                unsafe {
                    let t = self
                        .transform
                        .GetOutputAvailableType(self.out_id, 0)
                        .map_err(failed("GetOutputAvailableType"))?;
                    self.transform
                        .SetOutputType(self.out_id, &t, 0)
                        .map_err(failed("SetOutputType"))?;
                }
                self.refresh_stream_info()?;
                self.read_header();
                return Ok(true);
            }
            Err(e) => return Err(failed("ProcessOutput")(e)),
            Ok(()) => {}
        }
        let Some(sample) = sample else {
            return Ok(true);
        };
        // SAFETY: live sample; the buffer is locked only while copying.
        let (data, t100) = unsafe {
            let t100 = sample.GetSampleTime().unwrap_or(0);
            let buf = sample
                .ConvertToContiguousBuffer()
                .map_err(failed("ConvertToContiguousBuffer"))?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0u32;
            buf.Lock(&mut ptr, None, Some(&mut len))
                .map_err(failed("Lock output"))?;
            let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
            let _ = buf.Unlock();
            (data, t100)
        };
        if self.header.is_none() {
            self.read_header();
        }
        let ts = self
            .times
            .iter()
            .find(|(t, _)| *t == t100)
            .map(|(_, ns)| *ns)
            .unwrap_or(t100 * 100);
        if let (Some(h), false) = (&self.header, self.header_sent) {
            out.push(RawUnit {
                data: h.clone(),
                timestamp_ns: ts,
            });
            self.header_sent = true;
        }
        if !data.is_empty() {
            out.push(RawUnit {
                data,
                timestamp_ns: ts,
            });
        }
        Ok(true)
    }

    /// Handles queued events of an asynchronous MFT, waiting up to `wait` for the first one.
    /// Returns whether an output was taken.
    fn pump(&mut self, wait: Duration, out: &mut Vec<RawUnit>) -> Result<bool, BackendError> {
        let Some(rx) = self.events.take() else {
            return Ok(false);
        };
        let r = self.pump_with(&rx, wait, out);
        self.events = Some(rx);
        r
    }

    fn pump_with(
        &mut self,
        rx: &Receiver<(u32, i32)>,
        wait: Duration,
        out: &mut Vec<RawUnit>,
    ) -> Result<bool, BackendError> {
        let mut got = false;
        let deadline = Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let ev = match rx.recv_timeout(left) {
                Ok(ev) => ev,
                Err(RecvTimeoutError::Timeout) => return Ok(got),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(BackendError::Failed("encoder event stream ended".into()))
                }
            };
            match ev {
                (ME_NEED_INPUT, _) => self.need_input += 1,
                (ME_HAVE_OUTPUT, _) => {
                    self.take_output(out)?;
                    got = true;
                }
                (ME_ERROR, status) => {
                    return Err(BackendError::Failed(format!(
                        "encoder error event 0x{:08X}",
                        status as u32
                    )))
                }
                _ => {}
            }
            if Instant::now() >= deadline {
                // Drain what is already queued without waiting.
                while let Ok(ev) = rx.try_recv() {
                    match ev {
                        (ME_NEED_INPUT, _) => self.need_input += 1,
                        (ME_HAVE_OUTPUT, _) => {
                            self.take_output(out)?;
                            got = true;
                        }
                        (ME_ERROR, status) => {
                            return Err(BackendError::Failed(format!(
                                "encoder error event 0x{:08X}",
                                status as u32
                            )))
                        }
                        _ => {}
                    }
                }
                return Ok(got);
            }
        }
    }

    fn encode_async(
        &mut self,
        sample: IMFSample,
        force_idr: bool,
        out: &mut Vec<RawUnit>,
    ) -> Result<(), BackendError> {
        self.pump(Duration::ZERO, out)?;
        let waited = Instant::now();
        while self.need_input == 0 && waited.elapsed() < Duration::from_millis(500) {
            self.pump(Duration::from_millis(20), out)?;
        }
        if self.need_input == 0 {
            // The encoder is not taking input; drop this frame, give up after a few.
            self.stalls += 1;
            if self.stalls >= 6 {
                return Err(BackendError::Failed(
                    "encoder stopped asking for input".into(),
                ));
            }
            return Ok(());
        }
        self.stalls = 0;
        if force_idr {
            if let Some(api) = &self.codec_api {
                set_u32(api, &CODECAPI_AVEncVideoForceKeyFrame, 1);
            }
        }
        // SAFETY: live transform and sample.
        unsafe { self.transform.ProcessInput(self.in_id, &sample, 0) }
            .map_err(failed("ProcessInput"))?;
        self.need_input -= 1;
        // Low-latency encoders answer within a few milliseconds; do not wait a frame time.
        let waited = Instant::now();
        while waited.elapsed() < Duration::from_millis(100) {
            if self.pump(Duration::from_millis(5), out)? {
                break;
            }
        }
        Ok(())
    }

    fn encode_sync(
        &mut self,
        sample: IMFSample,
        force_idr: bool,
        out: &mut Vec<RawUnit>,
    ) -> Result<(), BackendError> {
        if force_idr {
            if let Some(api) = &self.codec_api {
                set_u32(api, &CODECAPI_AVEncVideoForceKeyFrame, 1);
            }
        }
        for _ in 0..2 {
            // SAFETY: live transform and sample.
            match unsafe { self.transform.ProcessInput(self.in_id, &sample, 0) } {
                Ok(()) => break,
                Err(e) if e.code() == MF_E_NOTACCEPTING => while self.take_output(out)? {},
                Err(e) => return Err(failed("ProcessInput")(e)),
            }
        }
        while self.take_output(out)? {}
        Ok(())
    }
}

/// Runs the video processor of `dev` from a frame into the NV12 `target`. `Ok(false)` when
/// the frame is not readable now (its shared texture is still busy) and should be skipped.
fn convert_on(
    dev: &Device,
    frame: &Frame,
    target: &ID3D11Texture2D,
    out_size: (u32, u32),
    converter: &mut Option<VideoConverter>,
    opener: &mut SharedOpener,
    upload: &mut Option<ID3D11Texture2D>,
) -> Result<bool, BackendError> {
    match &frame.pixels {
        Pixels::Gpu { texture, rotation } => {
            if texture.adapter_luid() != dev.luid {
                return Err(BackendError::Failed(
                    "frame comes from another adapter".into(),
                ));
            }
            let in_size = texture.size();
            if converter
                .as_ref()
                .is_none_or(|c| !c.fits(in_size, out_size))
            {
                *converter = Some(
                    VideoConverter::new(dev, in_size, out_size).map_err(BackendError::Failed)?,
                );
            }
            let Some(conv) = converter.as_mut() else {
                return Ok(false);
            };
            let opened = opener.open(dev, texture).map_err(BackendError::Failed)?;
            match read_shared(opened, texture, |tex| conv.convert(tex, target, *rotation)) {
                Ok(r) => r.map(|_| true).map_err(BackendError::Failed),
                Err(_) => Ok(false),
            }
        }
        Pixels::Cpu(c) => {
            let in_size = (c.width, c.height);
            let fits = upload.as_ref().is_some_and(|u| {
                let d = crate::d3d::texture_desc(u);
                (d.Width, d.Height) == in_size
            });
            if !fits {
                *upload = Some(
                    dev.texture(
                        c.width,
                        c.height,
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                        D3D11_BIND_RENDER_TARGET.0 as u32,
                        0,
                    )
                    .map_err(BackendError::Failed)?,
                );
            }
            let Some(up) = upload.as_ref() else {
                return Ok(false);
            };
            // SAFETY: `bytes` holds `stride * height` bytes matching the texture.
            unsafe {
                dev.context.UpdateSubresource(
                    up,
                    0,
                    None,
                    c.bytes.as_ptr().cast(),
                    c.stride as u32,
                    0,
                )
            };
            if converter
                .as_ref()
                .is_none_or(|cv| !cv.fits(in_size, out_size))
            {
                *converter = Some(
                    VideoConverter::new(dev, in_size, out_size).map_err(BackendError::Failed)?,
                );
            }
            let Some(conv) = converter.as_mut() else {
                return Ok(false);
            };
            conv.convert(up, target, 0)
                .map(|_| true)
                .map_err(BackendError::Failed)
        }
    }
}

/// Copies an NV12 texture to contiguous memory through a staging texture.
fn read_nv12(
    dev: &Device,
    target: &ID3D11Texture2D,
    staging: &ID3D11Texture2D,
    w: u32,
    h: u32,
    out: &mut Vec<u8>,
) -> Result<(), BackendError> {
    let (w, h) = (w as usize, h as usize);
    out.resize(w * h * 3 / 2, 0);
    // SAFETY: same size and format; the mapping is read within its pitch and released.
    unsafe {
        dev.context.CopyResource(staging, target);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        dev.context
            .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut m))
            .map_err(failed("Map"))?;
        let pitch = m.RowPitch as usize;
        let base = m.pData as *const u8;
        for row in 0..h * 3 / 2 {
            // The UV plane starts right after `h` rows of the Y plane in a mapped NV12 texture.
            std::ptr::copy_nonoverlapping(base.add(row * pitch), out.as_mut_ptr().add(row * w), w);
        }
        dev.context.Unmap(staging, 0);
    }
    Ok(())
}

impl EncoderBackend for MftEncoder {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn hardware(&self) -> bool {
        self.flavor == Flavor::Hardware
    }

    fn sequence_header(&self) -> Option<Vec<u8>> {
        self.header.clone()
    }

    fn encode(
        &mut self,
        frame: &Frame,
        force_idr: bool,
        out: &mut Vec<RawUnit>,
    ) -> Result<(), BackendError> {
        let Some(sample) = self.make_sample(frame)? else {
            return Ok(());
        };
        if self.events.is_some() {
            self.encode_async(sample, force_idr, out)
        } else {
            self.encode_sync(sample, force_idr, out)
        }
    }

    fn set_bitrate(&mut self, bps: u32) -> Result<(), BackendError> {
        self.params.bitrate_bps = bps;
        let Some(api) = &self.codec_api else {
            return Err(BackendError::Failed("no codec API".into()));
        };
        let ok = set_u32(api, &CODECAPI_AVEncCommonMeanBitRate, bps);
        set_u32(api, &CODECAPI_AVEncCommonBufferSize, (bps / 2).max(1));
        if ok {
            Ok(())
        } else {
            Err(BackendError::Failed(
                "the encoder refused a live bitrate change".into(),
            ))
        }
    }
}

impl Drop for MftEncoder {
    fn drop(&mut self) {
        // SAFETY: end the stream and shut the MFT down; this also ends the event thread.
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            if let Ok(s) = self.transform.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
        }
    }
}
