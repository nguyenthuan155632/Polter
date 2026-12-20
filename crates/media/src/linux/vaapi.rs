//! H.264 and HEVC encoding through VA-API (Intel iHD and i965, AMD and other Mesa drivers).
//!
//! libva and libva-drm are loaded at run time and every DRM render node is tried in turn; the
//! first one whose driver can encode the codec at the size wins. Frames are BGRX in memory:
//! they are copied into an RGB surface and converted to NV12 by the GPU video processor when
//! the driver has one, otherwise converted on the CPU and uploaded as NV12. HEVC Main 4:4:4 10,
//! where the driver lists it, is converted on the CPU and uploaded as packed 10-bit 4:4:4
//! (Y410). Pictures in GPU memory (DMA-BUF) are imported as RGB surfaces and converted and
//! scaled by the video processor, without a copy through the CPU. The stream has no
//! B-frames and a single reference picture, runs in CBR (VBR as a fallback) and carries
//! parameter sets written here (packed headers) whenever the driver takes them, so profile,
//! level and colour signalling match the SDP and the other backends.

use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, OnceLock};

use super::backend::{
    BackendError, BackendKind, Capabilities, Codec, EncodedUnit, EncoderBackend, OpenParams,
};
use super::dmabuf::{
    self, DmaBufFrame, ImportCaps, Plane, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR8888,
    DRM_FORMAT_XRGB8888,
};
use super::gbm::GbmDevice;
use super::gpu::{self, AvcProfile, Library, ParameterSets};
use super::vaapi_headers::{self as headers, AvcStream, HevcStream, HevcTools};
use super::vaapi_sys::*;
use crate::pixel::PixelBuffer;

/// The VA-API backend.
pub(crate) const KIND: BackendKind = BackendKind {
    name: "VA-API",
    probe,
    open,
};

static PROBE: OnceLock<Result<Capabilities, String>> = OnceLock::new();

fn probe() -> Result<Capabilities, String> {
    gpu::cached_probe(&PROBE, "VA-API", gpu::PROBE_TIMEOUT, || {
        probe_system(&VaSystem::host())
    })
}

fn open(params: &OpenParams) -> Result<Box<dyn EncoderBackend>, BackendError> {
    let caps = probe().map_err(BackendError::Unavailable)?;
    if !caps.allows(params.codec, params.width, params.height) {
        return Err(BackendError::Unsupported(format!(
            "VA-API cannot encode {:?} at {}x{}",
            params.codec, params.width, params.height
        )));
    }
    let encoder = VaEncoder::open(&VaSystem::host(), params)?;
    Ok(Box::new(encoder))
}

/// Where the libraries and devices are; tests point it at stand-ins.
#[derive(Debug, Clone)]
pub(crate) struct VaSystem {
    pub libva: String,
    pub libva_drm: String,
    /// Render nodes, with the PCI vendor id when known.
    pub nodes: Vec<(PathBuf, Option<u32>)>,
}

/// PCI vendor id of NVIDIA, whose VA-API driver (if any) only decodes.
const NVIDIA_PCI_VENDOR: u32 = 0x10de;

impl VaSystem {
    /// The system libraries and every `/dev/dri/renderD*` node, in number order.
    pub(crate) fn host() -> VaSystem {
        let mut nodes: Vec<(u32, PathBuf)> = std::fs::read_dir("/dev/dri")
            .map(|dir| {
                dir.flatten()
                    .filter_map(|e| {
                        let name = e.file_name().into_string().ok()?;
                        let n = name.strip_prefix("renderD")?.parse().ok()?;
                        Some((n, e.path()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        nodes.sort();
        let nodes = nodes
            .into_iter()
            .map(|(_, path)| {
                let vendor = path
                    .file_name()
                    .map(|name| Path::new("/sys/class/drm").join(name).join("device/vendor"))
                    .and_then(|p| std::fs::read_to_string(p).ok())
                    .and_then(|s| u32::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok());
                (path, vendor)
            })
            .collect();
        VaSystem {
            libva: "libva.so.2".into(),
            libva_drm: "libva-drm.so.2".into(),
            nodes,
        }
    }
}

type FnErrorStr = unsafe extern "C" fn(VAStatus) -> *const c_char;

/// libva entry points. The libraries are the last fields so they close after the pointers
/// are gone.
struct VaLibs {
    get_display_drm: FnGetDisplayDRM,
    initialize: FnInitialize,
    terminate: FnTerminate,
    error_str: FnErrorStr,
    query_vendor: FnQueryVendorString,
    set_error_callback: Option<FnSetCallback>,
    set_info_callback: Option<FnSetCallback>,
    max_num_profiles: FnMaxNum,
    query_config_profiles: FnQueryConfigProfiles,
    max_num_entrypoints: FnMaxNum,
    query_config_entrypoints: FnQueryConfigEntrypoints,
    get_config_attributes: FnGetConfigAttributes,
    create_config: FnCreateConfig,
    destroy_config: FnDestroyId,
    create_surfaces: FnCreateSurfaces,
    destroy_surfaces: FnDestroySurfaces,
    sync_surface: FnDestroyId,
    create_context: FnCreateContext,
    destroy_context: FnDestroyId,
    create_buffer: FnCreateBuffer,
    map_buffer: FnMapBuffer,
    unmap_buffer: FnDestroyId,
    destroy_buffer: FnDestroyId,
    begin_picture: FnBeginPicture,
    render_picture: FnRenderPicture,
    end_picture: FnDestroyId,
    max_num_image_formats: FnMaxNum,
    query_image_formats: FnQueryImageFormats,
    derive_image: FnDeriveImage,
    create_image: FnCreateImage,
    destroy_image: FnDestroyId,
    put_image: FnPutImage,
    _drm: Library,
    _va: Library,
}

impl VaLibs {
    fn load(sys: &VaSystem) -> Result<VaLibs, String> {
        let va = Library::open(&sys.libva).map_err(|e| format!("{e} (install libva2)"))?;
        let drm = Library::open(&sys.libva_drm).map_err(|e| format!("{e} (install libva-drm2)"))?;
        // SAFETY: each type below is the C prototype of the named libva function.
        unsafe {
            Ok(VaLibs {
                get_display_drm: drm.function("vaGetDisplayDRM")?,
                initialize: va.function("vaInitialize")?,
                terminate: va.function("vaTerminate")?,
                error_str: va.function("vaErrorStr")?,
                query_vendor: va.function("vaQueryVendorString")?,
                set_error_callback: va.function("vaSetErrorCallback").ok(),
                set_info_callback: va.function("vaSetInfoCallback").ok(),
                max_num_profiles: va.function("vaMaxNumProfiles")?,
                query_config_profiles: va.function("vaQueryConfigProfiles")?,
                max_num_entrypoints: va.function("vaMaxNumEntrypoints")?,
                query_config_entrypoints: va.function("vaQueryConfigEntrypoints")?,
                get_config_attributes: va.function("vaGetConfigAttributes")?,
                create_config: va.function("vaCreateConfig")?,
                destroy_config: va.function("vaDestroyConfig")?,
                create_surfaces: va.function("vaCreateSurfaces")?,
                destroy_surfaces: va.function("vaDestroySurfaces")?,
                sync_surface: va.function("vaSyncSurface")?,
                create_context: va.function("vaCreateContext")?,
                destroy_context: va.function("vaDestroyContext")?,
                create_buffer: va.function("vaCreateBuffer")?,
                map_buffer: va.function("vaMapBuffer")?,
                unmap_buffer: va.function("vaUnmapBuffer")?,
                destroy_buffer: va.function("vaDestroyBuffer")?,
                begin_picture: va.function("vaBeginPicture")?,
                render_picture: va.function("vaRenderPicture")?,
                end_picture: va.function("vaEndPicture")?,
                max_num_image_formats: va.function("vaMaxNumImageFormats")?,
                query_image_formats: va.function("vaQueryImageFormats")?,
                derive_image: va.function("vaDeriveImage")?,
                create_image: va.function("vaCreateImage")?,
                destroy_image: va.function("vaDestroyImage")?,
                put_image: va.function("vaPutImage")?,
                _drm: drm,
                _va: va,
            })
        }
    }

    fn status_text(&self, st: VAStatus) -> String {
        // SAFETY: vaErrorStr returns a static string for any status value.
        let text = unsafe { (self.error_str)(st) };
        if text.is_null() {
            format!("status {st}")
        } else {
            // SAFETY: non-null, NUL-terminated, static.
            format!(
                "{} ({st})",
                unsafe { CStr::from_ptr(text) }.to_string_lossy()
            )
        }
    }

    fn check(&self, st: VAStatus, what: &str) -> Result<(), String> {
        if st == VA_STATUS_SUCCESS {
            Ok(())
        } else {
            Err(format!("{what} failed: {}", self.status_text(st)))
        }
    }
}

unsafe extern "C" fn quiet_va_message(_ctx: *mut c_void, _message: *const c_char) {}

/// An initialized VA display on one render node. Terminates and closes on drop.
struct Display {
    dpy: VADisplay,
    vendor: String,
    node: PathBuf,
    // Dropped after `dpy` is terminated (in Drop), then the libraries.
    _fd: OwnedFd,
    libs: Arc<VaLibs>,
}

impl Display {
    fn open(libs: &Arc<VaLibs>, node: &Path) -> Result<Display, String> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(node)
            .map_err(|e| format!("{}: {e}", node.display()))?;
        let fd = OwnedFd::from(file);
        // SAFETY: the fd is open for the life of the display.
        let dpy = unsafe { (libs.get_display_drm)(fd.as_raw_fd()) };
        if dpy.is_null() {
            return Err(format!("{}: vaGetDisplayDRM failed", node.display()));
        }
        // SAFETY: dpy is a valid display; the callbacks are no-op functions with the C type.
        unsafe {
            if let Some(f) = libs.set_info_callback {
                f(dpy, Some(quiet_va_message), std::ptr::null_mut());
            }
            if let Some(f) = libs.set_error_callback {
                f(dpy, Some(quiet_va_message), std::ptr::null_mut());
            }
        }
        let (mut major, mut minor) = (0, 0);
        // SAFETY: dpy is valid; the out pointers are live locals.
        let st = unsafe { (libs.initialize)(dpy, &mut major, &mut minor) };
        if st != VA_STATUS_SUCCESS {
            // A display that failed to initialize still has to be terminated to free it.
            // SAFETY: dpy came from vaGetDisplayDRM.
            unsafe { (libs.terminate)(dpy) };
            return Err(format!(
                "{}: vaInitialize failed: {}",
                node.display(),
                libs.status_text(st)
            ));
        }
        // SAFETY: dpy is initialized; the string belongs to the driver.
        let vendor = unsafe {
            let p = (libs.query_vendor)(dpy);
            if p.is_null() {
                String::new()
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        };
        Ok(Display {
            dpy,
            vendor,
            node: node.to_path_buf(),
            _fd: fd,
            libs: Arc::clone(libs),
        })
    }

    fn profiles(&self) -> Vec<i32> {
        // SAFETY: dpy is initialized.
        let max = unsafe { (self.libs.max_num_profiles)(self.dpy) };
        if !(1..=512).contains(&max) {
            return Vec::new();
        }
        let mut list = vec![0i32; max as usize];
        let mut n: c_int = 0;
        // SAFETY: list holds vaMaxNumProfiles entries, as the call requires.
        let st = unsafe { (self.libs.query_config_profiles)(self.dpy, list.as_mut_ptr(), &mut n) };
        if st != VA_STATUS_SUCCESS {
            return Vec::new();
        }
        list.truncate((n.max(0) as usize).min(max as usize));
        list
    }

    fn entrypoints(&self, profile: i32) -> Vec<i32> {
        // SAFETY: dpy is initialized.
        let max = unsafe { (self.libs.max_num_entrypoints)(self.dpy) };
        if !(1..=512).contains(&max) {
            return Vec::new();
        }
        let mut list = vec![0i32; max as usize];
        let mut n: c_int = 0;
        // SAFETY: list holds vaMaxNumEntrypoints entries.
        let st = unsafe {
            (self.libs.query_config_entrypoints)(self.dpy, profile, list.as_mut_ptr(), &mut n)
        };
        if st != VA_STATUS_SUCCESS {
            return Vec::new();
        }
        list.truncate((n.max(0) as usize).min(max as usize));
        list
    }

    /// Attribute values (VA_ATTRIB_NOT_SUPPORTED where the driver does not know one).
    fn attributes(&self, profile: i32, entrypoint: i32, types: &[i32]) -> Option<Vec<u32>> {
        let mut attribs: Vec<VAConfigAttrib> = types
            .iter()
            .map(|t| VAConfigAttrib {
                r#type: *t,
                value: 0,
            })
            .collect();
        // SAFETY: attribs is a live array of the given length.
        let st = unsafe {
            (self.libs.get_config_attributes)(
                self.dpy,
                profile,
                entrypoint,
                attribs.as_mut_ptr(),
                attribs.len() as c_int,
            )
        };
        (st == VA_STATUS_SUCCESS).then(|| attribs.iter().map(|a| a.value).collect())
    }

    fn short_vendor(&self) -> String {
        let v = &self.vendor;
        if v.contains("iHD") {
            "Intel iHD".into()
        } else if v.contains("i965") {
            "Intel i965".into()
        } else if v.contains("Mesa") {
            let gpu = ["AMD", "radeonsi", "Intel", "nouveau"]
                .iter()
                .find(|k| v.contains(*k))
                .map(|k| format!(" {k}"))
                .unwrap_or_default();
            format!("Mesa{gpu}")
        } else {
            v.chars().take(32).collect()
        }
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        // SAFETY: dpy is initialized and terminated once; everything created on it is gone.
        unsafe {
            (self.libs.terminate)(self.dpy);
        }
    }
}

/// One way to encode a codec on a display: profile, entrypoint and what the driver offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Target {
    codec: Codec,
    va_profile: i32,
    entrypoint: i32,
    /// Stream profile written in the headers (H.264 only).
    avc: AvcProfile,
    /// HEVC Main 4:4:4 10 (10-bit 4:4:4 surfaces) instead of 8-bit 4:2:0.
    chroma444: bool,
    /// Render target format of the surfaces.
    rt_format: u32,
    rate_control: u32,
    packed: u32,
    max_width: u32,
    max_height: u32,
    tools: HevcTools,
}

/// Drivers that report nothing still take pictures of this size.
const DEFAULT_MAX_SIZE: u32 = 4096;

/// HEVC tools from the driver's feature attribute. `None` when it requires one this encoder
/// does not write.
fn hevc_tools(features: u32, block_sizes: u32, gpb: bool) -> Option<HevcTools> {
    use VAConfigAttribValEncHEVCBlockSizes_value as bs;
    use VAConfigAttribValEncHEVCFeatures_value as f;
    let mut t = HevcTools {
        gpb,
        ..HevcTools::default()
    };
    if features != VA_ATTRIB_NOT_SUPPORTED {
        let required = |b: Bits| b.get(features) == 2;
        let available = |b: Bits| b.get(features) != 0;
        for b in [
            f::separate_colour_planes,
            f::scaling_lists,
            f::pcm,
            f::dependent_slices,
            f::weighted_prediction,
            f::transquant_bypass,
            f::deblocking_filter_disable,
        ] {
            if required(b) {
                return None;
            }
        }
        t.amp = required(f::amp);
        t.sao = required(f::sao);
        t.temporal_mvp = required(f::temporal_mvp);
        t.strong_intra_smoothing = required(f::strong_intra_smoothing);
        t.sign_data_hiding = required(f::sign_data_hiding);
        t.constrained_intra_pred = required(f::constrained_intra_pred);
        t.transform_skip = required(f::transform_skip);
        t.cu_qp_delta = available(f::cu_qp_delta);
    }
    if block_sizes != VA_ATTRIB_NOT_SUPPORTED {
        let max_ctb = bs::log2_max_coding_tree_block_size_minus3.get(block_sizes) + 3;
        let min_cb = bs::log2_min_luma_coding_block_size_minus3.get(block_sizes) + 3;
        let max_tb = bs::log2_max_luma_transform_block_size_minus2.get(block_sizes) + 2;
        let min_tb = bs::log2_min_luma_transform_block_size_minus2.get(block_sizes) + 2;
        if max_ctb < min_cb || max_tb < min_tb {
            return None;
        }
        t.log2_min_cb_minus3 = min_cb - 3;
        t.log2_diff_max_min_cb = max_ctb - min_cb;
        t.log2_min_tb_minus2 = min_tb - 2;
        t.log2_diff_max_min_tb = max_tb - min_tb;
        t.depth_inter = bs::max_max_transform_hierarchy_depth_inter.get(block_sizes);
        t.depth_intra = bs::max_max_transform_hierarchy_depth_intra.get(block_sizes);
    }
    Some(t)
}

/// Every way `display` can encode `codec`, best first. H.264 lists only the asked profile and
/// lower ones a decoder of the asked profile also takes; HEVC lists Main 4:4:4 10 first when
/// `chroma444` asks for it, then Main.
fn targets(display: &Display, codec: Codec, avc: AvcProfile, chroma444: bool) -> Vec<Target> {
    let have = display.profiles();
    let wanted: Vec<(i32, AvcProfile)> = match codec {
        Codec::Hevc if chroma444 => vec![
            (VAProfileHEVCMain444_10, AvcProfile::High),
            (VAProfileHEVCMain, AvcProfile::High),
        ],
        Codec::Hevc => vec![(VAProfileHEVCMain, AvcProfile::High)],
        Codec::H264 => {
            let order = match avc {
                AvcProfile::High => vec![
                    AvcProfile::High,
                    AvcProfile::Main,
                    AvcProfile::ConstrainedBaseline,
                ],
                AvcProfile::Main => vec![AvcProfile::Main, AvcProfile::ConstrainedBaseline],
                AvcProfile::ConstrainedBaseline => vec![AvcProfile::ConstrainedBaseline],
            };
            let mut list = Vec::new();
            for p in order {
                let va = match p {
                    AvcProfile::High => VAProfileH264High,
                    AvcProfile::Main => VAProfileH264Main,
                    AvcProfile::ConstrainedBaseline => VAProfileH264ConstrainedBaseline,
                };
                list.push((va, p));
            }
            // A Constrained Baseline stream can come out of a Main encoder told to use CAVLC,
            // when the driver takes our SPS; some drivers only list Main and High.
            if avc == AvcProfile::ConstrainedBaseline {
                list.push((VAProfileH264Main, AvcProfile::ConstrainedBaseline));
            }
            list
        }
    };
    let intel = display.vendor.contains("Intel");
    let mut out = Vec::new();
    for (va_profile, stream_profile) in wanted {
        if !have.contains(&va_profile) {
            continue;
        }
        let chroma444 = va_profile == VAProfileHEVCMain444_10;
        let rt_format = if chroma444 {
            VA_RT_FORMAT_YUV444_10
        } else {
            VA_RT_FORMAT_YUV420
        };
        let eps = display.entrypoints(va_profile);
        // Low-power (fixed function) first: faster and what newer Intel GPUs have.
        for ep in [VAEntrypointEncSliceLP, VAEntrypointEncSlice] {
            if !eps.contains(&ep) {
                continue;
            }
            let Some(a) = display.attributes(
                va_profile,
                ep,
                &[
                    VAConfigAttribRTFormat,
                    VAConfigAttribRateControl,
                    VAConfigAttribEncPackedHeaders,
                    VAConfigAttribMaxPictureWidth,
                    VAConfigAttribMaxPictureHeight,
                    VAConfigAttribEncHEVCFeatures,
                    VAConfigAttribEncHEVCBlockSizes,
                    VAConfigAttribPredictionDirection,
                ],
            ) else {
                continue;
            };
            let supported = |v: u32| v != VA_ATTRIB_NOT_SUPPORTED;
            if !supported(a[0]) || a[0] & rt_format == 0 {
                continue;
            }
            // Constant bitrate, else variable; a constant-QP-only encoder cannot follow the
            // bitrate and is left to the software encoder.
            let rate_control = if !supported(a[1]) {
                continue;
            } else if a[1] & VA_RC_CBR != 0 {
                VA_RC_CBR
            } else if a[1] & VA_RC_VBR != 0 {
                VA_RC_VBR
            } else {
                continue;
            };
            let packed = if supported(a[2]) {
                a[2] & (VA_ENC_PACKED_HEADER_SEQUENCE | VA_ENC_PACKED_HEADER_SLICE)
            } else {
                0
            };
            if stream_profile == AvcProfile::ConstrainedBaseline
                && va_profile != VAProfileH264ConstrainedBaseline
                && packed & VA_ENC_PACKED_HEADER_SEQUENCE == 0
            {
                continue;
            }
            let size = |v: u32| {
                if supported(v) && v >= 64 {
                    v
                } else {
                    DEFAULT_MAX_SIZE
                }
            };
            let tools = if codec == Codec::Hevc {
                // Some low-power encoders code P pictures only as B with equal lists.
                let gpb = if supported(a[7]) {
                    a[7] & VA_PREDICTION_DIRECTION_BI_NOT_EMPTY != 0
                } else {
                    intel && ep == VAEntrypointEncSliceLP
                };
                match hevc_tools(a[5], a[6], gpb) {
                    Some(t) => t,
                    None => continue,
                }
            } else {
                HevcTools::default()
            };
            out.push(Target {
                codec,
                va_profile,
                entrypoint: ep,
                avc: stream_profile,
                chroma444,
                rt_format,
                rate_control,
                packed,
                max_width: size(a[3]),
                max_height: size(a[4]),
                tools,
            });
        }
    }
    out
}

/// Displays of every usable node, with what failed on the others.
fn displays(libs: &Arc<VaLibs>, sys: &VaSystem) -> (Vec<Display>, Vec<String>) {
    let mut found = Vec::new();
    let mut errors = Vec::new();
    for (node, vendor) in &sys.nodes {
        if *vendor == Some(NVIDIA_PCI_VENDOR) {
            continue;
        }
        match Display::open(libs, node) {
            Ok(d) => {
                let v = d.vendor.to_ascii_lowercase();
                if v.contains("nvidia") || v.contains("vdpau") {
                    continue;
                }
                found.push(d);
            }
            Err(e) => errors.push(e),
        }
    }
    (found, errors)
}

/// Which codecs and sizes any render node encodes.
pub(crate) fn probe_system(sys: &VaSystem) -> Result<Capabilities, String> {
    if sys.nodes.is_empty() {
        return Err("VA-API: no GPU render node (/dev/dri/renderD*)".into());
    }
    let libs = Arc::new(VaLibs::load(sys).map_err(|e| format!("VA-API: {e}"))?);
    let (displays, errors) = displays(&libs, sys);
    let mut caps = Capabilities {
        h264: false,
        hevc: false,
        max_width: 0,
        max_height: 0,
    };
    for d in &displays {
        for (codec, t) in [Codec::H264, Codec::Hevc].into_iter().flat_map(|c| {
            targets(d, c, AvcProfile::High, false)
                .into_iter()
                .map(move |t| (c, t))
        }) {
            match codec {
                Codec::H264 => caps.h264 = true,
                Codec::Hevc => caps.hevc = true,
            }
            caps.max_width = caps.max_width.max(t.max_width);
            caps.max_height = caps.max_height.max(t.max_height);
        }
    }
    if caps.h264 || caps.hevc {
        Ok(caps)
    } else if displays.is_empty() && !errors.is_empty() {
        Err(format!("VA-API: {}", errors.join("; ")))
    } else {
        Err("VA-API: no render node can encode H.264 or HEVC".into())
    }
}

/// How BGRX or NV12 pixels get into a surface.
struct Upload {
    image: VAImage,
    /// The image is the surface itself (vaDeriveImage): no vaPutImage needed.
    derived: bool,
}

/// A buffer list destroyed when the frame is done.
struct Buffers<'a> {
    libs: &'a VaLibs,
    dpy: VADisplay,
    ids: Vec<u32>,
}

impl Drop for Buffers<'_> {
    fn drop(&mut self) {
        for id in self.ids.drain(..) {
            // SAFETY: each id was created on dpy and is destroyed once.
            unsafe { (self.libs.destroy_buffer)(self.dpy, id) };
        }
    }
}

impl Buffers<'_> {
    fn add<T: Copy>(&mut self, context: u32, kind: i32, value: &T) -> Result<(), String> {
        self.add_bytes(
            context,
            kind,
            std::mem::size_of::<T>(),
            value as *const T as *mut c_void,
        )
    }

    fn add_bytes(
        &mut self,
        context: u32,
        kind: i32,
        size: usize,
        data: *mut c_void,
    ) -> Result<(), String> {
        let mut id = VA_INVALID_ID;
        // SAFETY: data points to `size` readable bytes; libva copies them.
        let st = unsafe {
            (self.libs.create_buffer)(self.dpy, context, kind, size as u32, 1, data, &mut id)
        };
        self.libs.check(st, "vaCreateBuffer")?;
        self.ids.push(id);
        Ok(())
    }

    fn packed(&mut self, context: u32, kind: u32, data: &[u8], bits: u32) -> Result<(), String> {
        let mut param: VAEncPackedHeaderParameterBuffer = zeroed();
        param.r#type = kind;
        param.bit_length = bits;
        param.has_emulation_bytes = 1;
        self.add(context, VAEncPackedHeaderParameterBufferType, &param)?;
        self.add_bytes(
            context,
            VAEncPackedHeaderDataBufferType,
            data.len(),
            data.as_ptr() as *mut c_void,
        )
    }
}

/// All-zero value of a C struct.
fn zeroed<T: Copy>() -> T {
    // SAFETY: only used for the repr(C) structs of vaapi_sys, made of integers, raw pointers
    // and unions of those, for which all-zero bytes are a valid value.
    unsafe { std::mem::zeroed() }
}

fn invalid_h264_picture() -> VAPictureH264 {
    let mut p: VAPictureH264 = zeroed();
    p.picture_id = VA_INVALID_ID;
    p.flags = VA_PICTURE_H264_INVALID;
    p
}

fn invalid_hevc_picture() -> VAPictureHEVC {
    let mut p: VAPictureHEVC = zeroed();
    p.picture_id = VA_INVALID_ID;
    p.flags = VA_PICTURE_HEVC_INVALID;
    p
}

/// vaBeginPicture, vaRenderPicture and vaEndPicture on `context` into `target`.
fn run_picture(
    display: &Display,
    context: u32,
    target: u32,
    ids: &mut [u32],
) -> Result<(), String> {
    let (dpy, libs) = (display.dpy, &display.libs);
    // SAFETY: context, target and the buffers belong to dpy; ids is a live array.
    unsafe {
        libs.check((libs.begin_picture)(dpy, context, target), "vaBeginPicture")?;
        let rendered = libs.check(
            (libs.render_picture)(dpy, context, ids.as_mut_ptr(), ids.len() as c_int),
            "vaRenderPicture",
        );
        let ended = libs.check((libs.end_picture)(dpy, context), "vaEndPicture");
        rendered.and(ended)
    }
}

/// One video-processing picture on `context`: the whole of `source` (`src` pixels, RGB, full
/// range) into the top left `out` pixels of `target` as BT.709 NV12 in the session's range,
/// scaled with the better filter when the sizes differ.
fn vpp_blit(
    display: &Display,
    context: u32,
    source: u32,
    src: (u32, u32),
    target: u32,
    out: (u32, u32),
    full_range: bool,
) -> Result<(), String> {
    let rect = |(w, h): (u32, u32)| -> Result<VARectangle, String> {
        Ok(VARectangle {
            x: 0,
            y: 0,
            width: u16::try_from(w).map_err(|_| format!("width {w} is too large"))?,
            height: u16::try_from(h).map_err(|_| format!("height {h} is too large"))?,
        })
    };
    // Read by the driver through the pointers below until the picture ends.
    let (surface_region, output_region) = (rect(src)?, rect(out)?);
    let mut pipeline: VAProcPipelineParameterBuffer = zeroed();
    pipeline.surface = source;
    pipeline.surface_region = &surface_region;
    pipeline.output_region = &output_region;
    pipeline.surface_color_standard = VAProcColorStandardSRGB;
    pipeline.output_color_standard = VAProcColorStandardBT709;
    pipeline.filter_flags = if src == out {
        VA_FILTER_SCALING_DEFAULT
    } else {
        VA_FILTER_SCALING_HQ
    };
    pipeline.processing_mode = VAProcPerformanceMode;
    pipeline.input_color_properties.color_range = VA_SOURCE_RANGE_FULL;
    pipeline.output_color_properties.color_range = if full_range {
        VA_SOURCE_RANGE_FULL
    } else {
        VA_SOURCE_RANGE_REDUCED
    };
    pipeline.output_color_properties.colour_primaries = 1;
    pipeline.output_color_properties.transfer_characteristics = 1;
    pipeline.output_color_properties.matrix_coefficients = 1;
    let mut buffers = Buffers {
        libs: &display.libs,
        dpy: display.dpy,
        ids: Vec::new(),
    };
    buffers.add(context, VAProcPipelineParameterBufferType, &pipeline)?;
    run_picture(display, context, target, &mut buffers.ids)
}

/// Device and inode of an open file, and its size in bytes (a DMA-BUF's size, 0 when the
/// kernel does not say).
fn file_id(fd: c_int) -> Option<((u64, u64), u64)> {
    // SAFETY: fstat writes into a live, zeroed stat struct.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: as above; a bad descriptor only fails.
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return None;
    }
    Some((
        (st.st_dev as u64, st.st_ino as u64),
        st.st_size.max(0) as u64,
    ))
}

/// Imports a DMA-BUF picture (a 32-bit RGB DRM format) as an RGB surface of `display`. The
/// driver keeps its own reference to the buffer: the planes' descriptors may be closed after.
fn import_dmabuf(
    display: &Display,
    width: u32,
    height: u32,
    fourcc: u32,
    modifier: u64,
    planes: &[Plane],
) -> Result<u32, String> {
    let (drm_format, va_fourcc) = match dmabuf::rgb_swapped(fourcc) {
        Some(false) => (DRM_FORMAT_XRGB8888, VA_FOURCC_BGRX),
        Some(true) => (DRM_FORMAT_XBGR8888, VA_FOURCC_RGBX),
        None => return Err(format!("DRM format {fourcc:08x} is not 32-bit RGB")),
    };
    if planes.is_empty() || planes.len() > 4 {
        return Err(format!("{} planes", planes.len()));
    }
    let mut desc: VADRMPRIMESurfaceDescriptor = zeroed();
    desc.fourcc = va_fourcc;
    desc.width = width;
    desc.height = height;
    desc.num_layers = 1;
    desc.layers[0].drm_format = drm_format;
    desc.layers[0].num_planes = planes.len() as u32;
    // Planes in the same buffer (compressed layouts) share one object.
    let mut files: Vec<(u64, u64)> = Vec::new();
    for (i, plane) in planes.iter().enumerate() {
        let fd = plane.fd.as_raw_fd();
        let (file, size) = file_id(fd).ok_or("a plane's descriptor is not open")?;
        let index = match files.iter().position(|f| *f == file) {
            Some(k) => k,
            None => {
                let k = files.len();
                files.push(file);
                let size = if size > 0 {
                    size
                } else {
                    u64::from(plane.offset) + u64::from(plane.pitch) * u64::from(height)
                };
                desc.objects[k] = VADRMPRIMEObject {
                    fd,
                    size: size.min(u64::from(u32::MAX)) as u32,
                    drm_format_modifier: modifier,
                };
                k
            }
        };
        desc.layers[0].object_index[i] = index as u32;
        desc.layers[0].offset[i] = plane.offset;
        desc.layers[0].pitch[i] = plane.pitch;
    }
    desc.num_objects = files.len() as u32;
    let int = |r#type: i32, i: i32| VASurfaceAttrib {
        r#type,
        flags: VA_SURFACE_ATTRIB_SETTABLE,
        value: VAGenericValue {
            r#type: VAGenericValueTypeInteger,
            value: VAGenericValueUnion { i },
        },
    };
    let mut attribs = [
        int(VASurfaceAttribPixelFormat, va_fourcc as i32),
        int(
            VASurfaceAttribMemoryType,
            VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2 as i32,
        ),
        VASurfaceAttrib {
            r#type: VASurfaceAttribExternalBufferDescriptor,
            flags: VA_SURFACE_ATTRIB_SETTABLE,
            value: VAGenericValue {
                r#type: VAGenericValueTypePointer,
                value: VAGenericValueUnion {
                    p: (&mut desc as *mut VADRMPRIMESurfaceDescriptor).cast(),
                },
            },
        },
    ];
    let mut surface = VA_INVALID_ID;
    let libs = &display.libs;
    // SAFETY: one surface id out; the attributes and the descriptor they point to are live.
    let st = unsafe {
        (libs.create_surfaces)(
            display.dpy,
            VA_RT_FORMAT_RGB32,
            width,
            height,
            &mut surface,
            1,
            attribs.as_mut_ptr(),
            attribs.len() as c_uint,
        )
    };
    libs.check(st, "vaCreateSurfaces(DMA-BUF)")?;
    Ok(surface)
}

/// What identifies an imported buffer: the same buffer in the same layout imports once.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ImportKey {
    /// Device and inode of the first plane's buffer.
    file: (u64, u64),
    fourcc: u32,
    modifier: u64,
    width: u32,
    height: u32,
    /// Offset and pitch of each plane.
    layout: Vec<(u32, u32)>,
}

impl ImportKey {
    fn of(frame: &DmaBufFrame) -> Option<ImportKey> {
        let (file, _) = file_id(frame.planes.first()?.fd.as_raw_fd())?;
        Some(ImportKey {
            file,
            fourcc: frame.fourcc,
            modifier: frame.modifier,
            width: frame.width,
            height: frame.height,
            layout: frame.planes.iter().map(|p| (p.offset, p.pitch)).collect(),
        })
    }
}

/// Imported surfaces a session keeps: a capture cycles through a few buffers.
const IMPORT_CACHE: usize = 8;

/// Why a DMA-BUF picture was not encoded from the GPU.
enum ImportFailure {
    /// This session does not take the picture (another GPU, a layout that failed before).
    NotTaken,
    /// The driver could not import or convert this layout.
    Layout(String),
    /// Something that does not depend on the layout.
    Other(String),
}

/// An open VA-API encode session.
pub(crate) struct VaEncoder {
    name: String,
    target: Target,
    width: u32,
    height: u32,
    coded_width: u32,
    coded_height: u32,
    fps: u32,
    bitrate: u32,
    level_idc: u8,
    /// Highest frame QP, or `None` for the driver's own limit.
    max_qp: Option<u32>,
    /// Full range (0-255) pictures, signalled in the VUI.
    full_range: bool,
    rc_dirty: bool,

    config: u32,
    context: u32,
    /// Picture fed to the encoder: NV12, or Y410 for 4:4:4.
    input: u32,
    /// Reconstructed pictures: the one being coded and the reference.
    recon: [u32; 2],
    coded: u32,
    /// Image the CPU converts into: NV12, or Y410 for 4:4:4.
    cpu_upload: Option<Upload>,
    vpp: Option<Vpp>,
    /// DMA-BUF pictures imported as surfaces, least recently used first.
    imports: Vec<(ImportKey, u32)>,
    /// Device number of the display's render node.
    node_device: Option<u64>,
    /// Whether the display's node is the only render node (trusted for pictures that do not
    /// say which GPU they come from).
    only_gpu: bool,
    /// An import failed in this session: no more GPU pictures.
    import_failed: bool,
    /// The next picture encoded is an IDR (a picture was skipped).
    idr_next: bool,

    current: usize,
    has_reference: bool,
    frame_num: u32,
    poc: u32,
    idr_count: u32,
    parameter_sets: ParameterSets,

    /// Last: terminated after the session's objects are freed in `Drop`.
    display: Arc<Display>,
}

/// GPU colour conversion: a BGRX surface and a video-processing context writing `input`.
struct Vpp {
    config: u32,
    context: u32,
    surface: u32,
    upload: Option<Upload>,
}

// SAFETY: the session is used by one thread at a time (the encoder thread); libva displays may
// be used from any thread.
unsafe impl Send for VaEncoder {}

impl VaEncoder {
    /// Opens a session on the first node and target that accept these parameters.
    pub(crate) fn open(sys: &VaSystem, params: &OpenParams) -> Result<VaEncoder, BackendError> {
        let libs = Arc::new(VaLibs::load(sys).map_err(BackendError::Unavailable)?);
        let (avc, negotiated_level) = gpu::avc_profile(params.profile);
        let (displays, mut errors) = displays(&libs, sys);
        let width = params.width & !1;
        let height = params.height & !1;
        if width < 16 || height < 16 {
            return Err(BackendError::Unsupported(format!(
                "{width}x{height} is too small"
            )));
        }
        for display in displays {
            // Shared only between this loop and the encoder it builds, on this thread; the
            // encoder as a whole moves between threads (see its `Send`).
            #[allow(clippy::arc_with_non_send_sync)]
            let display = Arc::new(display);
            let chroma444 = params.chroma444 && params.codec == Codec::Hevc;
            let fitting = targets(&display, params.codec, avc, chroma444)
                .into_iter()
                .filter(|t| width <= t.max_width && height <= t.max_height);
            for target in fitting {
                match VaEncoder::start(
                    Arc::clone(&display),
                    target,
                    params,
                    (width, height),
                    negotiated_level,
                    sys.nodes.len() == 1,
                ) {
                    Ok(encoder) => return Ok(encoder),
                    Err(e) => errors.push(e),
                }
            }
        }
        Err(BackendError::Unavailable(if errors.is_empty() {
            format!(
                "VA-API: no render node encodes {:?} at {width}x{height}",
                params.codec
            )
        } else {
            format!("VA-API: {}", errors.join("; "))
        }))
    }

    /// Creates the session on `display` with `target`.
    fn start(
        display: Arc<Display>,
        target: Target,
        params: &OpenParams,
        (width, height): (u32, u32),
        negotiated_level: Option<u8>,
        only_gpu: bool,
    ) -> Result<VaEncoder, String> {
        let align = match target.codec {
            Codec::H264 => 16,
            Codec::Hevc => target.tools.min_cb_size().max(16),
        };
        let fps = params.fps.max(1);
        let level_idc = match target.codec {
            Codec::H264 => gpu::avc_level_idc(width, height, fps, negotiated_level),
            Codec::Hevc => gpu::hevc_level_idc(width, height, fps),
        };
        let name = format!("VA-API ({})", display.short_vendor());
        let mut enc = VaEncoder {
            name,
            target,
            width,
            height,
            coded_width: width.div_ceil(align) * align,
            coded_height: height.div_ceil(align) * align,
            fps,
            bitrate: params.bitrate_bps.max(1),
            level_idc,
            max_qp: params.max_qp,
            full_range: params.full_range,
            rc_dirty: false,
            config: VA_INVALID_ID,
            context: VA_INVALID_ID,
            input: VA_INVALID_ID,
            recon: [VA_INVALID_ID; 2],
            coded: VA_INVALID_ID,
            cpu_upload: None,
            vpp: None,
            imports: Vec::new(),
            node_device: dmabuf::device_of(&display.node),
            only_gpu,
            import_failed: false,
            idr_next: false,
            current: 0,
            has_reference: false,
            frame_num: 0,
            poc: 0,
            idr_count: 0,
            parameter_sets: ParameterSets::default(),
            display,
        };
        match enc.create() {
            Ok(()) => Ok(enc),
            // Dropping the half-built session frees what it created.
            Err(e) => Err(format!("{}: {e}", enc.display.node.display())),
        }
    }

    fn libs(&self) -> &VaLibs {
        &self.display.libs
    }

    fn create(&mut self) -> Result<(), String> {
        let dpy = self.display.dpy;
        let libs = Arc::clone(&self.display.libs);
        let t = self.target;

        // Encode config, with our headers when the driver takes them.
        let mut attribs = vec![
            VAConfigAttrib {
                r#type: VAConfigAttribRTFormat,
                value: t.rt_format,
            },
            VAConfigAttrib {
                r#type: VAConfigAttribRateControl,
                value: t.rate_control,
            },
        ];
        if t.packed != 0 {
            attribs.push(VAConfigAttrib {
                r#type: VAConfigAttribEncPackedHeaders,
                value: t.packed,
            });
        }
        let mut config = VA_INVALID_ID;
        // SAFETY: attribs is a live array; config is an out pointer.
        let mut st = unsafe {
            (libs.create_config)(
                dpy,
                t.va_profile,
                t.entrypoint,
                attribs.as_mut_ptr(),
                attribs.len() as c_int,
                &mut config,
            )
        };
        let needs_our_sps = t.avc == AvcProfile::ConstrainedBaseline
            && t.va_profile != VAProfileH264ConstrainedBaseline;
        if st != VA_STATUS_SUCCESS && t.packed != 0 && !needs_our_sps {
            // Some drivers list packed headers they then refuse; they write their own.
            attribs.pop();
            self.target.packed = 0;
            // SAFETY: as above.
            st = unsafe {
                (libs.create_config)(
                    dpy,
                    t.va_profile,
                    t.entrypoint,
                    attribs.as_mut_ptr(),
                    attribs.len() as c_int,
                    &mut config,
                )
            };
        }
        libs.check(st, "vaCreateConfig")?;
        self.config = config;

        // Input and two reconstructed pictures, NV12 (or Y410).
        let fourcc = self.input_fourcc();
        let mut surfaces = [VA_INVALID_ID; 3];
        let mut attrib = VASurfaceAttrib {
            r#type: VASurfaceAttribPixelFormat,
            flags: VA_SURFACE_ATTRIB_SETTABLE,
            value: VAGenericValue {
                r#type: VAGenericValueTypeInteger,
                value: VAGenericValueUnion { i: fourcc as i32 },
            },
        };
        // SAFETY: surfaces has room for 3 ids; attrib is live.
        let mut st = unsafe {
            (libs.create_surfaces)(
                dpy,
                t.rt_format,
                self.coded_width,
                self.coded_height,
                surfaces.as_mut_ptr(),
                3,
                &mut attrib,
                1,
            )
        };
        if st != VA_STATUS_SUCCESS {
            // SAFETY: as above, without attributes.
            st = unsafe {
                (libs.create_surfaces)(
                    dpy,
                    t.rt_format,
                    self.coded_width,
                    self.coded_height,
                    surfaces.as_mut_ptr(),
                    3,
                    std::ptr::null_mut(),
                    0,
                )
            };
        }
        libs.check(st, "vaCreateSurfaces(input)")?;
        self.input = surfaces[0];
        self.recon = [surfaces[1], surfaces[2]];

        let mut context = VA_INVALID_ID;
        // SAFETY: surfaces holds 3 valid ids.
        let st = unsafe {
            (libs.create_context)(
                dpy,
                self.config,
                self.coded_width as c_int,
                self.coded_height as c_int,
                VA_PROGRESSIVE as c_int,
                surfaces.as_mut_ptr(),
                3,
                &mut context,
            )
        };
        libs.check(st, "vaCreateContext")?;
        self.context = context;

        // Room for a picture as large as its raw samples: 1.5 per pixel in 4:2:0, 3 in 4:4:4.
        let pixels = self.coded_width * self.coded_height;
        let raw = if t.chroma444 {
            pixels * 3
        } else {
            pixels * 3 / 2
        };
        let coded_size = raw.max(1 << 20);
        let mut coded = VA_INVALID_ID;
        // SAFETY: no initial data; the id is an out pointer.
        let st = unsafe {
            (libs.create_buffer)(
                dpy,
                self.context,
                VAEncCodedBufferType,
                coded_size,
                1,
                std::ptr::null_mut(),
                &mut coded,
            )
        };
        libs.check(st, "vaCreateBuffer(coded)")?;
        self.coded = coded;

        // GPU colour conversion to NV12 when there is a video processor; the CPU path otherwise
        // (always for 4:4:4).
        if !t.chroma444
            && self
                .display
                .entrypoints(VAProfileNone)
                .contains(&VAEntrypointVideoProc)
            && self.create_vpp().is_err()
        {
            self.drop_vpp();
        }
        if self.vpp.is_none() {
            self.cpu_upload = Some(self.create_upload(self.input, fourcc)?);
        }
        Ok(())
    }

    /// Pixel format of the input and reconstructed surfaces.
    fn input_fourcc(&self) -> u32 {
        if self.target.chroma444 {
            VA_FOURCC_Y410
        } else {
            VA_FOURCC_NV12
        }
    }

    fn create_vpp(&mut self) -> Result<(), String> {
        let dpy = self.display.dpy;
        let libs = Arc::clone(&self.display.libs);
        let mut vpp = Vpp {
            config: VA_INVALID_ID,
            context: VA_INVALID_ID,
            surface: VA_INVALID_ID,
            upload: None,
        };
        // SAFETY: no attributes; config is an out pointer.
        let st = unsafe {
            (libs.create_config)(
                dpy,
                VAProfileNone,
                VAEntrypointVideoProc,
                std::ptr::null_mut(),
                0,
                &mut vpp.config,
            )
        };
        let result = (|| {
            libs.check(st, "vaCreateConfig(VideoProc)")?;
            let mut attrib = VASurfaceAttrib {
                r#type: VASurfaceAttribPixelFormat,
                flags: VA_SURFACE_ATTRIB_SETTABLE,
                value: VAGenericValue {
                    r#type: VAGenericValueTypeInteger,
                    value: VAGenericValueUnion {
                        i: VA_FOURCC_BGRX as i32,
                    },
                },
            };
            // SAFETY: one surface id out; attrib is live.
            let st = unsafe {
                (libs.create_surfaces)(
                    dpy,
                    VA_RT_FORMAT_RGB32,
                    self.width,
                    self.height,
                    &mut vpp.surface,
                    1,
                    &mut attrib,
                    1,
                )
            };
            libs.check(st, "vaCreateSurfaces(BGRX)")?;
            let mut targets = [self.input];
            // SAFETY: the render target list is live.
            let st = unsafe {
                (libs.create_context)(
                    dpy,
                    vpp.config,
                    self.coded_width as c_int,
                    self.coded_height as c_int,
                    VA_PROGRESSIVE as c_int,
                    targets.as_mut_ptr(),
                    1,
                    &mut vpp.context,
                )
            };
            libs.check(st, "vaCreateContext(VideoProc)")
        })();
        self.vpp = Some(vpp);
        result?;
        let surface = self
            .vpp
            .as_ref()
            .map(|v| v.surface)
            .unwrap_or(VA_INVALID_ID);
        let upload = self.create_upload(surface, VA_FOURCC_BGRX)?;
        if let Some(v) = self.vpp.as_mut() {
            v.upload = Some(upload);
        }
        Ok(())
    }

    /// An image to write `surface` through: the surface itself when the driver maps it, else a
    /// separate image copied in with vaPutImage.
    fn create_upload(&self, surface: u32, fourcc: u32) -> Result<Upload, String> {
        let dpy = self.display.dpy;
        let libs = self.libs();
        let mut image: VAImage = zeroed();
        // SAFETY: image is an out struct.
        let st = unsafe { (libs.derive_image)(dpy, surface, &mut image) };
        if st == VA_STATUS_SUCCESS {
            if image.format.fourcc == fourcc {
                return Ok(Upload {
                    image,
                    derived: true,
                });
            }
            // SAFETY: the derived image is destroyed once.
            unsafe { (libs.destroy_image)(dpy, image.image_id) };
        }
        // SAFETY: dpy is initialized.
        let max = unsafe { (libs.max_num_image_formats)(dpy) };
        if !(1..=1024).contains(&max) {
            return Err("vaMaxNumImageFormats returned nothing".into());
        }
        let mut formats = vec![zeroed::<VAImageFormat>(); max as usize];
        let mut n: c_int = 0;
        // SAFETY: formats holds vaMaxNumImageFormats entries.
        let st = unsafe { (libs.query_image_formats)(dpy, formats.as_mut_ptr(), &mut n) };
        libs.check(st, "vaQueryImageFormats")?;
        formats.truncate((n.max(0) as usize).min(max as usize));
        let Some(format) = formats.iter_mut().find(|f| f.fourcc == fourcc) else {
            return Err("the driver has no image format for the upload".into());
        };
        let (w, h) = if fourcc != VA_FOURCC_BGRX {
            (self.coded_width, self.coded_height)
        } else {
            (self.width, self.height)
        };
        let mut image: VAImage = zeroed();
        // SAFETY: format points into the live list; image is an out struct.
        let st = unsafe { (libs.create_image)(dpy, format, w as c_int, h as c_int, &mut image) };
        libs.check(st, "vaCreateImage")?;
        Ok(Upload {
            image,
            derived: false,
        })
    }

    fn drop_vpp(&mut self) {
        let Some(vpp) = self.vpp.take() else { return };
        let dpy = self.display.dpy;
        let libs = self.libs();
        // SAFETY: each object was created on dpy and is destroyed once, children first.
        unsafe {
            if let Some(u) = vpp.upload {
                (libs.destroy_image)(dpy, u.image.image_id);
            }
            if vpp.context != VA_INVALID_ID {
                (libs.destroy_context)(dpy, vpp.context);
            }
            if vpp.surface != VA_INVALID_ID {
                let mut s = vpp.surface;
                (libs.destroy_surfaces)(dpy, &mut s, 1);
            }
            if vpp.config != VA_INVALID_ID {
                (libs.destroy_config)(dpy, vpp.config);
            }
        }
    }

    /// Frees every VA object of the session (not the display).
    fn release(&mut self) {
        self.drop_imports();
        self.drop_vpp();
        let dpy = self.display.dpy;
        let libs = Arc::clone(&self.display.libs);
        // SAFETY: each object was created on dpy and is destroyed once: images, buffers and
        // the context before the surfaces and config they use.
        unsafe {
            if let Some(u) = self.cpu_upload.take() {
                (libs.destroy_image)(dpy, u.image.image_id);
            }
            if self.coded != VA_INVALID_ID {
                (libs.destroy_buffer)(dpy, self.coded);
                self.coded = VA_INVALID_ID;
            }
            if self.context != VA_INVALID_ID {
                (libs.destroy_context)(dpy, self.context);
                self.context = VA_INVALID_ID;
            }
            let mut surfaces: Vec<u32> = [self.input, self.recon[0], self.recon[1]]
                .into_iter()
                .filter(|s| *s != VA_INVALID_ID)
                .collect();
            if !surfaces.is_empty() {
                (libs.destroy_surfaces)(dpy, surfaces.as_mut_ptr(), surfaces.len() as c_int);
            }
            self.input = VA_INVALID_ID;
            self.recon = [VA_INVALID_ID; 2];
            if self.config != VA_INVALID_ID {
                (libs.destroy_config)(dpy, self.config);
                self.config = VA_INVALID_ID;
            }
        }
    }

    /// Writes into an upload image (mapped) and, when it is a separate image, puts it into
    /// `surface`.
    fn write_image(
        &self,
        upload: &Upload,
        surface: u32,
        width: u32,
        height: u32,
        fill: impl FnOnce(&mut [u8], &VAImage) -> Result<(), String>,
    ) -> Result<(), String> {
        let dpy = self.display.dpy;
        let libs = self.libs();
        let image = &upload.image;
        let mut ptr: *mut c_void = std::ptr::null_mut();
        // SAFETY: the image buffer belongs to dpy; ptr is an out pointer.
        let st = unsafe { (libs.map_buffer)(dpy, image.buf, &mut ptr) };
        libs.check(st, "vaMapBuffer(image)")?;
        let filled = if ptr.is_null() {
            Err("vaMapBuffer gave no memory".to_string())
        } else {
            // SAFETY: a mapped image buffer holds data_size bytes until it is unmapped.
            let bytes =
                unsafe { std::slice::from_raw_parts_mut(ptr as *mut u8, image.data_size as usize) };
            fill(bytes, image)
        };
        // SAFETY: mapped above.
        let st = unsafe { (libs.unmap_buffer)(dpy, image.buf) };
        filled?;
        libs.check(st, "vaUnmapBuffer(image)")?;
        if !upload.derived {
            // SAFETY: image and surface belong to dpy.
            let st = unsafe {
                (libs.put_image)(
                    dpy,
                    surface,
                    image.image_id,
                    0,
                    0,
                    width,
                    height,
                    0,
                    0,
                    width,
                    height,
                )
            };
            libs.check(st, "vaPutImage")?;
        }
        Ok(())
    }

    /// Converts on the CPU into the input surface: NV12, or Y410 for 4:4:4.
    fn upload_cpu(&mut self, frame: &PixelBuffer) -> Result<(), String> {
        if self.cpu_upload.is_none() {
            self.cpu_upload = Some(self.create_upload(self.input, self.input_fourcc())?);
        }
        let upload = self.cpu_upload.as_ref().ok_or("no upload image")?;
        let (w, h, cw, ch) = (
            self.width as usize,
            self.height as usize,
            self.coded_width as usize,
            self.coded_height as usize,
        );
        let full = self.full_range;
        let chroma444 = self.target.chroma444;
        self.write_image(
            upload,
            self.input,
            self.coded_width,
            self.coded_height,
            |bytes, image| {
                let (p0, p1) = (image.pitches[0] as usize, image.pitches[1] as usize);
                let (o0, o1) = (image.offsets[0] as usize, image.offsets[1] as usize);
                if chroma444 {
                    if image.num_planes < 1 || o0 > bytes.len() {
                        return Err("Y410 image layout is not usable".into());
                    }
                    return gpu::bgrx_to_y410(frame, w, h, cw, ch, &mut bytes[o0..], p0, full);
                }
                if image.num_planes < 2 || o1 > bytes.len() || o1 < o0 + p0 * ch {
                    return Err("NV12 image layout is not usable".into());
                }
                let (luma, chroma) = bytes.split_at_mut(o1);
                gpu::bgrx_to_nv12(frame, w, h, cw, ch, &mut luma[o0..], p0, chroma, p1, full)
            },
        )
    }

    fn upload_vpp(&mut self, frame: &PixelBuffer) -> Result<(), String> {
        let vpp = self.vpp.as_ref().ok_or("no video processor")?;
        let upload = vpp.upload.as_ref().ok_or("no BGRX upload image")?;
        let (w, h) = (self.width as usize, self.height as usize);
        self.write_image(
            upload,
            vpp.surface,
            self.width,
            self.height,
            |bytes, image| {
                let at = image.offsets[0] as usize;
                if at > bytes.len() {
                    return Err("BGRX image layout is not usable".into());
                }
                gpu::copy_bgrx(frame, w, h, &mut bytes[at..], image.pitches[0] as usize)
            },
        )?;
        let size = (self.width, self.height);
        vpp_blit(
            &self.display,
            vpp.context,
            vpp.surface,
            size,
            self.input,
            size,
            self.full_range,
        )
    }

    /// Destroys the imported surfaces.
    fn drop_imports(&mut self) {
        let mut surfaces: Vec<u32> = self.imports.drain(..).map(|(_, s)| s).collect();
        if !surfaces.is_empty() {
            let libs = self.libs();
            // SAFETY: each surface was imported on dpy, is no context's target and is
            // destroyed once.
            unsafe {
                (libs.destroy_surfaces)(
                    self.display.dpy,
                    surfaces.as_mut_ptr(),
                    surfaces.len() as c_int,
                )
            };
        }
    }

    /// The surface of a DMA-BUF picture: imported before, or now.
    fn imported_surface(&mut self, frame: &DmaBufFrame) -> Result<u32, String> {
        let key = ImportKey::of(frame).ok_or("the picture's buffer is not open")?;
        if let Some(at) = self.imports.iter().position(|(k, _)| *k == key) {
            let entry = self.imports.remove(at);
            let surface = entry.1;
            self.imports.push(entry);
            return Ok(surface);
        }
        let surface = import_dmabuf(
            &self.display,
            frame.width,
            frame.height,
            frame.fourcc,
            frame.modifier,
            &frame.planes,
        )?;
        if self.imports.len() >= IMPORT_CACHE {
            let (_, mut old) = self.imports.remove(0);
            let libs = self.libs();
            // SAFETY: imported on dpy, no context's target, destroyed once; the pictures that
            // read it are done (each frame waits for its encode).
            unsafe { (libs.destroy_surfaces)(self.display.dpy, &mut old, 1) };
        }
        self.imports.push((key, surface));
        Ok(surface)
    }

    /// Imports a DMA-BUF picture and converts and scales it into the input surface on the GPU.
    fn upload_dmabuf(
        &mut self,
        frame: &PixelBuffer,
        gpu: &DmaBufFrame,
    ) -> Result<(), ImportFailure> {
        if !self.takes_gpu_picture(frame) {
            return Err(ImportFailure::NotTaken);
        }
        let surface = self.imported_surface(gpu).map_err(ImportFailure::Layout)?;
        let vpp = self
            .vpp
            .as_ref()
            .ok_or_else(|| ImportFailure::Other("the video processor stopped".into()))?;
        vpp_blit(
            &self.display,
            vpp.context,
            surface,
            (gpu.width, gpu.height),
            self.input,
            (self.width, self.height),
            self.full_range,
        )
        .map_err(ImportFailure::Layout)
    }

    /// A DMA-BUF picture could not be encoded from the GPU: its layout (or the route as a
    /// whole) is not offered again and the stream goes back to shared memory.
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
        self.drop_imports();
    }

    /// vaBeginPicture, vaRenderPicture and vaEndPicture on `context` into `target`.
    fn run_picture(&self, context: u32, target: u32, ids: &mut [u32]) -> Result<(), String> {
        run_picture(&self.display, context, target, ids)
    }

    fn avc_stream(&self) -> AvcStream {
        AvcStream {
            profile: self.target.avc,
            level_idc: self.level_idc,
            width: self.width,
            height: self.height,
            coded_width: self.coded_width,
            coded_height: self.coded_height,
            fps: self.fps,
            full_range: self.full_range,
        }
    }

    fn hevc_stream(&self) -> HevcStream {
        HevcStream {
            level_idc: self.level_idc,
            width: self.width,
            height: self.height,
            coded_width: self.coded_width,
            coded_height: self.coded_height,
            fps: self.fps,
            tools: self.target.tools,
            full_range: self.full_range,
            chroma444: self.target.chroma444,
        }
    }

    fn rate_control_buffers(&self, buffers: &mut Buffers) -> Result<(), String> {
        let mut rc: VAMisc<VAEncMiscParameterRateControl> = zeroed();
        rc.r#type = VAEncMiscParameterTypeRateControl;
        rc.param.bits_per_second = self.bitrate;
        rc.param.target_percentage = if self.target.rate_control == VA_RC_CBR {
            100
        } else {
            90
        };
        rc.param.window_size = 1000;
        // 0 leaves the driver's own limit.
        rc.param.max_qp = self.max_qp.unwrap_or(0);
        VAEncMiscParameterRateControl_rc_flags::disable_frame_skip.set(&mut rc.param.rc_flags, 1);
        buffers.add(self.context, VAEncMiscParameterBufferType, &rc)?;
        let vbv = gpu::vbv_bits(self.bitrate, self.fps);
        let mut hrd: VAMisc<VAEncMiscParameterHRD> = zeroed();
        hrd.r#type = VAEncMiscParameterTypeHRD;
        hrd.param.buffer_size = vbv;
        hrd.param.initial_buffer_fullness = vbv / 4 * 3;
        buffers.add(self.context, VAEncMiscParameterBufferType, &hrd)?;
        let mut rate: VAMisc<VAEncMiscParameterFrameRate> = zeroed();
        rate.r#type = VAEncMiscParameterTypeFrameRate;
        rate.param.framerate = self.fps | (1 << 16);
        buffers.add(self.context, VAEncMiscParameterBufferType, &rate)
    }

    fn h264_buffers(&self, idr: bool, buffers: &mut Buffers) -> Result<(), String> {
        let ctx = self.context;
        let reference = self.recon[self.current ^ 1];
        let (mbs_w, mbs_h) = (self.coded_width / 16, self.coded_height / 16);
        if idr {
            let mut seq: VAEncSequenceParameterBufferH264 = zeroed();
            seq.level_idc = self.level_idc;
            seq.intra_period = INTRA_PERIOD;
            seq.intra_idr_period = INTRA_PERIOD;
            seq.ip_period = 1;
            seq.bits_per_second = self.bitrate;
            seq.max_num_ref_frames = 1;
            seq.picture_width_in_mbs = mbs_w as u16;
            seq.picture_height_in_mbs = mbs_h as u16;
            {
                use VAEncSequenceParameterBufferH264_seq_fields as f;
                let w = &mut seq.seq_fields;
                f::chroma_format_idc.set(w, 1);
                f::frame_mbs_only_flag.set(w, 1);
                f::direct_8x8_inference_flag.set(w, 1);
                f::log2_max_frame_num_minus4.set(w, headers::LOG2_MAX_FRAME_NUM - 4);
                f::pic_order_cnt_type.set(w, 0);
                f::log2_max_pic_order_cnt_lsb_minus4.set(w, headers::LOG2_MAX_POC_LSB - 4);
            }
            if self.coded_width != self.width || self.coded_height != self.height {
                seq.frame_cropping_flag = 1;
                seq.frame_crop_right_offset = (self.coded_width - self.width) / 2;
                seq.frame_crop_bottom_offset = (self.coded_height - self.height) / 2;
            }
            seq.vui_parameters_present_flag = 1;
            {
                use VAEncSequenceParameterBufferH264_vui_fields as f;
                let w = &mut seq.vui_fields;
                f::timing_info_present_flag.set(w, 1);
                f::bitstream_restriction_flag.set(w, 1);
                f::motion_vectors_over_pic_boundaries_flag.set(w, 1);
                f::log2_max_mv_length_horizontal.set(w, 15);
                f::log2_max_mv_length_vertical.set(w, 15);
            }
            seq.num_units_in_tick = 1;
            seq.time_scale = self.fps * 2;
            buffers.add(ctx, VAEncSequenceParameterBufferType, &seq)?;
        }
        if idr || self.rc_dirty {
            self.rate_control_buffers(buffers)?;
        }

        let mut refs = [invalid_h264_picture(); 16];
        let mut ref0 = invalid_h264_picture();
        if !idr {
            ref0.picture_id = reference;
            ref0.frame_idx = (self.frame_num + 255) & 255;
            ref0.flags = VA_PICTURE_H264_SHORT_TERM_REFERENCE;
            ref0.TopFieldOrderCnt = (self.poc as i32) - 2;
            ref0.BottomFieldOrderCnt = ref0.TopFieldOrderCnt;
            refs[0] = ref0;
        }
        let mut pic: VAEncPictureParameterBufferH264 = zeroed();
        pic.CurrPic.picture_id = self.recon[self.current];
        pic.CurrPic.frame_idx = self.frame_num;
        pic.CurrPic.TopFieldOrderCnt = self.poc as i32;
        pic.CurrPic.BottomFieldOrderCnt = self.poc as i32;
        pic.ReferenceFrames = refs;
        pic.coded_buf = self.coded;
        pic.frame_num = self.frame_num as u16;
        pic.pic_init_qp = 26;
        {
            use VAEncPictureParameterBufferH264_pic_fields as f;
            let w = &mut pic.pic_fields;
            f::idr_pic_flag.set(w, u32::from(idr));
            f::reference_pic_flag.set(w, 1);
            f::entropy_coding_mode_flag.set(
                w,
                u32::from(self.target.avc != AvcProfile::ConstrainedBaseline),
            );
            f::transform_8x8_mode_flag.set(w, u32::from(self.target.avc == AvcProfile::High));
            f::deblocking_filter_control_present_flag.set(w, 1);
        }
        buffers.add(ctx, VAEncPictureParameterBufferType, &pic)?;

        let stream = self.avc_stream();
        if idr && self.target.packed & VA_ENC_PACKED_HEADER_SEQUENCE != 0 {
            let sets = headers::avc_parameter_sets(&stream);
            buffers.packed(
                ctx,
                VAEncPackedHeaderSequence as u32,
                &sets,
                sets.len() as u32 * 8,
            )?;
        }
        if self.target.packed & VA_ENC_PACKED_HEADER_SLICE != 0 {
            let (bytes, bits) = headers::avc_slice_header(
                &stream,
                idr,
                self.frame_num,
                self.idr_count.wrapping_sub(1) & 0xffff,
                self.poc & 0xff,
            );
            buffers.packed(ctx, VAEncPackedHeaderSlice as u32, &bytes, bits)?;
        }

        let mut slice: VAEncSliceParameterBufferH264 = zeroed();
        slice.num_macroblocks = mbs_w * mbs_h;
        slice.macroblock_info = VA_INVALID_ID;
        slice.slice_type = if idr { 2 } else { 0 };
        slice.idr_pic_id = (self.idr_count.wrapping_sub(1) & 0xffff) as u16;
        slice.pic_order_cnt_lsb = (self.poc & 0xff) as u16;
        slice.RefPicList0 = [invalid_h264_picture(); 32];
        slice.RefPicList1 = [invalid_h264_picture(); 32];
        if !idr {
            slice.RefPicList0[0] = ref0;
        }
        buffers.add(ctx, VAEncSliceParameterBufferType, &slice)
    }

    fn hevc_buffers(&self, idr: bool, buffers: &mut Buffers) -> Result<(), String> {
        let ctx = self.context;
        let tools = self.target.tools;
        let reference = self.recon[self.current ^ 1];
        if idr {
            let mut seq: VAEncSequenceParameterBufferHEVC = zeroed();
            // Main, or format range extensions (Main 4:4:4 10).
            seq.general_profile_idc = if self.target.chroma444 { 4 } else { 1 };
            seq.general_level_idc = self.level_idc;
            seq.intra_period = INTRA_PERIOD;
            seq.intra_idr_period = INTRA_PERIOD;
            seq.ip_period = 1;
            seq.bits_per_second = self.bitrate;
            seq.pic_width_in_luma_samples = self.coded_width as u16;
            seq.pic_height_in_luma_samples = self.coded_height as u16;
            {
                use VAEncSequenceParameterBufferHEVC_seq_fields as f;
                let w = &mut seq.seq_fields;
                let (chroma, depth) = if self.target.chroma444 {
                    (3, 2)
                } else {
                    (1, 0)
                };
                f::chroma_format_idc.set(w, chroma);
                f::bit_depth_luma_minus8.set(w, depth);
                f::bit_depth_chroma_minus8.set(w, depth);
                f::amp_enabled_flag.set(w, u32::from(tools.amp));
                f::sample_adaptive_offset_enabled_flag.set(w, u32::from(tools.sao));
                f::sps_temporal_mvp_enabled_flag.set(w, u32::from(tools.temporal_mvp));
                f::strong_intra_smoothing_enabled_flag
                    .set(w, u32::from(tools.strong_intra_smoothing));
                f::low_delay_seq.set(w, 1);
            }
            seq.log2_min_luma_coding_block_size_minus3 = tools.log2_min_cb_minus3 as u8;
            seq.log2_diff_max_min_luma_coding_block_size = tools.log2_diff_max_min_cb as u8;
            seq.log2_min_transform_block_size_minus2 = tools.log2_min_tb_minus2 as u8;
            seq.log2_diff_max_min_transform_block_size = tools.log2_diff_max_min_tb as u8;
            seq.max_transform_hierarchy_depth_inter = tools.depth_inter as u8;
            seq.max_transform_hierarchy_depth_intra = tools.depth_intra as u8;
            seq.vui_parameters_present_flag = 1;
            VAEncSequenceParameterBufferHEVC_vui_fields::vui_timing_info_present_flag
                .set(&mut seq.vui_fields, 1);
            seq.vui_num_units_in_tick = 1;
            seq.vui_time_scale = self.fps;
            buffers.add(ctx, VAEncSequenceParameterBufferType, &seq)?;
        }
        if idr || self.rc_dirty {
            self.rate_control_buffers(buffers)?;
        }

        let mut ref0 = invalid_hevc_picture();
        if !idr {
            ref0.picture_id = reference;
            ref0.pic_order_cnt = self.poc as i32 - 1;
            ref0.flags = VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE;
        }
        let mut pic: VAEncPictureParameterBufferHEVC = zeroed();
        pic.decoded_curr_pic.picture_id = self.recon[self.current];
        pic.decoded_curr_pic.pic_order_cnt = self.poc as i32;
        pic.reference_frames = [invalid_hevc_picture(); 15];
        if !idr {
            pic.reference_frames[0] = ref0;
        }
        pic.coded_buf = self.coded;
        pic.collocated_ref_pic_index = if !idr && tools.temporal_mvp { 0 } else { 0xff };
        pic.pic_init_qp = 26;
        pic.nal_unit_type = if idr { 19 } else { 1 };
        {
            use VAEncPictureParameterBufferHEVC_pic_fields as f;
            let w = &mut pic.pic_fields;
            f::idr_pic_flag.set(w, u32::from(idr));
            f::coding_type.set(w, if idr { 1 } else { 2 });
            f::reference_pic_flag.set(w, 1);
            f::sign_data_hiding_enabled_flag.set(w, u32::from(tools.sign_data_hiding));
            f::constrained_intra_pred_flag.set(w, u32::from(tools.constrained_intra_pred));
            f::transform_skip_enabled_flag.set(w, u32::from(tools.transform_skip));
            f::cu_qp_delta_enabled_flag.set(w, u32::from(tools.cu_qp_delta));
        }
        buffers.add(ctx, VAEncPictureParameterBufferType, &pic)?;

        let stream = self.hevc_stream();
        if idr && self.target.packed & VA_ENC_PACKED_HEADER_SEQUENCE != 0 {
            let sets = headers::hevc_parameter_sets(&stream);
            buffers.packed(
                ctx,
                VAEncPackedHeaderSequence as u32,
                &sets,
                sets.len() as u32 * 8,
            )?;
        }
        if self.target.packed & VA_ENC_PACKED_HEADER_SLICE != 0 {
            let (bytes, bits) = headers::hevc_slice_header(&stream, idr, self.poc & 0xff);
            buffers.packed(ctx, VAEncPackedHeaderSlice as u32, &bytes, bits)?;
        }

        let ctu = tools.ctu_size();
        let slice_type = headers::hevc_slice_type(&tools, idr);
        let mut slice: VAEncSliceParameterBufferHEVC = zeroed();
        slice.num_ctu_in_slice = self.coded_width.div_ceil(ctu) * self.coded_height.div_ceil(ctu);
        slice.slice_type = slice_type as u8;
        slice.ref_pic_list0 = [invalid_hevc_picture(); 15];
        slice.ref_pic_list1 = [invalid_hevc_picture(); 15];
        if !idr {
            slice.ref_pic_list0[0] = ref0;
            if slice_type == 0 {
                slice.ref_pic_list1[0] = ref0;
            }
        }
        slice.max_num_merge_cand = 5;
        {
            use VAEncSliceParameterBufferHEVC_slice_fields as f;
            let w = &mut slice.slice_fields;
            f::last_slice_of_pic_flag.set(w, 1);
            f::slice_sao_luma_flag.set(w, u32::from(tools.sao));
            f::slice_sao_chroma_flag.set(w, u32::from(tools.sao));
            f::slice_temporal_mvp_enabled_flag.set(w, u32::from(!idr && tools.temporal_mvp));
            f::collocated_from_l0_flag.set(w, 1);
        }
        buffers.add(ctx, VAEncSliceParameterBufferType, &slice)
    }

    /// Encodes one picture; `Ok(false)` when it was skipped (a GPU picture that could neither
    /// be imported nor read back).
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
        // Pixels from memory into the input surface: GPU conversion, or the CPU if that fails.
        if !uploaded && (self.vpp.is_none() || self.upload_vpp(frame).is_err()) {
            self.drop_vpp();
            self.upload_cpu(frame)?;
        }

        let idr = force_idr || !self.has_reference;
        if idr {
            self.frame_num = 0;
            self.poc = 0;
            self.idr_count = self.idr_count.wrapping_add(1);
        }
        let dpy = self.display.dpy;
        let libs = Arc::clone(&self.display.libs);
        let mut buffers = Buffers {
            libs: &libs,
            dpy,
            ids: Vec::new(),
        };
        match self.target.codec {
            Codec::H264 => self.h264_buffers(idr, &mut buffers)?,
            Codec::Hevc => self.hevc_buffers(idr, &mut buffers)?,
        }
        self.run_picture(self.context, self.input, &mut buffers.ids)?;
        // SAFETY: the input surface belongs to dpy.
        libs.check(
            unsafe { (libs.sync_surface)(dpy, self.input) },
            "vaSyncSurface",
        )?;
        drop(buffers);

        out.data.clear();
        let mut segment: *mut c_void = std::ptr::null_mut();
        // SAFETY: the coded buffer belongs to dpy; segment is an out pointer.
        libs.check(
            unsafe { (libs.map_buffer)(dpy, self.coded, &mut segment) },
            "vaMapBuffer(coded)",
        )?;
        let mut count = 0;
        let mut next = segment as *const VACodedBufferSegment;
        while !next.is_null() && count < 64 {
            // SAFETY: a mapped coded buffer is a list of segments, each with `size` bytes at
            // `buf`, valid until the buffer is unmapped.
            unsafe {
                let s = &*next;
                if !s.buf.is_null() && s.size > 0 {
                    out.data.extend_from_slice(std::slice::from_raw_parts(
                        s.buf as *const u8,
                        s.size as usize,
                    ));
                }
                next = s.next as *const VACodedBufferSegment;
            }
            count += 1;
        }
        // SAFETY: mapped above.
        libs.check(
            unsafe { (libs.unmap_buffer)(dpy, self.coded) },
            "vaUnmapBuffer(coded)",
        )?;
        if out.data.is_empty() {
            return Err("the driver returned an empty picture".into());
        }
        if idr {
            self.parameter_sets
                .complete_key_frame(self.target.codec, &mut out.data)?;
        }
        out.key_frame = idr;

        self.rc_dirty = false;
        self.idr_next = false;
        self.has_reference = true;
        self.current ^= 1;
        self.frame_num = (self.frame_num + 1) & 255;
        self.poc = match self.target.codec {
            Codec::H264 => (self.poc + 2) & 255,
            Codec::Hevc => (self.poc + 1) & 255,
        };
        Ok(true)
    }
}

/// Distance between I pictures told to the driver's rate control. Pictures are only ever I
/// when asked for, so this just needs to be long.
const INTRA_PERIOD: u32 = 3600;

impl EncoderBackend for VaEncoder {
    fn name(&self) -> &str {
        &self.name
    }

    fn codec(&self) -> Codec {
        self.target.codec
    }

    fn encode(
        &mut self,
        frame: &PixelBuffer,
        force_idr: bool,
        out: &mut EncodedUnit,
    ) -> Result<bool, BackendError> {
        match self.encode_frame(frame, force_idr, out) {
            Ok(produced) => Ok(produced),
            Err(e) => {
                // The next frame (if any) must not reference a picture that failed.
                self.has_reference = false;
                Err(BackendError::Failed(format!("{}: {e}", self.name)))
            }
        }
    }

    fn set_bitrate(&mut self, bps: u32) -> Result<(), BackendError> {
        if bps > 0 && bps != self.bitrate {
            self.bitrate = bps;
            self.rc_dirty = true;
        }
        Ok(())
    }

    fn set_fps(&mut self, fps: u32) -> Result<(), BackendError> {
        if fps > 0 && fps != self.fps {
            self.fps = fps;
            self.rc_dirty = true;
        }
        Ok(())
    }

    fn set_max_qp(&mut self, qp: Option<u32>) -> Result<(), BackendError> {
        if qp != self.max_qp {
            self.max_qp = qp;
            self.rc_dirty = true;
        }
        Ok(())
    }

    fn full_range(&self) -> bool {
        self.full_range
    }

    fn chroma444(&self) -> bool {
        self.target.chroma444
    }

    fn takes_gpu_picture(&self, frame: &PixelBuffer) -> bool {
        let Some(gpu) = frame.dmabuf() else {
            return false;
        };
        let on_this_gpu = match (gpu.device, self.node_device) {
            (Some(theirs), Some(ours)) => dmabuf::same_gpu(theirs, ours),
            (Some(_), None) => false,
            (None, _) => self.only_gpu,
        };
        !self.import_failed
            && self.vpp.is_some()
            && !self.target.chroma444
            && dmabuf::rgb_swapped(gpu.fourcc).is_some()
            && dmabuf::layout_allowed(gpu.fourcc, gpu.modifier)
            && on_this_gpu
    }
}

impl Drop for VaEncoder {
    fn drop(&mut self) {
        self.release();
    }
}

/// What the VA-API side imports as DMA-BUF pictures; see `dmabuf::import_caps`. Waits at most
/// the probe timeout for a driver that hangs.
pub(crate) fn dmabuf_import_caps() -> Result<ImportCaps, String> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("va-dmabuf-probe".into())
        .spawn(move || {
            let _ = tx.send(import_caps_with(&VaSystem::host(), "libgbm.so.1"));
        })
        .map_err(|e| format!("VA-API DMA-BUF probe: {e}"))?;
    rx.recv_timeout(gpu::PROBE_TIMEOUT)
        .unwrap_or_else(|_| Err("VA-API did not answer the DMA-BUF import probe".into()))
}

/// DRM format modifiers of Intel (i915) layouts, best first.
const I915_FORMAT_MOD_4_TILED: u64 = 0x0100_0000_0000_0009;
const I915_FORMAT_MOD_Y_TILED: u64 = 0x0100_0000_0000_0002;
const I915_FORMAT_MOD_X_TILED: u64 = 0x0100_0000_0000_0001;
/// PCI vendor id of Intel.
const INTEL_PCI_VENDOR: u32 = 0x8086;

/// Size of the test pictures the probe imports.
const PROBE_SIZE: u32 = 64;

/// A video processor writing a small NV12 surface, for the import probe.
struct ProbeVpp<'a> {
    display: &'a Display,
    config: u32,
    target: u32,
    context: u32,
}

impl<'a> ProbeVpp<'a> {
    fn new(display: &'a Display) -> Result<ProbeVpp<'a>, String> {
        let libs = &display.libs;
        let dpy = display.dpy;
        let mut p = ProbeVpp {
            display,
            config: VA_INVALID_ID,
            target: VA_INVALID_ID,
            context: VA_INVALID_ID,
        };
        // SAFETY: no attributes; config is an out pointer.
        let st = unsafe {
            (libs.create_config)(
                dpy,
                VAProfileNone,
                VAEntrypointVideoProc,
                std::ptr::null_mut(),
                0,
                &mut p.config,
            )
        };
        libs.check(st, "vaCreateConfig(VideoProc)")?;
        let mut attrib = VASurfaceAttrib {
            r#type: VASurfaceAttribPixelFormat,
            flags: VA_SURFACE_ATTRIB_SETTABLE,
            value: VAGenericValue {
                r#type: VAGenericValueTypeInteger,
                value: VAGenericValueUnion {
                    i: VA_FOURCC_NV12 as i32,
                },
            },
        };
        // SAFETY: one surface id out; attrib is live.
        let st = unsafe {
            (libs.create_surfaces)(
                dpy,
                VA_RT_FORMAT_YUV420,
                PROBE_SIZE,
                PROBE_SIZE,
                &mut p.target,
                1,
                &mut attrib,
                1,
            )
        };
        libs.check(st, "vaCreateSurfaces(NV12)")?;
        let mut targets = [p.target];
        // SAFETY: the render target list is live.
        let st = unsafe {
            (libs.create_context)(
                dpy,
                p.config,
                PROBE_SIZE as c_int,
                PROBE_SIZE as c_int,
                VA_PROGRESSIVE as c_int,
                targets.as_mut_ptr(),
                1,
                &mut p.context,
            )
        };
        libs.check(st, "vaCreateContext(VideoProc)")?;
        Ok(p)
    }

    /// Whether a buffer of this layout imports and converts.
    fn imports(&self, gbm: &Arc<GbmDevice>, fourcc: u32, modifier: u64) -> bool {
        let Ok(buffer) = gbm.allocate(PROBE_SIZE, PROBE_SIZE, fourcc, &[modifier]) else {
            return false;
        };
        if buffer.modifier != modifier {
            return false;
        }
        let Ok(planes) = buffer.export() else {
            return false;
        };
        let display = self.display;
        let size = (PROBE_SIZE, PROBE_SIZE);
        let Ok(mut surface) =
            import_dmabuf(display, PROBE_SIZE, PROBE_SIZE, fourcc, modifier, &planes)
        else {
            return false;
        };
        let libs = &display.libs;
        let converted = vpp_blit(
            display,
            self.context,
            surface,
            size,
            self.target,
            size,
            false,
        )
        .and_then(|()| {
            // SAFETY: the target belongs to the display.
            let st = unsafe { (libs.sync_surface)(display.dpy, self.target) };
            libs.check(st, "vaSyncSurface")
        });
        // SAFETY: imported above, no context's target, destroyed once.
        unsafe { (libs.destroy_surfaces)(display.dpy, &mut surface, 1) };
        converted.is_ok()
    }
}

impl Drop for ProbeVpp<'_> {
    fn drop(&mut self) {
        let libs = &self.display.libs;
        let dpy = self.display.dpy;
        // SAFETY: each object was created on dpy and is destroyed once, the context first.
        unsafe {
            if self.context != VA_INVALID_ID {
                (libs.destroy_context)(dpy, self.context);
            }
            if self.target != VA_INVALID_ID {
                (libs.destroy_surfaces)(dpy, &mut self.target, 1);
            }
            if self.config != VA_INVALID_ID {
                (libs.destroy_config)(dpy, self.config);
            }
        }
    }
}

/// [`dmabuf_import_caps`] on `sys` with the GBM library `gbm_library`: the first display that
/// encodes and has a video processor, and the layouts a test buffer allocated by GBM on its
/// node imports in and converts from.
pub(crate) fn import_caps_with(sys: &VaSystem, gbm_library: &str) -> Result<ImportCaps, String> {
    if sys.nodes.is_empty() {
        return Err("VA-API: no GPU render node (/dev/dri/renderD*)".into());
    }
    let libs = Arc::new(VaLibs::load(sys).map_err(|e| format!("VA-API: {e}"))?);
    let (displays, _) = displays(&libs, sys);
    let encodes = |d: &Display| {
        [Codec::H264, Codec::Hevc]
            .into_iter()
            .any(|c| !targets(d, c, AvcProfile::High, false).is_empty())
    };
    let display = displays
        .into_iter()
        .find(|d| {
            encodes(d)
                && d.entrypoints(VAProfileNone)
                    .contains(&VAEntrypointVideoProc)
        })
        .ok_or("VA-API: no render node both encodes and has a video processor")?;
    let node = display.node.clone();
    let vendor = sys
        .nodes
        .iter()
        .find(|(p, _)| *p == node)
        .and_then(|(_, v)| *v);
    let candidates: &[u64] = if vendor == Some(INTEL_PCI_VENDOR) {
        &[
            I915_FORMAT_MOD_4_TILED,
            I915_FORMAT_MOD_Y_TILED,
            I915_FORMAT_MOD_X_TILED,
            DRM_FORMAT_MOD_LINEAR,
        ]
    } else {
        &[DRM_FORMAT_MOD_LINEAR]
    };
    let gbm = GbmDevice::open_with(gbm_library, &node)
        .map_err(|e| format!("VA-API DMA-BUF import: {e}"))?;
    let vpp = ProbeVpp::new(&display).map_err(|e| format!("VA-API DMA-BUF import: {e}"))?;
    let mut formats = Vec::new();
    for fourcc in [DRM_FORMAT_XRGB8888, DRM_FORMAT_XBGR8888] {
        let mods: Vec<u64> = candidates
            .iter()
            .copied()
            .filter(|m| vpp.imports(&gbm, fourcc, *m))
            .collect();
        if !mods.is_empty() {
            formats.push((fourcc, mods));
        }
    }
    drop(vpp);
    if formats.is_empty() {
        return Err(format!(
            "VA-API on {} imports no DMA-BUF layout it was offered",
            node.display()
        ));
    }
    let device = dmabuf::device_of(&node)
        .ok_or_else(|| format!("VA-API: {} has no device number", node.display()))?;
    let list: Vec<String> = formats
        .iter()
        .map(|(f, mods)| {
            let mods: Vec<String> = mods.iter().map(|m| format!("{m:#x}")).collect();
            let name = String::from_utf8_lossy(&f.to_le_bytes()).into_owned();
            format!("{name} [{}]", mods.join(", "))
        })
        .collect();
    eprintln!(
        "VA-API ({}) imports DMA-BUF pictures on {}: {}",
        display.short_vendor(),
        node.display(),
        list.join(", ")
    );
    Ok(ImportCaps {
        node,
        device,
        formats,
        only_gpu: sys.nodes.len() == 1,
    })
}
