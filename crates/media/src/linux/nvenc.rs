//! H.264 and HEVC encoding on NVIDIA GPUs through the Video Codec SDK encode API (NVENC).
//!
//! The CUDA driver library and the encode library are loaded at run time (only in
//! [`NvLibs::load`], the one place that names files). The driver must offer encode API 12.0 or
//! newer (driver 520 or newer); this code speaks 12.0, which newer drivers keep accepting.
//! The session uses the P1 preset tuned for ultra-low latency (low latency as a fallback), CBR,
//! no B-frames, an infinite GOP with IDRs on request, and repeats SPS/PPS on every IDR.
//!
//! Frames are converted to YUV on the CPU (BT.709, video or full range) and go to the GPU as
//! NV12, or as planar 10-bit 4:4:4 for HEVC Main 4:4:4 10. NVENC would take ARGB and convert
//! it itself, but the SDK does not say with which matrix or range, and the VUI fields are only
//! written into the stream, not used for that conversion (FFmpeg found the driver's output to
//! be BT.601 limited range whatever the VUI says). Converting here makes the pixels match the
//! BT.709 colour description the stream carries, in either range.
//!
//! Pictures captured into DMA-BUFs on the NVIDIA GPU do not go through the CPU: they are
//! imported through EGL and converted by a fragment shader into a GL texture laid out like the
//! input buffer (same matrix, range, chroma siting and nearest-pixel scaling as the CPU
//! converter, see `egl.rs`), which CUDA copies into the registered input buffer on the GPU. The
//! session stays a CUDA session with the same input format, so it moves between pictures in
//! memory and in GPU memory without a new SPS, and 4:4:4 sessions take GPU pictures too. The
//! route exists only where its once-per-process probe ([`dmabuf_import_caps`]) imported test
//! buffers on the NVIDIA GPU's own EGL device.

use std::ffi::{c_int, c_void, CStr};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, OnceLock};

use super::backend::{
    BackendError, BackendKind, Capabilities, Codec, EncodedUnit, EncoderBackend, OpenParams,
};
use super::dmabuf::{self, DmaBufFrame, ImportCaps, Route};
use super::egl::{self, Converter, EglDisplay, EglLibNames, EglLibs, OutputLayout};
use super::gbm::GbmDevice;
use super::gpu::{self, AvcProfile, Library, ParameterSets};
use super::nvenc_sys::*;
use crate::pixel::PixelBuffer;

/// The NVENC backend.
pub(crate) const KIND: BackendKind = BackendKind {
    name: "NVENC",
    probe,
    open,
};

static PROBE: OnceLock<Result<Capabilities, String>> = OnceLock::new();

fn probe() -> Result<Capabilities, String> {
    gpu::cached_probe(&PROBE, "NVENC", gpu::PROBE_TIMEOUT, || {
        probe_with(&NvLibNames::host())
    })
}

fn open(params: &OpenParams) -> Result<Box<dyn EncoderBackend>, BackendError> {
    let caps = probe().map_err(BackendError::Unavailable)?;
    if !caps.allows(params.codec, params.width, params.height) {
        return Err(BackendError::Unsupported(format!(
            "NVENC cannot encode {:?} at {}x{}",
            params.codec, params.width, params.height
        )));
    }
    Ok(Box::new(NvEncoder::open_with_route(
        &NvLibNames::host(),
        params,
        host_route(),
    )?))
}

/// File names of the CUDA driver, encode, EGL and GL libraries; tests point them at stand-ins.
#[derive(Debug, Clone)]
pub(crate) struct NvLibNames {
    pub cuda: String,
    pub encode: String,
    /// EGL and OpenGL ES, for the DMA-BUF route only.
    pub gl: EglLibNames,
}

impl NvLibNames {
    /// The names the NVIDIA driver installs.
    pub(crate) fn host() -> NvLibNames {
        if cfg!(windows) {
            NvLibNames {
                cuda: "nvcuda.dll".into(),
                encode: "nvEncodeAPI64.dll".into(),
                gl: EglLibNames::host(),
            }
        } else {
            NvLibNames {
                cuda: "libcuda.so.1".into(),
                encode: "libnvidia-encode.so.1".into(),
                gl: EglLibNames::host(),
            }
        }
    }
}

/// CUDA and encode API entry points. The libraries are the last fields so they close after
/// everything else.
struct NvLibs {
    cu_init: FnCuInit,
    cu_device_get_count: FnCuDeviceGetCount,
    cu_device_get: FnCuDeviceGet,
    cu_device_get_name: Option<FnCuDeviceGetName>,
    cu_ctx_create: FnCuCtxCreate,
    cu_ctx_destroy: FnCuCtxDestroy,
    cu_ctx_push: FnCuCtxPushCurrent,
    cu_ctx_pop: FnCuCtxPopCurrent,
    cu_mem_alloc_pitch: FnCuMemAllocPitch,
    cu_mem_free: FnCuMemFree,
    cu_memcpy_2d: FnCuMemcpy2D,
    /// CUDA's OpenGL interop, when the driver has it (the DMA-BUF route needs it).
    interop: Option<Interop>,
    api: Api,
    _encode: Library,
    _cuda: Library,
}

/// The CUDA calls that read a GL texture.
#[derive(Clone, Copy)]
struct Interop {
    register: FnCuGraphicsGLRegisterImage,
    unregister: FnCuGraphicsUnregisterResource,
    map: FnCuGraphicsMapResources,
    unmap: FnCuGraphicsMapResources,
    mapped_array: FnCuGraphicsSubResourceGetMappedArray,
}

/// The encode API function table, with the entries this code calls checked present.
struct Api {
    open_session: PNVENCOPENENCODESESSIONEX,
    guid_count: PNVENCGETENCODEGUIDCOUNT,
    guids: PNVENCGETENCODEGUIDS,
    caps: PNVENCGETENCODECAPS,
    preset_config: PNVENCGETENCODEPRESETCONFIGEX,
    initialize: PNVENCINITIALIZEENCODER,
    create_bitstream: PNVENCCREATEBITSTREAMBUFFER,
    destroy_bitstream: PNVENCDESTROYBITSTREAMBUFFER,
    encode_picture: PNVENCENCODEPICTURE,
    lock_bitstream: PNVENCLOCKBITSTREAM,
    unlock_bitstream: PNVENCUNLOCKBITSTREAM,
    map_input: PNVENCMAPINPUTRESOURCE,
    unmap_input: PNVENCUNMAPINPUTRESOURCE,
    destroy_encoder: PNVENCDESTROYENCODER,
    register: PNVENCREGISTERRESOURCE,
    unregister: PNVENCUNREGISTERRESOURCE,
    reconfigure: PNVENCRECONFIGUREENCODER,
    last_error: Option<PNVENCGETLASTERROR>,
}

/// All-zero value of a C struct.
fn zeroed<T: Copy>() -> T {
    // SAFETY: only used for the repr(C) structs of nvenc_sys: integers, raw pointers, optional
    // function pointers and unions of those, for which all-zero bytes are a valid value.
    unsafe { std::mem::zeroed() }
}

/// Encode API version as the driver reports it: major in bits 4.., minor in bits 0..4.
fn api_version_text(v: u32) -> String {
    format!("{}.{}", v >> 4, v & 0xf)
}

impl NvLibs {
    fn load(names: &NvLibNames) -> Result<NvLibs, String> {
        let cuda = Library::open(&names.cuda).map_err(|e| format!("{e} (no NVIDIA driver)"))?;
        let encode = Library::open(&names.encode).map_err(|e| {
            format!("{e} (install the NVIDIA encode library, e.g. libnvidia-encode)")
        })?;
        // SAFETY: each type is the C prototype of the named CUDA driver API / encode API symbol.
        let (get_max_version, create_instance, mut libs) = unsafe {
            let get_max_version: FnNvEncodeAPIGetMaxSupportedVersion =
                encode.function("NvEncodeAPIGetMaxSupportedVersion")?;
            let create_instance: FnNvEncodeAPICreateInstance =
                encode.function("NvEncodeAPICreateInstance")?;
            let libs = NvLibs {
                cu_init: cuda.function("cuInit")?,
                cu_device_get_count: cuda.function("cuDeviceGetCount")?,
                cu_device_get: cuda.function("cuDeviceGet")?,
                cu_device_get_name: cuda.function("cuDeviceGetName").ok(),
                cu_ctx_create: cuda.function("cuCtxCreate_v2")?,
                cu_ctx_destroy: cuda.function("cuCtxDestroy_v2")?,
                cu_ctx_push: cuda.function("cuCtxPushCurrent_v2")?,
                cu_ctx_pop: cuda.function("cuCtxPopCurrent_v2")?,
                cu_mem_alloc_pitch: cuda.function("cuMemAllocPitch_v2")?,
                cu_mem_free: cuda.function("cuMemFree_v2")?,
                cu_memcpy_2d: cuda.function("cuMemcpy2D_v2")?,
                interop: (|| -> Result<Interop, String> {
                    Ok(Interop {
                        register: cuda.function("cuGraphicsGLRegisterImage")?,
                        unregister: cuda.function("cuGraphicsUnregisterResource")?,
                        map: cuda.function("cuGraphicsMapResources")?,
                        unmap: cuda.function("cuGraphicsUnmapResources")?,
                        mapped_array: cuda.function("cuGraphicsSubResourceGetMappedArray")?,
                    })
                })()
                .ok(),
                api: Api::placeholder(),
                _encode: encode,
                _cuda: cuda,
            };
            (get_max_version, create_instance, libs)
        };
        // Version negotiation: the driver must know at least the API this code speaks.
        let mut max = 0u32;
        // SAFETY: out pointer to a local.
        let st = unsafe { get_max_version(&mut max) };
        if st != NV_ENC_SUCCESS {
            return Err(format!("NvEncodeAPIGetMaxSupportedVersion failed ({st})"));
        }
        let ours = (NVENCAPI_MAJOR_VERSION << 4) | NVENCAPI_MINOR_VERSION;
        if max < ours {
            return Err(format!(
                "the NVIDIA driver offers encode API {}, this host needs {} (driver 520 or newer)",
                api_version_text(max),
                api_version_text(ours)
            ));
        }
        let mut list: NV_ENCODE_API_FUNCTION_LIST = zeroed();
        list.version = NV_ENCODE_API_FUNCTION_LIST_VER;
        // SAFETY: list is a zeroed function table with its version set.
        let st = unsafe { create_instance(&mut list) };
        if st != NV_ENC_SUCCESS {
            return Err(format!("NvEncodeAPICreateInstance failed ({st})"));
        }
        libs.api = Api::from_list(&list)?;
        Ok(libs)
    }

    fn cuda_check(&self, r: CUresult, what: &str) -> Result<(), String> {
        if r == CUDA_SUCCESS {
            Ok(())
        } else {
            Err(format!("{what} failed (CUDA error {r})"))
        }
    }
}

macro_rules! required {
    ($list:expr, $field:ident) => {
        $list
            .$field
            .ok_or(concat!("the encode API has no ", stringify!($field)))?
    };
}

impl Api {
    /// Stand-in until the real table is read; every entry refuses.
    fn placeholder() -> Api {
        unsafe extern "C" fn no_session(
            _: *mut NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS,
            _: *mut *mut c_void,
        ) -> NVENCSTATUS {
            NV_ENC_ERR_INVALID_VERSION
        }
        unsafe extern "C" fn no_count(_: *mut c_void, _: *mut u32) -> NVENCSTATUS {
            NV_ENC_ERR_INVALID_VERSION
        }
        unsafe extern "C" fn no_guids(
            _: *mut c_void,
            _: *mut GUID,
            _: u32,
            _: *mut u32,
        ) -> NVENCSTATUS {
            NV_ENC_ERR_INVALID_VERSION
        }
        unsafe extern "C" fn no_caps(
            _: *mut c_void,
            _: GUID,
            _: *mut NV_ENC_CAPS_PARAM,
            _: *mut c_int,
        ) -> NVENCSTATUS {
            NV_ENC_ERR_INVALID_VERSION
        }
        unsafe extern "C" fn no_preset(
            _: *mut c_void,
            _: GUID,
            _: GUID,
            _: i32,
            _: *mut NV_ENC_PRESET_CONFIG,
        ) -> NVENCSTATUS {
            NV_ENC_ERR_INVALID_VERSION
        }
        unsafe extern "C" fn no_init(
            _: *mut c_void,
            _: *mut NV_ENC_INITIALIZE_PARAMS,
        ) -> NVENCSTATUS {
            NV_ENC_ERR_INVALID_VERSION
        }
        unsafe extern "C" fn no_bs(
            _: *mut c_void,
            _: *mut NV_ENC_CREATE_BITSTREAM_BUFFER,
        ) -> NVENCSTATUS {
            NV_ENC_ERR_INVALID_VERSION
        }
        unsafe extern "C" fn no_ptr(_: *mut c_void, _: *mut c_void) -> NVENCSTATUS {
            NV_ENC_ERR_INVALID_VERSION
        }
        unsafe extern "C" fn no_pic(_: *mut c_void, _: *mut NV_ENC_PIC_PARAMS) -> NVENCSTATUS {
            NV_ENC_ERR_INVALID_VERSION
        }
        unsafe extern "C" fn no_lock(_: *mut c_void, _: *mut NV_ENC_LOCK_BITSTREAM) -> NVENCSTATUS {
            NV_ENC_ERR_INVALID_VERSION
        }
        unsafe extern "C" fn no_map(
            _: *mut c_void,
            _: *mut NV_ENC_MAP_INPUT_RESOURCE,
        ) -> NVENCSTATUS {
            NV_ENC_ERR_INVALID_VERSION
        }
        unsafe extern "C" fn no_enc(_: *mut c_void) -> NVENCSTATUS {
            NV_ENC_ERR_INVALID_VERSION
        }
        unsafe extern "C" fn no_reg(
            _: *mut c_void,
            _: *mut NV_ENC_REGISTER_RESOURCE,
        ) -> NVENCSTATUS {
            NV_ENC_ERR_INVALID_VERSION
        }
        unsafe extern "C" fn no_reconf(
            _: *mut c_void,
            _: *mut NV_ENC_RECONFIGURE_PARAMS,
        ) -> NVENCSTATUS {
            NV_ENC_ERR_INVALID_VERSION
        }
        Api {
            open_session: no_session,
            guid_count: no_count,
            guids: no_guids,
            caps: no_caps,
            preset_config: no_preset,
            initialize: no_init,
            create_bitstream: no_bs,
            destroy_bitstream: no_ptr,
            encode_picture: no_pic,
            lock_bitstream: no_lock,
            unlock_bitstream: no_ptr,
            map_input: no_map,
            unmap_input: no_ptr,
            destroy_encoder: no_enc,
            register: no_reg,
            unregister: no_ptr,
            reconfigure: no_reconf,
            last_error: None,
        }
    }

    fn from_list(l: &NV_ENCODE_API_FUNCTION_LIST) -> Result<Api, String> {
        Ok(Api {
            open_session: required!(l, nvEncOpenEncodeSessionEx),
            guid_count: required!(l, nvEncGetEncodeGUIDCount),
            guids: required!(l, nvEncGetEncodeGUIDs),
            caps: required!(l, nvEncGetEncodeCaps),
            preset_config: required!(l, nvEncGetEncodePresetConfigEx),
            initialize: required!(l, nvEncInitializeEncoder),
            create_bitstream: required!(l, nvEncCreateBitstreamBuffer),
            destroy_bitstream: required!(l, nvEncDestroyBitstreamBuffer),
            encode_picture: required!(l, nvEncEncodePicture),
            lock_bitstream: required!(l, nvEncLockBitstream),
            unlock_bitstream: required!(l, nvEncUnlockBitstream),
            map_input: required!(l, nvEncMapInputResource),
            unmap_input: required!(l, nvEncUnmapInputResource),
            destroy_encoder: required!(l, nvEncDestroyEncoder),
            register: required!(l, nvEncRegisterResource),
            unregister: required!(l, nvEncUnregisterResource),
            reconfigure: required!(l, nvEncReconfigureEncoder),
            last_error: l.nvEncGetLastErrorString,
        })
    }
}

/// A CUDA context with an open encode session on one GPU. Dropping it destroys the session
/// (if still open) and then the context.
struct Session {
    libs: Arc<NvLibs>,
    /// The GPU, as CUDA numbers it.
    device: CUdevice,
    context: CUcontext,
    encoder: *mut c_void,
    name: String,
}

impl Session {
    /// Creates a context on device `ordinal` and opens a session there. The context is not
    /// left current on this thread.
    fn open(libs: &Arc<NvLibs>, ordinal: c_int) -> Result<Session, String> {
        let mut device: CUdevice = 0;
        // SAFETY: out pointer to a local.
        libs.cuda_check(
            unsafe { (libs.cu_device_get)(&mut device, ordinal) },
            "cuDeviceGet",
        )?;
        let mut name = format!("GPU {ordinal}");
        if let Some(get_name) = libs.cu_device_get_name {
            let mut buf = [0 as std::ffi::c_char; 128];
            // SAFETY: buf has the length passed.
            if unsafe { get_name(buf.as_mut_ptr(), buf.len() as c_int - 1, device) } == CUDA_SUCCESS
            {
                // SAFETY: the last byte is never written, so the string is terminated.
                name = unsafe { CStr::from_ptr(buf.as_ptr()) }
                    .to_string_lossy()
                    .into_owned();
            }
        }
        let mut context: CUcontext = std::ptr::null_mut();
        // SAFETY: out pointer to a local; the device came from cuDeviceGet.
        libs.cuda_check(
            unsafe { (libs.cu_ctx_create)(&mut context, 0, device) },
            "cuCtxCreate",
        )?;
        let mut session = Session {
            libs: Arc::clone(libs),
            device,
            context,
            encoder: std::ptr::null_mut(),
            name,
        };
        // cuCtxCreate made the context current; take it off this thread again.
        let mut popped: CUcontext = std::ptr::null_mut();
        // SAFETY: the context is current on this thread.
        unsafe { (libs.cu_ctx_pop)(&mut popped) };
        let mut open: NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS = zeroed();
        open.version = NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER;
        open.deviceType = NV_ENC_DEVICE_TYPE_CUDA;
        open.device = context;
        open.apiVersion = NVENCAPI_VERSION;
        let mut encoder: *mut c_void = std::ptr::null_mut();
        // SAFETY: the params struct is complete for API 12.0; encoder is an out pointer.
        let st = unsafe { (libs.api.open_session)(&mut open, &mut encoder) };
        if st != NV_ENC_SUCCESS || encoder.is_null() {
            return Err(format!("nvEncOpenEncodeSessionEx failed ({st})"));
        }
        session.encoder = encoder;
        Ok(session)
    }

    fn supports(&self, codec: GUID) -> bool {
        let api = &self.libs.api;
        let mut count = 0u32;
        // SAFETY: open session; out pointer to a local.
        if unsafe { (api.guid_count)(self.encoder, &mut count) } != NV_ENC_SUCCESS || count == 0 {
            return false;
        }
        let mut list = vec![
            GUID {
                Data1: 0,
                Data2: 0,
                Data3: 0,
                Data4: [0; 8]
            };
            count.min(64) as usize
        ];
        let mut got = 0u32;
        // SAFETY: list has room for the size passed.
        let st =
            unsafe { (api.guids)(self.encoder, list.as_mut_ptr(), list.len() as u32, &mut got) };
        st == NV_ENC_SUCCESS && list.iter().take(got as usize).any(|g| *g == codec)
    }

    /// A size limit of the GPU for the codec; 4096 when it does not say.
    fn cap(&self, codec: GUID, which: i32) -> u32 {
        match self.query(codec, which) {
            v if v > 0 => v as u32,
            _ => 4096,
        }
    }

    /// Whether the GPU has a capability for the codec (a yes/no cap above 0).
    fn has(&self, codec: GUID, which: i32) -> bool {
        self.query(codec, which) > 0
    }

    /// The raw value of a cap; 0 when the query fails.
    fn query(&self, codec: GUID, which: i32) -> c_int {
        let mut param: NV_ENC_CAPS_PARAM = zeroed();
        param.version = NV_ENC_CAPS_PARAM_VER;
        param.capsToQuery = which;
        let mut value: c_int = 0;
        // SAFETY: open session; param and value are live.
        let st = unsafe { (self.libs.api.caps)(self.encoder, codec, &mut param, &mut value) };
        if st == NV_ENC_SUCCESS {
            value
        } else {
            0
        }
    }

    /// Whether the GPU encodes HEVC Main 4:4:4 10 (needs the 4:4:4 and the 10-bit caps).
    fn encodes_chroma444(&self) -> bool {
        let guid = NV_ENC_CODEC_HEVC_GUID;
        self.has(guid, NV_ENC_CAPS_SUPPORT_YUV444_ENCODE)
            && self.has(guid, NV_ENC_CAPS_SUPPORT_10BIT_ENCODE)
    }

    fn push(&self) -> Result<(), String> {
        // SAFETY: the context is alive.
        self.libs.cuda_check(
            unsafe { (self.libs.cu_ctx_push)(self.context) },
            "cuCtxPushCurrent",
        )
    }

    fn pop(&self) {
        let mut popped: CUcontext = std::ptr::null_mut();
        // SAFETY: called only after a successful push on this thread.
        unsafe { (self.libs.cu_ctx_pop)(&mut popped) };
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the encoder (if open) is destroyed with its context current, then the
        // context itself; both exactly once.
        unsafe {
            if !self.encoder.is_null() {
                if (self.libs.cu_ctx_push)(self.context) == CUDA_SUCCESS {
                    (self.libs.api.destroy_encoder)(self.encoder);
                    let mut popped: CUcontext = std::ptr::null_mut();
                    (self.libs.cu_ctx_pop)(&mut popped);
                } else {
                    (self.libs.api.destroy_encoder)(self.encoder);
                }
            }
            (self.libs.cu_ctx_destroy)(self.context);
        }
    }
}

fn codec_guid(codec: Codec) -> GUID {
    match codec {
        Codec::H264 => NV_ENC_CODEC_H264_GUID,
        Codec::Hevc => NV_ENC_CODEC_HEVC_GUID,
    }
}

fn device_count(libs: &NvLibs) -> Result<c_int, String> {
    // SAFETY: plain calls with out pointers to locals.
    unsafe {
        libs.cuda_check((libs.cu_init)(0), "cuInit")?;
        let mut count: c_int = 0;
        libs.cuda_check((libs.cu_device_get_count)(&mut count), "cuDeviceGetCount")?;
        if count <= 0 {
            return Err("no NVIDIA GPU".into());
        }
        Ok(count.min(16))
    }
}

/// Which codecs and sizes any NVIDIA GPU encodes.
pub(crate) fn probe_with(names: &NvLibNames) -> Result<Capabilities, String> {
    let libs = Arc::new(NvLibs::load(names).map_err(|e| format!("NVENC: {e}"))?);
    let count = device_count(&libs).map_err(|e| format!("NVENC: {e}"))?;
    let mut caps = Capabilities {
        h264: false,
        hevc: false,
        max_width: 0,
        max_height: 0,
    };
    let mut errors = Vec::new();
    for ordinal in 0..count {
        let session = match Session::open(&libs, ordinal) {
            Ok(s) => s,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        if session.push().is_err() {
            continue;
        }
        for codec in [Codec::H264, Codec::Hevc] {
            let guid = codec_guid(codec);
            if session.supports(guid) {
                match codec {
                    Codec::H264 => caps.h264 = true,
                    Codec::Hevc => caps.hevc = true,
                }
                caps.max_width = caps.max_width.max(session.cap(guid, NV_ENC_CAPS_WIDTH_MAX));
                caps.max_height = caps
                    .max_height
                    .max(session.cap(guid, NV_ENC_CAPS_HEIGHT_MAX));
            }
        }
        session.pop();
    }
    if caps.h264 || caps.hevc {
        Ok(caps)
    } else if !errors.is_empty() {
        Err(format!("NVENC: {}", errors.join("; ")))
    } else {
        Err("NVENC: no GPU can encode H.264 or HEVC".into())
    }
}

/// An open NVENC session with its input and output buffers.
pub(crate) struct NvEncoder {
    name: String,
    codec: Codec,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    /// Highest frame QP, or `None` for no cap.
    max_qp: Option<u32>,
    /// Full range (0-255, or 0-1023) pictures, signalled in the VUI.
    full_range: bool,
    /// HEVC Main 4:4:4 10 with planar 10-bit input instead of 8-bit 4:2:0 from NV12.
    chroma444: bool,
    config: Box<NV_ENC_CONFIG>,
    init: Box<NV_ENC_INITIALIZE_PARAMS>,
    input: CUdeviceptr,
    pitch: usize,
    registered: *mut c_void,
    bitstream: *mut c_void,
    /// The converted picture in the input layout, `width` (NV12) or `2 x width` (4:4:4) bytes
    /// per row, copied to the GPU in one go.
    staging: Vec<u8>,
    frame_index: u32,
    parameter_sets: ParameterSets,
    /// The DMA-BUF route of this process, when its probe passed.
    route: Option<Arc<NvRoute>>,
    /// The GL converter and the CUDA registration of its output, made at the first GPU
    /// picture.
    gpu: Option<GpuInput>,
    /// An import failed in this session: no more GPU pictures.
    import_failed: bool,
    /// The next picture encoded is an IDR (a GPU picture was skipped).
    idr_next: bool,
    /// Last: the encoder and context go after the buffers above are released in `Drop`.
    session: Session,
}

// SAFETY: the session is used by one thread at a time; every call pushes the CUDA context
// on the calling thread first, as the API requires for use from several threads.
unsafe impl Send for NvEncoder {}

impl NvEncoder {
    /// Opens a session on the first GPU that encodes the codec at the size, without the
    /// DMA-BUF route.
    #[cfg(test)]
    pub(crate) fn open(names: &NvLibNames, params: &OpenParams) -> Result<NvEncoder, BackendError> {
        Self::open_with_route(names, params, None)
    }

    /// Opens a session on the first GPU that encodes the codec at the size; DMA-BUF pictures
    /// of `route`'s GPU are taken when the session is on that GPU.
    pub(crate) fn open_with_route(
        names: &NvLibNames,
        params: &OpenParams,
        route: Option<Arc<NvRoute>>,
    ) -> Result<NvEncoder, BackendError> {
        let libs = Arc::new(
            NvLibs::load(names).map_err(|e| BackendError::Unavailable(format!("NVENC: {e}")))?,
        );
        let count =
            device_count(&libs).map_err(|e| BackendError::Unavailable(format!("NVENC: {e}")))?;
        let width = params.width & !1;
        let height = params.height & !1;
        if width < 16 || height < 16 {
            return Err(BackendError::Unsupported(format!(
                "{width}x{height} is too small"
            )));
        }
        let guid = codec_guid(params.codec);
        let mut errors = Vec::new();
        for ordinal in 0..count {
            let session = match Session::open(&libs, ordinal) {
                Ok(s) => s,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };
            let mut chroma444 = false;
            let usable = session.push().is_ok() && {
                let ok = session.supports(guid)
                    && width <= session.cap(guid, NV_ENC_CAPS_WIDTH_MAX)
                    && height <= session.cap(guid, NV_ENC_CAPS_HEIGHT_MAX);
                chroma444 = ok
                    && params.chroma444
                    && params.codec == Codec::Hevc
                    && session.encodes_chroma444();
                session.pop();
                ok
            };
            if !usable {
                errors.push(format!(
                    "{}: cannot encode {:?} at {width}x{height}",
                    session.name, params.codec
                ));
                continue;
            }
            let mut enc = NvEncoder {
                name: format!("NVENC ({})", session.name),
                codec: params.codec,
                width,
                height,
                fps: params.fps.max(1),
                bitrate: params.bitrate_bps.max(1),
                max_qp: params.max_qp,
                full_range: params.full_range,
                chroma444,
                config: Box::new(zeroed()),
                init: Box::new(zeroed()),
                input: 0,
                pitch: 0,
                registered: std::ptr::null_mut(),
                bitstream: std::ptr::null_mut(),
                staging: Vec::new(),
                frame_index: 0,
                parameter_sets: ParameterSets::default(),
                route: route.clone(),
                gpu: None,
                import_failed: false,
                idr_next: false,
                session,
            };
            if let Err(e) = enc.session.push() {
                errors.push(e);
                continue;
            }
            let result = enc.initialize(params);
            enc.session.pop();
            match result {
                Ok(()) => return Ok(enc),
                // Dropping `enc` releases whatever was created; the next GPU may work.
                Err(e) => errors.push(format!("{}: {e}", enc.name)),
            }
        }
        Err(BackendError::Failed(format!(
            "NVENC: {}",
            errors.join("; ")
        )))
    }

    fn api(&self) -> &Api {
        &self.session.libs.api
    }

    fn status(&self, st: NVENCSTATUS, what: &str) -> Result<(), String> {
        if st == NV_ENC_SUCCESS {
            return Ok(());
        }
        let detail = self
            .api()
            .last_error
            // SAFETY: the session is open; the string belongs to the library.
            .map(|f| unsafe { f(self.session.encoder) })
            .filter(|p| !p.is_null())
            // SAFETY: non-null, NUL-terminated.
            .map(|p| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
            .unwrap_or_default();
        Err(format!("{what} failed ({st}) {detail}")
            .trim_end()
            .to_string())
    }

    /// Rate control of the session: CBR at the bitrate, short VBV, no lookahead or reordering,
    /// and the QP cap when there is one.
    fn set_rate_control(&mut self) {
        let vbv = gpu::vbv_bits(self.bitrate, self.fps);
        let rc = &mut self.config.rcParams;
        rc.version = NV_ENC_RC_PARAMS_VER;
        rc.rateControlMode = NV_ENC_PARAMS_RC_CBR;
        rc.averageBitRate = self.bitrate;
        rc.maxBitRate = self.bitrate;
        rc.vbvBufferSize = vbv;
        rc.vbvInitialDelay = vbv;
        rc.multiPass = NV_ENC_MULTI_PASS_DISABLED;
        rc.lowDelayKeyFrameScale = 1;
        use NV_ENC_RC_PARAMS_bitfields0 as b;
        b::enableLookahead.set(&mut rc.bitfields0, 0);
        b::zeroReorderDelay.set(&mut rc.bitfields0, 1);
        let qp = self.max_qp.unwrap_or(0);
        rc.maxQP = NV_ENC_QP {
            qpInterP: qp,
            qpInterB: qp,
            qpIntra: qp,
        };
        b::enableMaxQP.set(&mut rc.bitfields0, u32::from(self.max_qp.is_some()));
        self.init.frameRateNum = self.fps;
        self.init.frameRateDen = 1;
    }

    /// Called with the context current.
    fn initialize(&mut self, params: &OpenParams) -> Result<(), String> {
        let api_encoder = self.session.encoder;
        let guid = codec_guid(self.codec);
        let mut preset: Box<NV_ENC_PRESET_CONFIG> = Box::new(zeroed());
        let mut chosen = None;
        for tuning in [
            NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY,
            NV_ENC_TUNING_INFO_LOW_LATENCY,
        ] {
            *preset = zeroed();
            preset.version = NV_ENC_PRESET_CONFIG_VER;
            preset.presetCfg.version = NV_ENC_CONFIG_VER;
            // SAFETY: open session; preset is a complete struct with versions set.
            let st = unsafe {
                (self.api().preset_config)(
                    api_encoder,
                    guid,
                    NV_ENC_PRESET_P1_GUID,
                    tuning,
                    &mut *preset,
                )
            };
            if st == NV_ENC_SUCCESS {
                chosen = Some(tuning);
                break;
            }
        }
        let Some(tuning) = chosen else {
            return Err("nvEncGetEncodePresetConfigEx failed for P1".into());
        };
        *self.config = preset.presetCfg;
        let c = &mut *self.config;
        c.version = NV_ENC_CONFIG_VER;
        c.gopLength = NVENC_INFINITE_GOPLENGTH;
        c.frameIntervalP = 1;
        c.frameFieldMode = NV_ENC_PARAMS_FRAME_FIELD_MODE_FRAME;
        let (avc, negotiated) = gpu::avc_profile(params.profile);
        let fps = self.fps;
        match self.codec {
            Codec::H264 => {
                c.profileGUID = match avc {
                    AvcProfile::ConstrainedBaseline => NV_ENC_H264_PROFILE_BASELINE_GUID,
                    AvcProfile::Main => NV_ENC_H264_PROFILE_MAIN_GUID,
                    AvcProfile::High => NV_ENC_H264_PROFILE_HIGH_GUID,
                };
                // SAFETY: the H.264 member is the active one for an H.264 session.
                let h = unsafe { &mut c.encodeCodecConfig.h264Config };
                h.level = u32::from(gpu::avc_level_idc(self.width, self.height, fps, negotiated));
                h.idrPeriod = NVENC_INFINITE_GOPLENGTH;
                h.chromaFormatIDC = 1;
                h.maxNumRefFrames = 1;
                h.sliceMode = 0;
                h.sliceModeData = 0;
                h.entropyCodingMode = if avc == AvcProfile::ConstrainedBaseline {
                    NV_ENC_H264_ENTROPY_CODING_MODE_CAVLC
                } else {
                    NV_ENC_H264_ENTROPY_CODING_MODE_CABAC
                };
                if avc != AvcProfile::High {
                    h.adaptiveTransformMode = NV_ENC_H264_ADAPTIVE_TRANSFORM_DISABLE;
                }
                use NV_ENC_CONFIG_H264_bitfields0 as b;
                b::repeatSPSPPS.set(&mut h.bitfields0, 1);
                b::disableSPSPPS.set(&mut h.bitfields0, 0);
                colour_vui(&mut h.h264VUIParameters, self.full_range);
                h.h264VUIParameters.bitstreamRestrictionFlag = 1;
            }
            Codec::Hevc => {
                c.profileGUID = if self.chroma444 {
                    NV_ENC_HEVC_PROFILE_FREXT_GUID
                } else {
                    NV_ENC_HEVC_PROFILE_MAIN_GUID
                };
                // SAFETY: the HEVC member is the active one for an HEVC session.
                let h = unsafe { &mut c.encodeCodecConfig.hevcConfig };
                h.level = u32::from(gpu::hevc_level_idc(self.width, self.height, fps));
                h.tier = 0;
                h.idrPeriod = NVENC_INFINITE_GOPLENGTH;
                h.maxNumRefFramesInDPB = 1;
                h.sliceMode = 0;
                h.sliceModeData = 0;
                use NV_ENC_CONFIG_HEVC_bitfields0 as b;
                b::repeatSPSPPS.set(&mut h.bitfields0, 1);
                b::disableSPSPPS.set(&mut h.bitfields0, 0);
                // Main 4:4:4 10: 4:4:4 chroma, 10-bit samples (as macOS encodes it).
                let (chroma, depth) = if self.chroma444 { (3, 2) } else { (1, 0) };
                b::chromaFormatIDC.set(&mut h.bitfields0, chroma);
                b::pixelBitDepthMinus8.set(&mut h.bitfields0, depth);
                colour_vui(&mut h.hevcVUIParameters, self.full_range);
            }
        }
        let format = self.buffer_format();
        let i = &mut *self.init;
        i.version = NV_ENC_INITIALIZE_PARAMS_VER;
        i.encodeGUID = guid;
        i.presetGUID = NV_ENC_PRESET_P1_GUID;
        i.tuningInfo = tuning;
        i.encodeWidth = self.width;
        i.encodeHeight = self.height;
        i.darWidth = self.width;
        i.darHeight = self.height;
        i.maxEncodeWidth = self.width;
        i.maxEncodeHeight = self.height;
        i.enableEncodeAsync = 0;
        i.enablePTD = 1;
        i.bufferFormat = format as i32;
        self.set_rate_control();
        self.init.encodeConfig = &mut *self.config;
        // SAFETY: init points at the boxed config, which lives as long as the encoder.
        let st = unsafe { (self.api().initialize)(api_encoder, &mut *self.init) };
        self.status(st, "nvEncInitializeEncoder")?;

        let libs = Arc::clone(&self.session.libs);
        let (row_bytes, rows) = self.input_rows();
        let mut pitch = 0usize;
        // SAFETY: out pointers to fields; the context is current.
        let r =
            unsafe { (libs.cu_mem_alloc_pitch)(&mut self.input, &mut pitch, row_bytes, rows, 16) };
        libs.cuda_check(r, "cuMemAllocPitch")?;
        self.pitch = pitch;

        let mut reg: Box<NV_ENC_REGISTER_RESOURCE> = Box::new(zeroed());
        reg.version = NV_ENC_REGISTER_RESOURCE_VER;
        reg.resourceType = NV_ENC_INPUT_RESOURCE_TYPE_CUDADEVICEPTR;
        reg.width = self.width;
        reg.height = self.height;
        reg.pitch = pitch as u32;
        reg.resourceToRegister = self.input as usize as *mut c_void;
        reg.bufferFormat = self.buffer_format() as i32;
        reg.bufferUsage = NV_ENC_INPUT_IMAGE;
        // SAFETY: open session; reg is complete.
        let st = unsafe { (self.api().register)(api_encoder, &mut *reg) };
        self.status(st, "nvEncRegisterResource")?;
        self.registered = reg.registeredResource;

        let mut bs: Box<NV_ENC_CREATE_BITSTREAM_BUFFER> = Box::new(zeroed());
        bs.version = NV_ENC_CREATE_BITSTREAM_BUFFER_VER;
        // SAFETY: open session; bs is complete.
        let st = unsafe { (self.api().create_bitstream)(api_encoder, &mut *bs) };
        self.status(st, "nvEncCreateBitstreamBuffer")?;
        if bs.bitstreamBuffer.is_null() {
            return Err("nvEncCreateBitstreamBuffer gave no buffer".into());
        }
        self.bitstream = bs.bitstreamBuffer;
        Ok(())
    }

    /// Called with the context current. `Ok(false)` when the picture was skipped (a GPU
    /// picture that could neither be imported nor read back).
    fn encode_frame(
        &mut self,
        frame: &PixelBuffer,
        force_idr: bool,
        out: &mut EncodedUnit,
    ) -> Result<bool, String> {
        let mut force_idr = force_idr || self.idr_next;
        let read_back;
        let mut frame = frame;
        let mut uploaded = false;
        if let Some(gpu) = frame.dmabuf() {
            let gpu = Arc::clone(gpu);
            match self.upload_dmabuf(frame, &gpu) {
                Ok(()) => uploaded = true,
                Err(failure) => {
                    // Back to memory; the picture starts over from a key frame.
                    self.import_failed(&gpu, failure);
                    force_idr = true;
                    match frame.to_memory() {
                        Some(memory) => {
                            read_back = memory;
                            frame = &read_back;
                        }
                        None => {
                            self.idr_next = true;
                            return Ok(false);
                        }
                    }
                }
            }
        }
        if !uploaded {
            self.upload_cpu(frame)?;
        }

        let encoder = self.session.encoder;
        let mut map: Box<NV_ENC_MAP_INPUT_RESOURCE> = Box::new(zeroed());
        map.version = NV_ENC_MAP_INPUT_RESOURCE_VER;
        map.registeredResource = self.registered;
        // SAFETY: open session; map is complete.
        let st = unsafe { (self.api().map_input)(encoder, &mut *map) };
        self.status(st, "nvEncMapInputResource")?;
        let mapped = map.mappedResource;
        let result = self.encode_mapped(mapped, map.mappedBufferFmt, force_idr, out);
        // SAFETY: mapped above, unmapped once.
        let st = unsafe { (self.api().unmap_input)(encoder, mapped) };
        let produced = result?;
        self.status(st, "nvEncUnmapInputResource")?;
        if produced {
            self.idr_next = false;
        }
        Ok(produced)
    }

    /// Converts a picture in memory on the CPU and copies it into the input buffer. Called
    /// with the context current.
    fn upload_cpu(&mut self, frame: &PixelBuffer) -> Result<(), String> {
        let libs = Arc::clone(&self.session.libs);
        let (w, h) = (self.width as usize, self.height as usize);
        // Converted (and scaled to the session size) into the input layout, then copied over.
        let (row_bytes, rows) = self.input_rows();
        self.staging.resize(row_bytes * rows, 0);
        if self.chroma444 {
            let full = self.full_range;
            gpu::bgrx_to_yuv444_10(frame, w, h, w, h, &mut self.staging, row_bytes, h, full)?;
        } else {
            let (luma, chroma) = self.staging.split_at_mut(w * h);
            gpu::bgrx_to_nv12(frame, w, h, w, h, luma, w, chroma, w, self.full_range)?;
        }
        let mut copy: CUDA_MEMCPY2D = zeroed();
        copy.srcMemoryType = CU_MEMORYTYPE_HOST;
        copy.srcHost = self.staging.as_ptr() as *const c_void;
        copy.srcPitch = row_bytes;
        copy.dstMemoryType = CU_MEMORYTYPE_DEVICE;
        copy.dstDevice = self.input;
        copy.dstPitch = self.pitch;
        copy.WidthInBytes = row_bytes;
        copy.Height = rows;
        // SAFETY: the staging buffer holds `rows` rows of `row_bytes`; the destination was
        // allocated for as many rows of at least that width, `pitch` apart. The planes follow
        // each other every `height` rows in both, which is where the encoder reads them.
        libs.cuda_check(unsafe { (libs.cu_memcpy_2d)(&copy) }, "cuMemcpy2D")
    }

    /// The layout the shader writes: the session's input format.
    fn output_layout(&self) -> OutputLayout {
        if self.chroma444 {
            OutputLayout::Yuv444P10
        } else {
            OutputLayout::Nv12
        }
    }

    /// Imports a DMA-BUF picture and has the GPU convert and scale it into the input buffer.
    /// Called with the context current.
    fn upload_dmabuf(
        &mut self,
        frame: &PixelBuffer,
        gpu: &DmaBufFrame,
    ) -> Result<(), ImportFailure> {
        if !self.takes_gpu_picture(frame) {
            return Err(ImportFailure::NotTaken);
        }
        if self.gpu.is_none() {
            let route = self.route.as_ref().ok_or(ImportFailure::NotTaken)?;
            let input = GpuInput::new(
                &route.display,
                &self.session.libs,
                self.output_layout(),
                self.width,
                self.height,
                self.full_range,
            )
            .map_err(ImportFailure::Other)?;
            self.gpu = Some(input);
        }
        let (row_bytes, rows) = self.input_rows();
        let (input, pitch) = (self.input, self.pitch);
        let gpu_input = self.gpu.as_mut().ok_or(ImportFailure::NotTaken)?;
        gpu_input.upload(gpu, input, pitch, row_bytes, rows)
    }

    /// A DMA-BUF picture could not be encoded from the GPU: its layout (or the route as a
    /// whole) is not offered again and the stream goes back to shared memory. Called with the
    /// context current (the converter's CUDA registration is released here).
    fn import_failed(&mut self, gpu: &DmaBufFrame, failure: ImportFailure) {
        let why = match failure {
            ImportFailure::NotTaken => {
                gpu.route
                    .refuse(&format!("{} cannot import this picture", self.name));
                return;
            }
            ImportFailure::Layout(why) => {
                dmabuf::forbid_layout(gpu.fourcc, gpu.modifier);
                format!(
                    "{} cannot import {:08x} with modifier {:#x}: {why}",
                    self.name, gpu.fourcc, gpu.modifier
                )
            }
            ImportFailure::Other(why) => {
                let why = format!("{}: {why}", self.name);
                dmabuf::forbid_all(&why);
                why
            }
        };
        gpu.route.refuse(&why);
        self.import_failed = true;
        self.gpu = None;
    }

    fn encode_mapped(
        &mut self,
        mapped: *mut c_void,
        format: i32,
        force_idr: bool,
        out: &mut EncodedUnit,
    ) -> Result<bool, String> {
        let encoder = self.session.encoder;
        let mut pic: Box<NV_ENC_PIC_PARAMS> = Box::new(zeroed());
        pic.version = NV_ENC_PIC_PARAMS_VER;
        pic.inputWidth = self.width;
        pic.inputHeight = self.height;
        pic.inputPitch = self.pitch as u32;
        pic.inputBuffer = mapped;
        pic.outputBitstream = self.bitstream;
        pic.bufferFmt = format;
        pic.pictureStruct = NV_ENC_PIC_STRUCT_FRAME;
        pic.frameIdx = self.frame_index;
        pic.inputTimeStamp = u64::from(self.frame_index);
        if force_idr || self.frame_index == 0 {
            pic.encodePicFlags = NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS;
        }
        self.frame_index = self.frame_index.wrapping_add(1);
        // SAFETY: open session; pic is complete and its buffers are live.
        let st = unsafe { (self.api().encode_picture)(encoder, &mut *pic) };
        if st == NV_ENC_ERR_NEED_MORE_INPUT {
            return Ok(false);
        }
        self.status(st, "nvEncEncodePicture")?;

        let mut lock: Box<NV_ENC_LOCK_BITSTREAM> = Box::new(zeroed());
        lock.version = NV_ENC_LOCK_BITSTREAM_VER;
        lock.outputBitstream = self.bitstream;
        // SAFETY: open session; the encode was synchronous so the buffer is ready.
        let st = unsafe { (self.api().lock_bitstream)(encoder, &mut *lock) };
        self.status(st, "nvEncLockBitstream")?;
        out.data.clear();
        if !lock.bitstreamBufferPtr.is_null() {
            // SAFETY: a locked bitstream holds bitstreamSizeInBytes bytes until unlocked.
            out.data.extend_from_slice(unsafe {
                std::slice::from_raw_parts(
                    lock.bitstreamBufferPtr as *const u8,
                    lock.bitstreamSizeInBytes as usize,
                )
            });
        }
        out.key_frame = lock.pictureType == NV_ENC_PIC_TYPE_IDR;
        // SAFETY: locked above, unlocked once.
        let st = unsafe { (self.api().unlock_bitstream)(encoder, self.bitstream) };
        self.status(st, "nvEncUnlockBitstream")?;
        if out.data.is_empty() {
            return Err("the encoder returned an empty picture".into());
        }
        if out.key_frame {
            self.parameter_sets
                .complete_key_frame(self.codec, &mut out.data)?;
        }
        Ok(true)
    }

    /// The input buffer format: NV12, or planar 10-bit 4:4:4.
    fn buffer_format(&self) -> u32 {
        if self.chroma444 {
            NV_ENC_BUFFER_FORMAT_YUV444_10BIT
        } else {
            NV_ENC_BUFFER_FORMAT_NV12
        }
    }

    /// Bytes per row and rows of the input buffer: NV12 is the luma rows then half as many
    /// interleaved chroma rows; 4:4:4 10-bit is three planes of 16-bit samples.
    fn input_rows(&self) -> (usize, usize) {
        let (w, h) = (self.width as usize, self.height as usize);
        if self.chroma444 {
            (w * 2, h * 3)
        } else {
            (w, h * 3 / 2)
        }
    }

    /// Applies the rate and bitrate in place (no IDR, no reset).
    fn reconfigure(&mut self) -> Result<(), String> {
        self.set_rate_control();
        self.init.encodeConfig = &mut *self.config;
        let mut re: Box<NV_ENC_RECONFIGURE_PARAMS> = Box::new(zeroed());
        re.version = NV_ENC_RECONFIGURE_PARAMS_VER;
        re.reInitEncodeParams = *self.init;
        // resetEncoder and forceIDR stay 0.
        self.session.push()?;
        // SAFETY: open session; re points at the boxed config.
        let st = unsafe { (self.api().reconfigure)(self.session.encoder, &mut *re) };
        self.session.pop();
        self.status(st, "nvEncReconfigureEncoder")
    }
}

/// BT.709 colour description and the range, written into the stream's VUI: what the input
/// conversion produced.
fn colour_vui(v: &mut NV_ENC_CONFIG_H264_VUI_PARAMETERS, full_range: bool) {
    v.videoSignalTypePresentFlag = 1;
    v.videoFormat = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
    v.videoFullRangeFlag = u32::from(full_range);
    v.colourDescriptionPresentFlag = 1;
    v.colourPrimaries = NV_ENC_VUI_COLOR_PRIMARIES_BT709;
    v.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
    v.colourMatrix = NV_ENC_VUI_MATRIX_COEFFS_BT709;
}

impl EncoderBackend for NvEncoder {
    fn name(&self) -> &str {
        &self.name
    }

    fn codec(&self) -> Codec {
        self.codec
    }

    fn encode(
        &mut self,
        frame: &PixelBuffer,
        force_idr: bool,
        out: &mut EncodedUnit,
    ) -> Result<bool, BackendError> {
        if frame.width() == 0 || frame.height() == 0 {
            return Err(BackendError::Failed("empty frame".into()));
        }
        self.session.push().map_err(BackendError::Failed)?;
        let result = self.encode_frame(frame, force_idr, out);
        self.session.pop();
        result.map_err(|e| BackendError::Failed(format!("{}: {e}", self.name)))
    }

    fn set_bitrate(&mut self, bps: u32) -> Result<(), BackendError> {
        if bps == 0 || bps == self.bitrate {
            return Ok(());
        }
        let old = self.bitrate;
        self.bitrate = bps;
        self.reconfigure().map_err(|e| {
            self.bitrate = old;
            BackendError::Failed(format!("{}: {e}", self.name))
        })
    }

    fn set_fps(&mut self, fps: u32) -> Result<(), BackendError> {
        if fps == 0 || fps == self.fps {
            return Ok(());
        }
        let old = self.fps;
        self.fps = fps;
        self.reconfigure().map_err(|e| {
            self.fps = old;
            BackendError::Failed(format!("{}: {e}", self.name))
        })
    }

    fn set_max_qp(&mut self, qp: Option<u32>) -> Result<(), BackendError> {
        if qp == self.max_qp {
            return Ok(());
        }
        let old = self.max_qp;
        self.max_qp = qp;
        self.reconfigure().map_err(|e| {
            self.max_qp = old;
            BackendError::Failed(format!("{}: {e}", self.name))
        })
    }

    fn full_range(&self) -> bool {
        self.full_range
    }

    fn chroma444(&self) -> bool {
        self.chroma444
    }

    fn takes_gpu_picture(&self, frame: &PixelBuffer) -> bool {
        let (Some(gpu), Some(route)) = (frame.dmabuf(), self.route.as_ref()) else {
            return false;
        };
        let on_this_gpu = match gpu.device {
            Some(theirs) => dmabuf::same_gpu(theirs, route.drm_device),
            None => route.only_gpu,
        };
        !self.import_failed
            && self.session.device == route.cuda_device
            && self.session.libs.interop.is_some()
            && dmabuf::rgb_swapped(gpu.fourcc).is_some()
            && dmabuf::layout_allowed(gpu.fourcc, gpu.modifier)
            && on_this_gpu
    }
}

impl Drop for NvEncoder {
    fn drop(&mut self) {
        let libs = Arc::clone(&self.session.libs);
        let encoder = self.session.encoder;
        let pushed = self.session.push().is_ok();
        // The CUDA registration of the GL texture goes first, with the context current; then
        // the GL objects with their own context.
        drop(self.gpu.take());
        // SAFETY: each object is released once, in the order the API asks: input resource
        // unregistered, bitstream buffer destroyed, session destroyed, then device memory freed;
        // the context goes when `session` drops.
        unsafe {
            if !encoder.is_null() {
                if !self.registered.is_null() {
                    (libs.api.unregister)(encoder, self.registered);
                }
                if !self.bitstream.is_null() {
                    (libs.api.destroy_bitstream)(encoder, self.bitstream);
                }
                (libs.api.destroy_encoder)(encoder);
                self.session.encoder = std::ptr::null_mut();
            }
            if self.input != 0 {
                (libs.cu_mem_free)(self.input);
            }
        }
        if pushed {
            self.session.pop();
        }
    }
}

/// Why a DMA-BUF picture was not encoded from the GPU.
enum ImportFailure {
    /// This session does not take the picture (another GPU, a layout that failed before).
    NotTaken,
    /// The driver could not import or convert this layout.
    Layout(String),
    /// Something that does not depend on the layout.
    Other(String),
}

/// The GL converter of a session and its output texture registered with CUDA. Made, used and
/// dropped with the session's CUDA context current.
struct GpuInput {
    /// Field order: the registration is released (in `Drop`) before the converter goes.
    resource: CUgraphicsResource,
    interop: Interop,
    libs: Arc<NvLibs>,
    converter: Converter,
}

impl GpuInput {
    /// A converter writing `width` x `height` pictures in `layout`, its output registered for
    /// CUDA to read.
    fn new(
        display: &Arc<EglDisplay>,
        libs: &Arc<NvLibs>,
        layout: OutputLayout,
        width: u32,
        height: u32,
        full_range: bool,
    ) -> Result<GpuInput, String> {
        let interop = libs
            .interop
            .ok_or("the CUDA driver has no OpenGL interop")?;
        let converter = Converter::new(display, layout, width, height, full_range)?;
        let current = converter.current()?;
        let mut resource: CUgraphicsResource = std::ptr::null_mut();
        // SAFETY: the GL context that made the texture is current, and the CUDA context is;
        // resource is an out pointer.
        let r = unsafe {
            (interop.register)(
                &mut resource,
                converter.output_texture(),
                egl::GL_TEXTURE_2D,
                CU_GRAPHICS_REGISTER_FLAGS_READ_ONLY,
            )
        };
        drop(current);
        libs.cuda_check(r, "cuGraphicsGLRegisterImage")?;
        Ok(GpuInput {
            resource,
            interop,
            libs: Arc::clone(libs),
            converter,
        })
    }

    /// Converts a DMA-BUF picture into the output texture and copies the texture's `rows`
    /// rows of `row_bytes` into `dst` (`pitch` bytes apart) on the GPU.
    fn upload(
        &mut self,
        frame: &DmaBufFrame,
        dst: CUdeviceptr,
        pitch: usize,
        row_bytes: usize,
        rows: usize,
    ) -> Result<(), ImportFailure> {
        let _current = self.converter.current().map_err(ImportFailure::Other)?;
        self.converter
            .convert(frame)
            .map_err(ImportFailure::Layout)?;
        let (libs, interop) = (&self.libs, self.interop);
        // SAFETY: a registered resource, mapped once and unmapped below; mapping waits for the
        // GL work queued above.
        let r = unsafe { (interop.map)(1, &mut self.resource, std::ptr::null_mut()) };
        libs.cuda_check(r, "cuGraphicsMapResources")
            .map_err(ImportFailure::Other)?;
        let copied = (|| {
            let mut array: CUarray = std::ptr::null_mut();
            // SAFETY: a mapped resource; array is an out pointer.
            let r = unsafe { (interop.mapped_array)(&mut array, self.resource, 0, 0) };
            libs.cuda_check(r, "cuGraphicsSubResourceGetMappedArray")?;
            let mut copy: CUDA_MEMCPY2D = zeroed();
            copy.srcMemoryType = CU_MEMORYTYPE_ARRAY;
            copy.srcArray = array;
            copy.dstMemoryType = CU_MEMORYTYPE_DEVICE;
            copy.dstDevice = dst;
            copy.dstPitch = pitch;
            copy.WidthInBytes = row_bytes;
            copy.Height = rows;
            // SAFETY: the array is the texture, `row_bytes` x `rows` bytes (the converter made
            // it for the session's layout); the destination is the input buffer, allocated for
            // as many rows of at least that width, `pitch` apart.
            libs.cuda_check(unsafe { (libs.cu_memcpy_2d)(&copy) }, "cuMemcpy2D(array)")
        })();
        // SAFETY: mapped above, unmapped once.
        let r = unsafe { (interop.unmap)(1, &mut self.resource, std::ptr::null_mut()) };
        copied.map_err(ImportFailure::Other)?;
        libs.cuda_check(r, "cuGraphicsUnmapResources")
            .map_err(ImportFailure::Other)
    }
}

impl Drop for GpuInput {
    fn drop(&mut self) {
        let current = self.converter.current();
        // SAFETY: registered in `new`, not mapped (every upload unmaps), unregistered once,
        // with the CUDA context current (the owner's contract) and the GL context when that
        // worked.
        unsafe { (self.interop.unregister)(self.resource) };
        drop(current);
    }
}

/// The DMA-BUF route of this process: the NVIDIA GPU's EGL display, the GPU as CUDA and DRM
/// number it, and the layouts that imported in the probe.
pub(crate) struct NvRoute {
    display: Arc<EglDisplay>,
    cuda_device: CUdevice,
    drm_device: u64,
    only_gpu: bool,
    caps: ImportCaps,
}

/// Size of the test pictures the probe imports.
const PROBE_SIZE: u32 = 64;

/// [`dmabuf_import_caps`] with these libraries: the first NVIDIA GPU EGL lists (by its CUDA
/// device) that NVENC encodes on, has a DRM node, and imports and converts a test buffer that
/// GBM (`gbm_library`) allocated on that node in at least one layout; every layout is tried.
/// `only_gpu`: the GPU is the machine's only render node.
pub(crate) fn probe_route(
    names: &NvLibNames,
    gbm_library: &str,
    only_gpu: bool,
) -> Result<NvRoute, String> {
    let libs = Arc::new(NvLibs::load(names)?);
    if libs.interop.is_none() {
        return Err("the CUDA driver has no OpenGL interop".into());
    }
    let count = device_count(&libs)?;
    let egl = EglLibs::load(&names.gl)?;
    let devices = egl.devices()?;
    let mut errors = Vec::new();
    for device in &devices {
        let (Some(cuda), Some(node)) = (device.cuda, device.node.clone()) else {
            continue;
        };
        match probe_device(
            &libs,
            count,
            &egl,
            device,
            cuda,
            node,
            gbm_library,
            only_gpu,
        ) {
            Ok(route) => return Ok(route),
            Err(e) => errors.push(e),
        }
    }
    if errors.is_empty() {
        Err("EGL lists no NVIDIA GPU with a DRM node (EGL_NV_device_cuda)".into())
    } else {
        Err(errors.join("; "))
    }
}

#[allow(clippy::too_many_arguments)]
fn probe_device(
    libs: &Arc<NvLibs>,
    count: c_int,
    egl: &Arc<EglLibs>,
    device: &egl::EglDevice,
    cuda: CUdevice,
    node: PathBuf,
    gbm_library: &str,
    only_gpu: bool,
) -> Result<NvRoute, String> {
    let at = node.display().to_string();
    let ordinal = (0..count)
        .find(|&o| {
            let mut d: CUdevice = -1;
            // SAFETY: out pointer to a local.
            unsafe { (libs.cu_device_get)(&mut d, o) == CUDA_SUCCESS && d == cuda }
        })
        .ok_or_else(|| format!("{at}: CUDA has no device {cuda}"))?;
    let session = Session::open(libs, ordinal).map_err(|e| format!("{at}: {e}"))?;
    let display = EglDisplay::open(egl, device).map_err(|e| format!("{at}: {e}"))?;
    let offered = display.dmabuf_layouts();
    if offered.is_empty() {
        return Err(format!("{at}: EGL imports no 32-bit RGB DMA-BUF layout"));
    }
    let gbm = GbmDevice::open_with(gbm_library, &node).map_err(|e| format!("{at}: {e}"))?;
    session.push().map_err(|e| format!("{at}: {e}"))?;
    let tested = test_layouts(libs, &display, &gbm, &offered);
    session.pop();
    let formats = tested.map_err(|e| format!("{at}: {e}"))?;
    if formats.is_empty() {
        return Err(format!(
            "{at}: no DMA-BUF layout EGL offered imported and converted"
        ));
    }
    let drm_device =
        dmabuf::device_of(&node).ok_or_else(|| format!("{at} has no device number"))?;
    let list: Vec<String> = formats
        .iter()
        .map(|(f, mods)| {
            let mods: Vec<String> = mods.iter().map(|m| format!("{m:#x}")).collect();
            let name = String::from_utf8_lossy(&f.to_le_bytes()).into_owned();
            format!("{name} [{}]", mods.join(", "))
        })
        .collect();
    eprintln!(
        "NVENC ({}) imports DMA-BUF pictures on {at} through EGL: {}",
        session.name,
        list.join(", ")
    );
    Ok(NvRoute {
        display,
        cuda_device: cuda,
        drm_device,
        only_gpu,
        caps: ImportCaps {
            node,
            device: drm_device,
            formats,
            only_gpu,
        },
    })
}

/// The offered layouts a test picture imports in, is converted from and copied out of; with
/// the session's context current.
fn test_layouts(
    libs: &Arc<NvLibs>,
    display: &Arc<EglDisplay>,
    gbm: &Arc<GbmDevice>,
    offered: &[(u32, Vec<u64>)],
) -> Result<Vec<(u32, Vec<u64>)>, String> {
    let layout = OutputLayout::Nv12;
    let (row_bytes, rows) = layout.texture_size(PROBE_SIZE, PROBE_SIZE);
    let (row_bytes, rows) = (row_bytes as usize, rows as usize);
    let mut target: CUdeviceptr = 0;
    let mut pitch = 0usize;
    // SAFETY: out pointers to locals; the session's context is current.
    let r = unsafe { (libs.cu_mem_alloc_pitch)(&mut target, &mut pitch, row_bytes, rows, 16) };
    libs.cuda_check(r, "cuMemAllocPitch")?;
    let result =
        GpuInput::new(display, libs, layout, PROBE_SIZE, PROBE_SIZE, false).map(|mut input| {
            let mut formats = Vec::new();
            for (fourcc, modifiers) in offered {
                let mods: Vec<u64> = modifiers
                    .iter()
                    .copied()
                    .filter(|&m| {
                        let Ok(buffer) = gbm.allocate(PROBE_SIZE, PROBE_SIZE, *fourcc, &[m]) else {
                            return false;
                        };
                        let Ok(planes) = buffer.export() else {
                            return false;
                        };
                        if buffer.modifier != m {
                            return false;
                        }
                        let frame = DmaBufFrame {
                            width: PROBE_SIZE,
                            height: PROBE_SIZE,
                            fourcc: *fourcc,
                            modifier: m,
                            planes,
                            device: None,
                            route: Route::new(),
                            hold: None,
                        };
                        let ok = input.upload(&frame, target, pitch, row_bytes, rows).is_ok();
                        // The next buffer may get this one's inode: nothing is kept.
                        if let Ok(_current) = input.converter.current() {
                            input.converter.forget_images();
                        }
                        ok
                    })
                    .collect();
                if !mods.is_empty() {
                    formats.push((*fourcc, mods));
                }
            }
            formats
        });
    // SAFETY: allocated above, freed once; the GPU input that copied into it is gone.
    unsafe { (libs.cu_mem_free)(target) };
    result
}

/// The route the host's probe found, once [`dmabuf_import_caps`] ran.
static HOST_ROUTE: OnceLock<Result<Arc<NvRoute>, String>> = OnceLock::new();

/// The host's DMA-BUF route, if the probe ran (the capture asks before its first picture) and
/// passed.
fn host_route() -> Option<Arc<NvRoute>> {
    HOST_ROUTE.get()?.as_ref().ok().cloned()
}

/// What the NVENC side imports as DMA-BUF pictures on this machine; see
/// `dmabuf::import_caps`. Probed once per process; waits at most the probe timeout for a driver
/// that hangs.
pub(crate) fn dmabuf_import_caps() -> Result<ImportCaps, String> {
    HOST_ROUTE
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel();
            std::thread::Builder::new()
                .name("nvenc-dmabuf-probe".into())
                .spawn(move || {
                    let only_gpu = super::vaapi::VaSystem::host().nodes.len() == 1;
                    let route = probe_route(&NvLibNames::host(), "libgbm.so.1", only_gpu);
                    let _ = tx.send(route.map(Arc::new));
                })
                .map_err(|e| format!("NVENC DMA-BUF probe: {e}"))?;
            rx.recv_timeout(gpu::PROBE_TIMEOUT)
                .unwrap_or_else(|_| Err("NVENC did not answer the DMA-BUF import probe".into()))
                .map_err(|e| format!("NVENC DMA-BUF import: {e}"))
        })
        .as_ref()
        .map(|route| route.import_caps())
        .map_err(Clone::clone)
}

impl NvRoute {
    /// What the capture is told the route imports.
    pub(crate) fn import_caps(&self) -> ImportCaps {
        self.caps.clone()
    }
}
