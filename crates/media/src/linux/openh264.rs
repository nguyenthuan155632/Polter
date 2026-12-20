//! Software H.264 through the system's libopenh264, loaded at run time.
//!
//! The library's C ABI is declared here by hand. Releases differ in three structs:
//! - `SEncParamExt` grew at its end in 2.3.0 (`bFixRCOverShoot`, `iIdrBitrateRatio`) and in
//!   2.6.0 (`bPsnrY/U/V`). Only the shared prefix is declared; the struct lives in a larger
//!   zeroed buffer that the library fills with `GetDefaultParams`, so every tail is covered.
//! - `SLayerBSInfo` gained `rPsnr[3]` in 2.6.0, which changes the stride of the layer array in
//!   `SFrameBSInfo`. Both layouts are declared and picked from `WelsGetCodecVersionEx`.
//! - `SSourcePicture` gained three trailing bools in 2.6.0; the larger layout is always passed
//!   (with them false), older releases never read past their own end.
//!
//! Sonames: .6 is 2.1.1 to 2.3.0, .7 is 2.3.1 to 2.5.x, .8 is 2.6.0 and later.

use std::ffi::{c_float, c_int, c_uint, c_void, CStr, CString};
use std::sync::OnceLock;

use super::backend::{
    BackendError, BackendKind, Capabilities, Codec, EncodedUnit, EncoderBackend, OpenParams, I420,
};
use crate::limits::{H264Level, H264Profile, ProfileLevel};
use crate::pixel::PixelBuffer;

/// The backend entry for `backend::all_backends`.
pub(crate) const KIND: BackendKind = BackendKind {
    name: "openh264",
    probe,
    open,
};

/// Where the library comes from, for the error text.
pub(crate) const MISSING: &str = "libopenh264 not found (tried libopenh264.so.8, .7, .6): \
     install libopenh264-8 or libopenh264-7 (Debian/Ubuntu: apt install libopenh264-7, older \
     releases libopenh264-6), openh264 (Fedora, from the fedora-cisco-openh264 repository) or \
     openh264 (Arch)";

const SONAMES: [&str; 6] = [
    "libopenh264.so.8",
    "libopenh264.so.7",
    "libopenh264.so.6",
    "libopenh264.so.2.6.0",
    "libopenh264.so.2.4.1",
    "libopenh264.so",
];

/// Largest picture accepted: level 5.2's frame size limit (36864 macroblocks) and 4096 wide,
/// the encoder's own checks; it refuses bigger pictures at initialisation.
const MAX_WIDTH: u32 = 4096;
const MAX_HEIGHT: u32 = 4096;
const MAX_MACROBLOCKS: u32 = 36_864;

// ---------------------------------------------------------------------------------------------
// C ABI (codec_api.h, codec_app_def.h, codec_def.h)

const MAX_SPATIAL_LAYER_NUM: usize = 4;
const MAX_LAYER_NUM_OF_FRAME: usize = 128;
/// `(MAX_NAL_UNITS_IN_LAYER - SAVED_NALUNIT_NUM_TMP) / 3` = (128 - 21) / 3.
const MAX_SLICES_NUM_TMP: usize = 35;

const SCREEN_CONTENT_REAL_TIME: c_int = 1;
const RC_BITRATE_MODE: c_int = 1;
const CONSTANT_ID: c_int = 0;
const SM_SINGLE_SLICE: c_int = 0;
const SM_FIXEDSLCNUM_SLICE: c_int = 1;
const VIDEO_FORMAT_I420: c_int = 23;
const SPATIAL_LAYER_0: c_int = 0;
const SPATIAL_LAYER_ALL: c_int = 4;
const LOW_COMPLEXITY: c_int = 0;

const ENCODER_OPTION_FRAME_RATE: c_int = 4;
const ENCODER_OPTION_BITRATE: c_int = 5;
const ENCODER_OPTION_MAX_BITRATE: c_int = 6;
const ENCODER_OPTION_TRACE_LEVEL: c_int = 25;
const WELS_LOG_ERROR: c_int = 1;

const FRAME_TYPE_INVALID: c_int = 0;
const FRAME_TYPE_IDR: c_int = 1;
const FRAME_TYPE_SKIP: c_int = 4;

#[repr(C)]
#[derive(Clone, Copy)]
struct SliceArgument {
    slice_mode: c_int,
    slice_num: c_uint,
    slice_mb_num: [c_uint; MAX_SLICES_NUM_TMP],
    slice_size_constraint: c_uint,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SpatialLayerConfig {
    video_width: c_int,
    video_height: c_int,
    frame_rate: c_float,
    spatial_bitrate: c_int,
    max_spatial_bitrate: c_int,
    profile_idc: c_int,
    level_idc: c_int,
    d_layer_qp: c_int,
    slice_argument: SliceArgument,
    video_signal_type_present: bool,
    video_format: u8,
    full_range: bool,
    color_description_present: bool,
    color_primaries: u8,
    transfer_characteristics: u8,
    color_matrix: u8,
    aspect_ratio_present: bool,
    aspect_ratio: c_int,
    aspect_ratio_ext_width: u16,
    aspect_ratio_ext_height: u16,
}

/// `SEncParamExt` up to `bIsLosslessLink`, the part shared by every supported release.
#[repr(C)]
struct EncParamExt {
    usage_type: c_int,
    pic_width: c_int,
    pic_height: c_int,
    target_bitrate: c_int,
    rc_mode: c_int,
    max_frame_rate: c_float,
    temporal_layer_num: c_int,
    spatial_layer_num: c_int,
    spatial_layers: [SpatialLayerConfig; MAX_SPATIAL_LAYER_NUM],
    complexity_mode: c_int,
    intra_period: c_uint,
    num_ref_frame: c_int,
    sps_pps_id_strategy: c_int,
    prefix_nal_adding_ctrl: bool,
    enable_ssei: bool,
    simulcast_avc: bool,
    padding_flag: c_int,
    entropy_coding_mode_flag: c_int,
    enable_frame_skip: bool,
    max_bitrate: c_int,
    max_qp: c_int,
    min_qp: c_int,
    max_nal_size: c_uint,
    enable_long_term_reference: bool,
    ltr_ref_num: c_int,
    ltr_mark_period: c_uint,
    multiple_thread_idc: u16,
    use_load_balancing: bool,
    loop_filter_disable_idc: c_int,
    loop_filter_alpha_c0_offset: c_int,
    loop_filter_beta_offset: c_int,
    enable_denoise: bool,
    enable_background_detection: bool,
    enable_adaptive_quant: bool,
    enable_frame_cropping_flag: bool,
    enable_scene_change_detect: bool,
    is_lossless_link: bool,
}

/// Zeroed storage for `SEncParamExt` with room for the fields later releases append.
#[repr(C, align(8))]
struct EncParamStorage([u8; 4096]);

const _: () = assert!(size_of::<EncParamExt>() + 64 <= size_of::<EncParamStorage>());

/// `SSourcePicture` as of 2.6.0.
#[repr(C)]
struct SourcePicture {
    color_format: c_int,
    stride: [c_int; 4],
    data: [*mut u8; 4],
    pic_width: c_int,
    pic_height: c_int,
    time_stamp: i64,
    psnr_y: bool,
    psnr_u: bool,
    psnr_v: bool,
}

/// `SLayerBSInfo` before 2.6.0.
#[repr(C)]
#[derive(Clone, Copy)]
struct LayerBsInfoV1 {
    temporal_id: u8,
    spatial_id: u8,
    quality_id: u8,
    frame_type: c_int,
    layer_type: u8,
    sub_seq_id: c_int,
    nal_count: c_int,
    nal_length_in_byte: *mut c_int,
    bs_buf: *mut u8,
}

/// `SLayerBSInfo` from 2.6.0.
#[repr(C)]
#[derive(Clone, Copy)]
struct LayerBsInfoV2 {
    base: LayerBsInfoV1,
    psnr: [c_float; 3],
}

#[repr(C)]
struct FrameBsInfo<L> {
    layer_num: c_int,
    layer_info: [L; MAX_LAYER_NUM_OF_FRAME],
    frame_type: c_int,
    frame_size_in_bytes: c_int,
    time_stamp: i64,
}

/// Zeroed storage for either `SFrameBSInfo` layout.
#[repr(C, align(8))]
struct FrameBsStorage([u8; 16384]);

const _: () = assert!(size_of::<FrameBsInfo<LayerBsInfoV2>>() <= size_of::<FrameBsStorage>());

#[repr(C)]
struct BitrateInfo {
    layer: c_int,
    bitrate: c_int,
}

#[repr(C)]
#[derive(Default)]
struct OpenH264Version {
    major: c_uint,
    minor: c_uint,
    revision: c_uint,
    reserved: c_uint,
}

/// `ISVCEncoder` is a pointer to this table. The library is C++: the table is the class's
/// vtable, so `ForceIntraFrame` takes the C++ signature `(bool bIDR, int iLayerId)` and not the
/// shorter one of the C header.
#[repr(C)]
struct EncoderVtbl {
    initialize: unsafe extern "C" fn(*mut Encoder, *const c_void) -> c_int,
    initialize_ext: unsafe extern "C" fn(*mut Encoder, *const EncParamExt) -> c_int,
    get_default_params: unsafe extern "C" fn(*mut Encoder, *mut EncParamExt) -> c_int,
    uninitialize: unsafe extern "C" fn(*mut Encoder) -> c_int,
    encode_frame: unsafe extern "C" fn(*mut Encoder, *const SourcePicture, *mut c_void) -> c_int,
    encode_parameter_sets: unsafe extern "C" fn(*mut Encoder, *mut c_void) -> c_int,
    force_intra_frame: unsafe extern "C" fn(*mut Encoder, bool, c_int) -> c_int,
    set_option: unsafe extern "C" fn(*mut Encoder, c_int, *mut c_void) -> c_int,
    get_option: unsafe extern "C" fn(*mut Encoder, c_int, *mut c_void) -> c_int,
}

/// `ISVCEncoder`: an object whose first word is the vtable pointer.
#[repr(C)]
struct Encoder {
    vtbl: *const EncoderVtbl,
}

struct Library {
    create: unsafe extern "C" fn(*mut *mut Encoder) -> c_int,
    destroy: unsafe extern "C" fn(*mut Encoder),
    version: OpenH264Version,
    soname: &'static str,
}

impl Library {
    /// Whether `SLayerBSInfo` carries `rPsnr` (2.6.0 and later).
    fn layer_info_has_psnr(&self) -> bool {
        (self.version.major, self.version.minor) >= (2, 6)
    }
}

fn library() -> Result<&'static Library, String> {
    static LIB: OnceLock<Result<Library, String>> = OnceLock::new();
    LIB.get_or_init(load).as_ref().map_err(Clone::clone)
}

fn load() -> Result<Library, String> {
    for soname in SONAMES {
        let Ok(name) = CString::new(soname) else {
            continue;
        };
        // SAFETY: valid NUL-terminated name. The library is never closed, so the function
        // pointers taken from it stay valid for the life of the process.
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            continue;
        }
        let sym = |n: &CStr| {
            // SAFETY: valid handle and name.
            let p = unsafe { libc::dlsym(handle, n.as_ptr()) };
            (!p.is_null()).then_some(p)
        };
        let (Some(create), Some(destroy), Some(version)) = (
            sym(c"WelsCreateSVCEncoder"),
            sym(c"WelsDestroySVCEncoder"),
            sym(c"WelsGetCodecVersionEx"),
        ) else {
            continue;
        };
        // SAFETY: the symbols are the C functions of codec_api.h with these prototypes.
        let (create, destroy, version_fn) = unsafe {
            (
                core::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut *mut Encoder) -> c_int>(
                    create,
                ),
                core::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut Encoder)>(destroy),
                core::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut OpenH264Version)>(
                    version,
                ),
            )
        };
        let mut version = OpenH264Version::default();
        // SAFETY: writes one OpenH264Version into a live local.
        unsafe { version_fn(&mut version) };
        if version.major != 2 || version.minor < 1 {
            // 1.x and 2.0 differ in more places than the layouts above cover.
            continue;
        }
        return Ok(Library {
            create,
            destroy,
            version,
            soname,
        });
    }
    Err(MISSING.to_string())
}

/// Version of the loaded library, for logs and tests ("2.4.1 (libopenh264.so.7)").
pub(crate) fn version() -> Result<String, String> {
    let lib = library()?;
    let v = &lib.version;
    Ok(format!(
        "{}.{}.{} ({})",
        v.major, v.minor, v.revision, lib.soname
    ))
}

fn probe() -> Result<Capabilities, String> {
    library()?;
    Ok(Capabilities {
        h264: true,
        hevc: false,
        max_width: MAX_WIDTH,
        max_height: MAX_HEIGHT,
    })
}

/// Whether a picture of this size is within the encoder's limits.
pub(crate) fn fits(width: u32, height: u32) -> bool {
    let mbs = width.div_ceil(16) * height.div_ceil(16);
    width <= MAX_WIDTH && height <= MAX_HEIGHT && mbs <= MAX_MACROBLOCKS
}

fn open(params: &OpenParams) -> Result<Box<dyn EncoderBackend>, BackendError> {
    OpenH264::open(params).map(|e| Box::new(e) as Box<dyn EncoderBackend>)
}

// ---------------------------------------------------------------------------------------------
// Backend

/// H.264 profile_idc and level_idc for a negotiated profile/level at this size and rate.
fn profile_and_level(profile: ProfileLevel, width: u32, height: u32, fps: u32) -> (c_int, c_int) {
    let (profile_idc, level) = match profile {
        ProfileLevel::H264(H264Profile::Baseline, l) => (66, l),
        ProfileLevel::H264(H264Profile::Main, l) => (77, l),
        ProfileLevel::H264(H264Profile::High, l) => (100, l),
        ProfileLevel::HevcMainAuto => (100, H264Level::Auto),
    };
    let level_idc = match level {
        H264Level::L3_0 => 30,
        H264Level::L3_1 => 31,
        H264Level::L3_2 => 32,
        H264Level::L4_0 => 40,
        H264Level::L4_1 => 41,
        H264Level::L4_2 => 42,
        H264Level::L5_0 => 50,
        H264Level::L5_1 => 51,
        H264Level::L5_2 => 52,
        H264Level::Auto => minimum_level(width, height, fps),
    };
    (profile_idc, level_idc)
}

/// Lowest level whose frame size and macroblock rate (Table A-1) hold this stream.
fn minimum_level(width: u32, height: u32, fps: u32) -> c_int {
    let frame = u64::from(width.div_ceil(16)) * u64::from(height.div_ceil(16));
    let rate = frame * u64::from(fps.max(1));
    const LEVELS: [(c_int, u64, u64); 9] = [
        (30, 1_620, 40_500),
        (31, 3_600, 108_000),
        (32, 5_120, 216_000),
        (40, 8_192, 245_760),
        (41, 8_192, 245_760),
        (42, 8_704, 522_240),
        (50, 22_080, 589_824),
        (51, 36_864, 983_040),
        (52, 36_864, 2_073_600),
    ];
    LEVELS
        .iter()
        .find(|(_, f, r)| frame <= *f && rate <= *r)
        .map_or(52, |(l, _, _)| *l)
}

/// Threads (and slices) for a picture size: one per 720p worth of pixels, at most 4.
fn thread_count(width: u32, height: u32) -> u16 {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let by_size = (u64::from(width) * u64::from(height)).div_ceil(1280 * 720);
    by_size.clamp(1, 4).min(cores as u64) as u16
}

/// Highest QP of H.264 (no cap).
const UNCAPPED_QP: c_int = 51;
/// Lowest QP the rate control may choose.
const MIN_QP: c_int = 12;

/// The library's highest QP for a cap (`None`: uncapped), within the rate control's range.
fn qp_cap(qp: Option<u32>) -> c_int {
    qp.map_or(UNCAPPED_QP, |q| q.min(UNCAPPED_QP as u32) as c_int)
        .max(MIN_QP)
}

/// The highest bitrate the rate control may reach over a short window (as the 1.5x data-rate
/// limit on macOS).
fn max_bitrate(bps: u32) -> c_int {
    (u64::from(bps) * 3 / 2).min(c_int::MAX as u64) as c_int
}

struct OpenH264 {
    lib: &'static Library,
    encoder: *mut Encoder,
    width: u32,
    height: u32,
    profile_idc: c_int,
    picture: I420,
    bs: Box<FrameBsStorage>,
    frames: i64,
    /// Encoder clock in milliseconds, advanced by one frame interval per frame.
    clock_ms: f64,
    fps: u32,
    /// Target bitrate in force, so a change knows whether it raises or lowers it.
    bitrate_bps: u32,
    /// The parameters the encoder was initialised with, kept up to date with the bitrate and
    /// rate so it can be initialised again with another QP cap.
    params: Box<EncParamStorage>,
    /// Highest frame QP in force.
    max_qp: c_int,
    /// Highest frame QP asked for; applied at the next key frame (see `set_max_qp`).
    wanted_qp: c_int,
    /// Full range (0-255) pictures, signalled in the VUI.
    full_range: bool,
    name: String,
}

// SAFETY: the encoder object is owned by this value and used from one thread at a time.
unsafe impl Send for OpenH264 {}

fn failed(what: &str, rc: c_int) -> BackendError {
    BackendError::Failed(format!("openh264 {what} returned {rc}"))
}

impl OpenH264 {
    fn vtbl(&self) -> &EncoderVtbl {
        // SAFETY: a live encoder's first word points to its static vtable.
        unsafe { &*(*self.encoder).vtbl }
    }

    fn open(p: &OpenParams) -> Result<OpenH264, BackendError> {
        let lib = library().map_err(BackendError::Unavailable)?;
        if p.codec != Codec::H264 {
            return Err(BackendError::Unsupported(
                "openh264 encodes H.264 only".to_string(),
            ));
        }
        let (width, height) = (p.width + (p.width & 1), p.height + (p.height & 1));
        if !fits(width, height) {
            return Err(BackendError::Unsupported(format!(
                "{width}x{height} is larger than openh264 encodes \
                 ({MAX_WIDTH}x{MAX_HEIGHT}, at most {MAX_MACROBLOCKS} macroblocks)"
            )));
        }
        let mut encoder: *mut Encoder = core::ptr::null_mut();
        // SAFETY: valid out pointer.
        let rc = unsafe { (lib.create)(&mut encoder) };
        if rc != 0 || encoder.is_null() {
            return Err(failed("WelsCreateSVCEncoder", rc));
        }
        let (profile_idc, level_idc) = profile_and_level(p.profile, width, height, p.fps);
        let mut this = OpenH264 {
            lib,
            encoder,
            width,
            height,
            profile_idc,
            picture: I420::default(),
            // SAFETY: an all-zero FrameBsStorage is valid plain bytes.
            bs: unsafe { Box::new_zeroed().assume_init() },
            frames: 0,
            clock_ms: 0.0,
            fps: p.fps.max(1),
            bitrate_bps: p.bitrate_bps,
            // SAFETY: an all-zero EncParamStorage is valid plain bytes; it is boxed so it never
            // moves between `GetDefaultParams` and `InitializeExt`.
            params: unsafe { Box::new_zeroed().assume_init() },
            max_qp: qp_cap(p.max_qp),
            wanted_qp: qp_cap(p.max_qp),
            full_range: p.full_range,
            name: format!("openh264 {}", version().unwrap_or_default()),
        };
        let mut log_level = WELS_LOG_ERROR;
        // SAFETY: live encoder; the option takes a pointer to an int.
        unsafe {
            (this.vtbl().set_option)(
                encoder,
                ENCODER_OPTION_TRACE_LEVEL,
                (&mut log_level as *mut c_int).cast(),
            )
        };
        let param = this.params.0.as_mut_ptr().cast::<EncParamExt>();
        // SAFETY: the storage is larger than the library's SEncParamExt of any release.
        let rc = unsafe { (this.vtbl().get_default_params)(encoder, param) };
        if rc != 0 {
            return Err(failed("GetDefaultParams", rc));
        }
        let e = this.param();
        let threads = thread_count(width, height);
        e.usage_type = SCREEN_CONTENT_REAL_TIME;
        e.pic_width = width as c_int;
        e.pic_height = height as c_int;
        e.target_bitrate = p.bitrate_bps.min(c_int::MAX as u32) as c_int;
        e.rc_mode = RC_BITRATE_MODE;
        e.max_frame_rate = p.fps.max(1) as c_float;
        e.temporal_layer_num = 1;
        e.spatial_layer_num = 1;
        e.complexity_mode = LOW_COMPLEXITY;
        // No periodic IDR; key frames come on request (and from the 240 s refresh upstream).
        e.intra_period = 0;
        e.num_ref_frame = 1;
        e.sps_pps_id_strategy = CONSTANT_ID;
        e.prefix_nal_adding_ctrl = false;
        e.enable_ssei = false;
        e.simulcast_avc = false;
        e.padding_flag = 0;
        e.entropy_coding_mode_flag = c_int::from(profile_idc != 66);
        // Skipping frames after a large key frame stalls the picture for the viewer; the
        // bandwidth estimator lowers the target instead.
        e.enable_frame_skip = false;
        e.max_bitrate = max_bitrate(p.bitrate_bps);
        // Both bounds must be set: with either left at 0, screen content mode narrows the range
        // to 26..35 and the bitrate can then neither fall nor rise far.
        e.max_qp = qp_cap(p.max_qp);
        e.min_qp = MIN_QP;
        e.max_nal_size = 0;
        e.enable_long_term_reference = false;
        e.multiple_thread_idc = threads;
        e.use_load_balancing = false;
        e.enable_denoise = false;
        e.enable_frame_cropping_flag = true;
        let layer = &mut e.spatial_layers[0];
        layer.video_width = width as c_int;
        layer.video_height = height as c_int;
        layer.frame_rate = p.fps.max(1) as c_float;
        layer.spatial_bitrate = e.target_bitrate;
        layer.max_spatial_bitrate = e.max_bitrate;
        layer.profile_idc = profile_idc;
        layer.level_idc = level_idc;
        layer.slice_argument.slice_mode = if threads > 1 {
            SM_FIXEDSLCNUM_SLICE
        } else {
            SM_SINGLE_SLICE
        };
        layer.slice_argument.slice_num = c_uint::from(threads);
        // BT.709, limited range unless asked for full range: what the converter produces and
        // macOS announces.
        layer.video_signal_type_present = true;
        layer.video_format = 5;
        layer.full_range = p.full_range;
        layer.color_description_present = true;
        layer.color_primaries = 1;
        layer.transfer_characteristics = 1;
        layer.color_matrix = 1;
        // SAFETY: live encoder; the parameters stay in the boxed storage for the call.
        let rc = unsafe { (this.vtbl().initialize_ext)(encoder, param) };
        if rc != 0 {
            return Err(failed("InitializeExt", rc));
        }
        Ok(this)
    }

    /// The kept parameters (the prefix every release shares).
    fn param(&mut self) -> &mut EncParamExt {
        // SAFETY: the storage holds an initialised SEncParamExt from `GetDefaultParams`, and is
        // larger than the declared prefix.
        unsafe { &mut *self.params.0.as_mut_ptr().cast::<EncParamExt>() }
    }

    /// Initialises the encoder again with the kept parameters and the wanted QP cap; the next
    /// frame is then an IDR. The library reads its QP range only at initialisation: a cap
    /// changed through `SetOption` is accepted but not applied.
    fn reinitialize(&mut self) -> Result<(), BackendError> {
        let qp = self.wanted_qp;
        self.param().max_qp = qp;
        let param = self.params.0.as_mut_ptr().cast::<EncParamExt>();
        // SAFETY: live encoder, initialised; the parameters stay in the boxed storage.
        let rc = unsafe {
            (self.vtbl().uninitialize)(self.encoder);
            (self.vtbl().initialize_ext)(self.encoder, param)
        };
        if rc != 0 {
            return Err(failed("InitializeExt", rc));
        }
        self.max_qp = qp;
        Ok(())
    }

    fn layers(&self) -> Vec<(*const u8, usize)> {
        fn collect<L: Copy>(
            info: &FrameBsInfo<L>,
            base: impl Fn(&L) -> LayerBsInfoV1,
        ) -> Vec<(*const u8, usize)> {
            let count = (info.layer_num.max(0) as usize).min(MAX_LAYER_NUM_OF_FRAME);
            info.layer_info[..count]
                .iter()
                .map(|l| {
                    let l = base(l);
                    let nals = l.nal_count.max(0) as usize;
                    let len = if l.nal_length_in_byte.is_null() {
                        0
                    } else {
                        // SAFETY: the library fills `nal_count` lengths at this pointer.
                        unsafe { core::slice::from_raw_parts(l.nal_length_in_byte, nals) }
                            .iter()
                            .map(|n| n.max(&0).unsigned_abs() as usize)
                            .sum()
                    };
                    (l.bs_buf.cast_const(), len)
                })
                .collect()
        }
        let raw = self.bs.0.as_ptr();
        if self.lib.layer_info_has_psnr() {
            // SAFETY: the storage holds the 2.6+ layout written by EncodeFrame.
            collect(unsafe { &*raw.cast::<FrameBsInfo<LayerBsInfoV2>>() }, |l| {
                l.base
            })
        } else {
            // SAFETY: the storage holds the pre-2.6 layout written by EncodeFrame.
            collect(unsafe { &*raw.cast::<FrameBsInfo<LayerBsInfoV1>>() }, |l| {
                *l
            })
        }
    }

    fn frame_type(&self) -> c_int {
        let raw = self.bs.0.as_ptr();
        if self.lib.layer_info_has_psnr() {
            // SAFETY: as in `layers`.
            unsafe { (*raw.cast::<FrameBsInfo<LayerBsInfoV2>>()).frame_type }
        } else {
            // SAFETY: as in `layers`.
            unsafe { (*raw.cast::<FrameBsInfo<LayerBsInfoV1>>()).frame_type }
        }
    }
}

impl EncoderBackend for OpenH264 {
    fn name(&self) -> &str {
        &self.name
    }

    fn codec(&self) -> Codec {
        Codec::H264
    }

    fn encode(
        &mut self,
        frame: &PixelBuffer,
        force_idr: bool,
        out: &mut EncodedUnit,
    ) -> Result<bool, BackendError> {
        self.picture.convert_from(frame, self.full_range);
        if (self.picture.width as u32, self.picture.height as u32) != (self.width, self.height) {
            return Err(BackendError::Unsupported(format!(
                "frame is {}x{}, encoder opened for {}x{}",
                frame.width(),
                frame.height(),
                self.width,
                self.height
            )));
        }
        if force_idr && self.wanted_qp != self.max_qp {
            self.reinitialize()?;
        }
        if force_idr {
            // SAFETY: live encoder; -1 applies to all layers.
            let rc = unsafe { (self.vtbl().force_intra_frame)(self.encoder, true, -1) };
            if rc != 0 {
                return Err(failed("ForceIntraFrame", rc));
            }
        }
        let w = self.width as usize;
        let source = SourcePicture {
            color_format: VIDEO_FORMAT_I420,
            stride: [w as c_int, (w / 2) as c_int, (w / 2) as c_int, 0],
            data: [
                self.picture.y.as_mut_ptr(),
                self.picture.u.as_mut_ptr(),
                self.picture.v.as_mut_ptr(),
                core::ptr::null_mut(),
            ],
            pic_width: self.width as c_int,
            pic_height: self.height as c_int,
            // Milliseconds; the rate control measures frame intervals with it.
            time_stamp: self.clock_ms as i64,
            psnr_y: false,
            psnr_u: false,
            psnr_v: false,
        };
        self.frames += 1;
        self.clock_ms += 1000.0 / f64::from(self.fps);
        self.bs.0.fill(0);
        // SAFETY: live encoder; the planes hold a full picture of the opened size; the output
        // storage is larger than either SFrameBSInfo layout.
        let rc = unsafe {
            (self.vtbl().encode_frame)(self.encoder, &source, self.bs.0.as_mut_ptr().cast())
        };
        if rc != 0 {
            return Err(failed("EncodeFrame", rc));
        }
        let frame_type = self.frame_type();
        if frame_type == FRAME_TYPE_SKIP {
            return Ok(false);
        }
        if frame_type == FRAME_TYPE_INVALID {
            return Err(failed("EncodeFrame (invalid frame type)", frame_type));
        }
        out.key_frame = frame_type == FRAME_TYPE_IDR;
        for (buf, len) in self.layers() {
            if !buf.is_null() && len > 0 {
                // SAFETY: the layer's NAL units are contiguous at `buf` for the summed length,
                // valid until the next EncodeFrame call.
                out.data
                    .extend_from_slice(unsafe { core::slice::from_raw_parts(buf, len) });
            }
        }
        if self.profile_idc == 66 {
            mark_constrained_baseline(&mut out.data);
        }
        Ok(!out.data.is_empty())
    }

    fn set_bitrate(&mut self, bps: u32) -> Result<(), BackendError> {
        let target = bps.min(c_int::MAX as u32) as c_int;
        let ceiling = max_bitrate(bps);
        // openh264 checks each layer's bitrate against that layer's own maximum, which a
        // maximum set for all layers does not change: set layer 0's too. The maximum must
        // stay above the target at every step, so it goes first when the rate rises and last
        // when it falls.
        let raise = [
            (ENCODER_OPTION_MAX_BITRATE, SPATIAL_LAYER_0, ceiling),
            (ENCODER_OPTION_MAX_BITRATE, SPATIAL_LAYER_ALL, ceiling),
            (ENCODER_OPTION_BITRATE, SPATIAL_LAYER_ALL, target),
        ];
        let lower = [raise[2], raise[0], raise[1]];
        let steps = if bps >= self.bitrate_bps {
            raise
        } else {
            lower
        };
        for (option, layer, value) in steps {
            let mut info = BitrateInfo {
                layer,
                bitrate: value,
            };
            // SAFETY: live encoder; both options take a pointer to SBitrateInfo.
            let rc = unsafe {
                (self.vtbl().set_option)(
                    self.encoder,
                    option,
                    (&mut info as *mut BitrateInfo).cast(),
                )
            };
            if rc != 0 {
                return Err(failed("SetOption(bitrate)", rc));
            }
        }
        self.bitrate_bps = bps;
        let e = self.param();
        e.target_bitrate = target;
        e.max_bitrate = ceiling;
        e.spatial_layers[0].spatial_bitrate = target;
        e.spatial_layers[0].max_spatial_bitrate = ceiling;
        Ok(())
    }

    fn set_fps(&mut self, fps: u32) -> Result<(), BackendError> {
        let mut rate = fps.max(1) as c_float;
        // SAFETY: live encoder; the option takes a pointer to a float.
        let rc = unsafe {
            (self.vtbl().set_option)(
                self.encoder,
                ENCODER_OPTION_FRAME_RATE,
                (&mut rate as *mut c_float).cast(),
            )
        };
        if rc != 0 {
            return Err(failed("SetOption(frame rate)", rc));
        }
        self.fps = fps.max(1);
        let e = self.param();
        e.max_frame_rate = rate;
        e.spatial_layers[0].frame_rate = rate;
        Ok(())
    }

    /// Kept until the next key frame, where the encoder is initialised again with it: the
    /// library applies a QP range only at initialisation, and a key frame costs nothing extra
    /// there.
    fn set_max_qp(&mut self, qp: Option<u32>) -> Result<(), BackendError> {
        self.wanted_qp = qp_cap(qp);
        Ok(())
    }

    fn full_range(&self) -> bool {
        self.full_range
    }
}

impl Drop for OpenH264 {
    fn drop(&mut self) {
        // SAFETY: the encoder was created by WelsCreateSVCEncoder; it is uninitialised and
        // destroyed exactly once.
        unsafe {
            (self.vtbl().uninitialize)(self.encoder);
            (self.lib.destroy)(self.encoder);
        }
    }
}

/// Sets constraint_set0 and constraint_set1 in each SPS of a Baseline stream: the encoder uses
/// no Baseline-only tools, and browsers negotiate Constrained Baseline (42e0xx).
fn mark_constrained_baseline(annexb: &mut [u8]) {
    let mut i = 0;
    while i + 4 < annexb.len() {
        if annexb[i] == 0 && annexb[i + 1] == 0 && annexb[i + 2] == 1 {
            let nal = i + 3;
            // SPS: header, profile_idc 66, then the constraint flags byte. Setting bits there
            // cannot create a start code or an emulation-prevention pattern.
            if nal + 2 < annexb.len() && annexb[nal] & 0x1f == 7 && annexb[nal + 1] == 66 {
                annexb[nal + 2] |= 0xc0;
            }
            i = nal;
        } else {
            i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_match_the_headers() {
        // Sizes on LP64 (x86_64, aarch64), computed from the release headers.
        assert_eq!(size_of::<SliceArgument>(), 4 + 4 + 35 * 4 + 4);
        assert_eq!(size_of::<SpatialLayerConfig>(), 32 + 152 + 8 + 4 + 4);
        assert_eq!(size_of::<LayerBsInfoV1>(), 40);
        assert_eq!(size_of::<LayerBsInfoV2>(), 56);
        assert_eq!(size_of::<FrameBsInfo<LayerBsInfoV1>>(), 8 + 128 * 40 + 16);
        assert_eq!(size_of::<FrameBsInfo<LayerBsInfoV2>>(), 8 + 128 * 56 + 16);
        assert_eq!(size_of::<SourcePicture>(), 4 + 16 + 4 + 32 + 8 + 8 + 8);
        assert_eq!(core::mem::offset_of!(SourcePicture, data), 24);
        assert_eq!(core::mem::offset_of!(SourcePicture, time_stamp), 64);
        assert_eq!(core::mem::offset_of!(EncParamExt, spatial_layers), 32);
        assert_eq!(
            core::mem::offset_of!(EncParamExt, complexity_mode),
            32 + 4 * 200
        );
    }

    #[test]
    fn levels_and_limits() {
        assert_eq!(minimum_level(1920, 1080, 30), 40);
        assert_eq!(minimum_level(1920, 1080, 60), 42);
        assert_eq!(minimum_level(2560, 1440, 30), 50);
        assert_eq!(minimum_level(2560, 1440, 60), 51);
        assert_eq!(minimum_level(3840, 2160, 60), 52);
        assert!(fits(3840, 2160) && fits(4096, 2304));
        assert!(!fits(5120, 2880) && !fits(4098, 1000));
        let high = ProfileLevel::H264(H264Profile::High, H264Level::L5_1);
        assert_eq!(profile_and_level(high, 640, 480, 30), (100, 51));
        let auto = ProfileLevel::H264(H264Profile::Baseline, H264Level::Auto);
        assert_eq!(profile_and_level(auto, 1280, 720, 30), (66, 31));
    }

    /// Rate changes in both directions, by more than the 1.5x headroom, are accepted (a raise
    /// used to fail against the layer maximum of the previous rate). Needs libopenh264.
    #[test]
    fn bitrate_can_rise_and_fall_far() {
        if library().is_err() {
            eprintln!("libopenh264 not installed: skipped");
            return;
        }
        let params = OpenParams {
            width: 1280,
            height: 720,
            codec: Codec::H264,
            fps: 30,
            bitrate_bps: 3_200_000,
            profile: ProfileLevel::H264(H264Profile::High, H264Level::Auto),
            full_range: false,
            chroma444: false,
            max_qp: None,
        };
        let mut enc = OpenH264::open(&params).expect("open");
        for bps in [
            9_600_000, 14_496_000, 40_000_000, 1_000_000, 500_000, 20_000_000,
        ] {
            enc.set_bitrate(bps)
                .unwrap_or_else(|e| panic!("{bps}: {e:?}"));
        }
    }

    /// A 640x360 picture of fixed noise with a 320x180 block of noise that changes with
    /// `seed`: too busy for a low bitrate, but no scene change.
    fn noise(seed: u32) -> PixelBuffer {
        let (w, h) = (640, 360);
        let mut fixed = 0x9e37_79b9u32;
        let mut moving = seed.wrapping_mul(2_654_435_761) | 1;
        let next = |state: &mut u32| {
            *state ^= *state << 13;
            *state ^= *state >> 17;
            *state ^= *state << 5;
            *state as u8
        };
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let o = (y * w + x) * 4;
                let state = if x < w / 2 && y < h / 2 {
                    &mut moving
                } else {
                    &mut fixed
                };
                px[o] = next(state);
                px[o + 1] = next(state);
                px[o + 2] = next(state);
            }
        }
        PixelBuffer::from_bgrx(w, h, w * 4, std::sync::Arc::new(px))
    }

    /// Slice QP of every frame and whether it was a key frame.
    fn encode_frames(
        enc: &mut OpenH264,
        reader: &mut crate::slice_qp::SliceQpReader,
        seeds: std::ops::Range<u32>,
        idr: &[u32],
    ) -> Vec<(i32, bool)> {
        let mut out = EncodedUnit::default();
        seeds
            .map(|seed| {
                out.data.clear();
                assert!(enc
                    .encode(&noise(seed), idr.contains(&seed), &mut out)
                    .expect("encode"));
                let mut qp = None;
                for nal in crate::slice_qp::annex_b_units(&out.data) {
                    reader.parameter_set(false, nal);
                    qp = qp.or_else(|| reader.slice(false, nal));
                }
                (qp.expect("slice QP"), out.key_frame)
            })
            .collect()
    }

    /// A QP cap asked for mid-stream applies from the next key frame on, and can be lifted
    /// again. Needs libopenh264.
    #[test]
    fn max_qp_applies_at_the_next_key_frame() {
        if library().is_err() {
            eprintln!("libopenh264 not installed: skipped");
            return;
        }
        let params = OpenParams {
            width: 640,
            height: 360,
            codec: Codec::H264,
            fps: 30,
            bitrate_bps: 200_000,
            profile: ProfileLevel::H264(H264Profile::High, H264Level::Auto),
            full_range: false,
            chroma444: false,
            max_qp: None,
        };
        let mut enc = OpenH264::open(&params).expect("open");
        let mut reader = crate::slice_qp::SliceQpReader::new();
        let free = encode_frames(&mut enc, &mut reader, 0..20, &[0]);
        // Asked for mid-stream, the cap waits for the next key frame.
        enc.set_max_qp(Some(30)).expect("cap");
        enc.set_bitrate(150_000).expect("bitrate");
        let waiting = encode_frames(&mut enc, &mut reader, 20..25, &[]);
        let capped = encode_frames(&mut enc, &mut reader, 25..45, &[25]);
        enc.set_max_qp(None).expect("lift");
        let lifted = encode_frames(&mut enc, &mut reader, 45..65, &[45]);
        eprintln!("uncapped {free:?}\ncapped {capped:?}\nlifted {lifted:?}");
        let keys = |frames: &[(i32, bool)]| -> Vec<usize> {
            (0..frames.len()).filter(|&i| frames[i].1).collect()
        };
        assert_eq!(keys(&free), [0]);
        assert!(free[10..].iter().all(|f| f.0 > 30), "{free:?}");
        assert!(waiting.iter().all(|f| f.0 > 30 && !f.1), "{waiting:?}");
        assert_eq!(keys(&capped), [0]);
        assert!(capped.iter().all(|f| f.0 <= 30), "{capped:?}");
        assert_eq!(keys(&lifted), [0]);
        assert!(lifted[10..].iter().all(|f| f.0 > 30), "{lifted:?}");
    }

    /// A full-range session says so in its VUI (checked with FFmpeg's header parser when it
    /// is installed). Needs libopenh264.
    #[test]
    fn full_range_is_signalled() {
        if library().is_err() {
            eprintln!("libopenh264 not installed: skipped");
            return;
        }
        for full_range in [false, true] {
            let params = OpenParams {
                width: 640,
                height: 360,
                codec: Codec::H264,
                fps: 30,
                bitrate_bps: 2_000_000,
                profile: ProfileLevel::H264(H264Profile::High, H264Level::Auto),
                full_range,
                chroma444: false,
                max_qp: None,
            };
            let mut enc = OpenH264::open(&params).expect("open");
            assert_eq!(enc.full_range(), full_range);
            let mut out = EncodedUnit::default();
            assert!(enc.encode(&noise(1), true, &mut out).expect("encode"));
            let path = std::env::temp_dir().join(format!(
                "polter-openh264-{}-{full_range}.h264",
                std::process::id()
            ));
            std::fs::write(&path, &out.data).expect("write");
            let trace = super::super::vaapi_fake::trace_headers(&path, "h264");
            let _ = std::fs::remove_file(&path);
            let Some(trace) = trace else {
                eprintln!("ffmpeg not found: header parse skipped");
                return;
            };
            let flag = super::super::vaapi_fake::traced(&trace, "video_full_range_flag");
            assert_eq!(flag, Some(i64::from(full_range)), "{trace}");
            assert_eq!(
                super::super::vaapi_fake::traced(&trace, "matrix_coefficients"),
                Some(1)
            );
        }
    }

    #[test]
    fn baseline_sps_is_marked_constrained() {
        let mut au = vec![0, 0, 0, 1, 0x67, 66, 0x00, 31, 0xaa, 0, 0, 0, 1, 0x68, 0xce];
        mark_constrained_baseline(&mut au);
        assert_eq!(au[6], 0xc0);
        let mut high = vec![0, 0, 0, 1, 0x67, 100, 0x00, 40];
        mark_constrained_baseline(&mut high);
        assert_eq!(high[6], 0);
    }
}
