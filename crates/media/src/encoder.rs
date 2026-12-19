//! Hardware H.264/HEVC encoding with VideoToolbox and hand-off of encoded frames to the RTC
//! packetizer: the video half of a transport session.

use std::ffi::{c_char, c_int, c_void};
use std::ptr::NonNull;
use std::sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;

use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType,
};
use objc2_core_media::{
    kCMBlockBufferNoErr, kCMSampleAttachmentKey_NotSync, kCMVideoCodecType_H264,
    kCMVideoCodecType_HEVC, CMFormatDescription, CMSampleBuffer, CMTime, CMTimeFlags,
    CMTimeRoundingMethod,
};
use objc2_core_video::{
    kCVImageBufferCGColorSpaceKey, kCVImageBufferColorPrimariesKey,
    kCVImageBufferColorPrimaries_ITU_R_709_2, kCVImageBufferICCProfileKey,
    kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_709_2,
    kCVImageBufferYCbCrMatrix_ITU_R_709_2, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferPixelFormatTypeKey, CVAttachmentMode, CVPixelBuffer, CVPixelBufferCreate,
    CVPixelBufferGetPixelFormatType,
};
use objc2_video_toolbox::*;

use crate::cf::first_attachment;
use crate::clock::uptime_ns;
use crate::colour::{hevc_sps_format, CaptureFormat, ColourFormat};
use crate::limits::{H264Level, H264Profile, ProfileLevel};
use crate::pixel::PixelBuffer;
use crate::slice_qp::SliceQpReader;
use crate::policy;
pub use crate::tally::{EncodeTally, EncoderReadout};
use crate::transport::{Callback, VideoCodec, VideoFrame, VideoFrameSink};
use crate::tuning::{self, ContentPriority, EncoderTuning};

extern "C-unwind" {
    fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
        video_desc: &CMFormatDescription,
        set_index: usize,
        set_ptr_out: *mut *const u8,
        set_len_out: *mut usize,
        total_out: *mut usize,
        nal_len_size_out: *mut c_int,
    ) -> i32;
    fn CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
        video_desc: &CMFormatDescription,
        set_index: usize,
        set_ptr_out: *mut *const u8,
        set_len_out: *mut usize,
        total_out: *mut usize,
        nal_len_size_out: *mut c_int,
    ) -> i32;
}

/// Codecs the host can offer: `["H265", "H264"]` when HEVC decoding is hardware-accelerated.
pub fn supported_codecs() -> Vec<String> {
    if hardware_hevc_supported() {
        vec!["H265".to_string(), "H264".to_string()]
    } else {
        vec!["H264".to_string()]
    }
}

/// Whether the machine has hardware HEVC support (decides whether HEVC may be negotiated).
pub fn hardware_hevc_supported() -> bool {
    // SAFETY: Querying codec support has no preconditions.
    unsafe { VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC) }
}

/// The offered colour formats ([`ColourFormat::OFFERED`]) this machine's hardware encoder
/// produces in a real-time HEVC session, found once per process by encoding one small picture
/// of each and reading the stream's parameter sets. Empty without hardware HEVC.
pub fn supported_colour_formats() -> Vec<ColourFormat> {
    static FOUND: OnceLock<Vec<ColourFormat>> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            if !hardware_hevc_supported() {
                return Vec::new();
            }
            ColourFormat::OFFERED
                .into_iter()
                .filter(|&colour| encodes_colour(colour))
                .collect()
        })
        .clone()
}

/// Sink that reports when the first frame arrives.
struct FirstFrame(Mutex<Option<mpsc::Sender<()>>>);

impl VideoFrameSink for FirstFrame {
    fn send_video_frame_ex(&self, _frame: &VideoFrame<'_>) -> i32 {
        if let Some(done) = lock(&self.0).take() {
            let _ = done.send(());
        }
        1
    }
}

/// Whether a hardware HEVC session asked for `colour` encodes a picture in it.
fn encodes_colour(colour: ColourFormat) -> bool {
    let (done, arrived) = mpsc::channel();
    let sink = Arc::new(FirstFrame(Mutex::new(Some(done))));
    let encoder = VideoEncoder::new(Some(sink), false);
    encoder.configure_codec(true, 30, ProfileLevel::HevcMainAuto);
    encoder.configure_colour(colour);
    let Some(picture) = blank_picture(640, 360, colour.capture_format().fourcc()) else {
        return false;
    };
    encoder.push_video_frame(&picture, 1_000_000, true);
    let encoded = arrived.recv_timeout(Duration::from_secs(2)).is_ok();
    let stats = encoder.stats();
    encoder.close();
    encoded
        && stats.colour == colour
        && stats
            .stream_format
            .is_some_and(|format| colour.produced_by(&format))
}

/// An IOSurface-backed picture of unset content.
fn blank_picture(width: usize, height: usize, fourcc: u32) -> Option<PixelBuffer> {
    // SAFETY: Reading an immutable CoreVideo key constant.
    let iosurface_key = unsafe { kCVPixelBufferIOSurfacePropertiesKey };
    let iosurface = CFDictionary::<CFString, CFType>::empty();
    let attrs = CFDictionary::<CFString, CFType>::from_slices(&[iosurface_key], &[&iosurface]);
    let mut out: *mut CVPixelBuffer = std::ptr::null_mut();
    // SAFETY: Valid attributes and out-pointer.
    let status = unsafe {
        CVPixelBufferCreate(
            None,
            width,
            height,
            fourcc,
            Some(attrs.as_opaque()),
            NonNull::from(&mut out),
        )
    };
    if status != 0 {
        return None;
    }
    // SAFETY: A created buffer is returned +1 (create rule).
    NonNull::new(out).map(|ptr| PixelBuffer::new(unsafe { CFRetained::from_raw(ptr) }))
}

/// VideoToolbox constant of a profile/level.
fn profile_level_cf(profile: ProfileLevel) -> &'static CFString {
    use H264Level::*;
    use H264Profile::*;
    // SAFETY: The constants are immutable strings exported by VideoToolbox.
    unsafe {
        match profile {
            ProfileLevel::HevcMainAuto => kVTProfileLevel_HEVC_Main_AutoLevel,
            ProfileLevel::H264(p, l) => match (p, l) {
                (Baseline, L3_0) => kVTProfileLevel_H264_Baseline_3_0,
                (Baseline, L3_1) => kVTProfileLevel_H264_Baseline_3_1,
                (Baseline, L3_2) => kVTProfileLevel_H264_Baseline_3_2,
                (Baseline, L4_0) => kVTProfileLevel_H264_Baseline_4_0,
                (Baseline, L4_1) => kVTProfileLevel_H264_Baseline_4_1,
                (Baseline, L4_2) => kVTProfileLevel_H264_Baseline_4_2,
                (Baseline, L5_0) => kVTProfileLevel_H264_Baseline_5_0,
                (Baseline, L5_1) => kVTProfileLevel_H264_Baseline_5_1,
                (Baseline, L5_2) => kVTProfileLevel_H264_Baseline_5_2,
                (Baseline, Auto) => kVTProfileLevel_H264_Baseline_AutoLevel,
                (Main, L3_0) => kVTProfileLevel_H264_Main_3_0,
                (Main, L3_1) => kVTProfileLevel_H264_Main_3_1,
                (Main, L3_2) => kVTProfileLevel_H264_Main_3_2,
                (Main, L4_0) => kVTProfileLevel_H264_Main_4_0,
                (Main, L4_1) => kVTProfileLevel_H264_Main_4_1,
                (Main, L4_2) => kVTProfileLevel_H264_Main_4_2,
                (Main, L5_0) => kVTProfileLevel_H264_Main_5_0,
                (Main, L5_1) => kVTProfileLevel_H264_Main_5_1,
                (Main, L5_2) => kVTProfileLevel_H264_Main_5_2,
                (Main, Auto) => kVTProfileLevel_H264_Main_AutoLevel,
                (High, L3_0) => kVTProfileLevel_H264_High_3_0,
                (High, L3_1) => kVTProfileLevel_H264_High_3_1,
                (High, L3_2) => kVTProfileLevel_H264_High_3_2,
                (High, L4_0) => kVTProfileLevel_H264_High_4_0,
                (High, L4_1) => kVTProfileLevel_H264_High_4_1,
                (High, L4_2) => kVTProfileLevel_H264_High_4_2,
                (High, L5_0) => kVTProfileLevel_H264_High_5_0,
                (High, L5_1) => kVTProfileLevel_H264_High_5_1,
                (High, L5_2) => kVTProfileLevel_H264_High_5_2,
                (High, Auto) => kVTProfileLevel_H264_High_AutoLevel,
            },
        }
    }
}

/// Retained compression session usable from any thread.
#[derive(Clone)]
struct VtHandle(CFRetained<VTCompressionSession>);

// SAFETY: VideoToolbox compression sessions are internally synchronized; the encoder only sets
// properties, encodes and invalidates, which VideoToolbox allows from any thread.
unsafe impl Send for VtHandle {}
// SAFETY: See `Send`.
unsafe impl Sync for VtHandle {}

/// Target of the output callback: a weak, detachable link back to the encoder.
struct EncoderCookie {
    session: Mutex<Weak<EncoderInner>>,
}

impl EncoderCookie {
    fn session(&self) -> Option<Arc<EncoderInner>> {
        lock(&self.session).upgrade()
    }

    fn detach(&self) {
        *lock(&self.session) = Weak::new();
    }
}

/// A live compression session with its callback box.
struct CompressionHandle {
    session: VtHandle,
    cookie: NonNull<EncoderCookie>,
    uses_ll_rate_control: bool,
}

// SAFETY: The callback box is a heap allocation owned by this value and only freed by
// `shut_and_free`; its contents are behind a mutex.
unsafe impl Send for CompressionHandle {}

impl CompressionHandle {
    fn shut_and_free(self) {
        // SAFETY: The box stays allocated until the end of this function.
        unsafe { self.cookie.as_ref() }.detach();
        // SAFETY: Invalidating a session we own is always allowed.
        unsafe { self.session.0.invalidate() };
        // SAFETY: The box came from `Box::into_raw` and the invalidated session no longer
        // delivers callbacks that could reference it.
        drop(unsafe { Box::from_raw(self.cookie.as_ptr()) });
    }
}

struct EncodeState {
    is_shut: bool,
    compressor: Option<CompressionHandle>,
    coded_width: i32,
    coded_height: i32,
    goal_fps: i64,
    prev_encode_ns: i64,
    fps_hint_in_force: i64,
    polish_in_force: bool,
    in_wind_down: bool,
    hevc: bool,
    profile_tier: ProfileLevel,
    /// Colour format granted to the session.
    colour: ColourFormat,
    /// Highest frame QP the live session was given.
    qp_in_force: i64,
}

struct KeyFrameState {
    intra_due: bool,
    intra_skip_run: i64,
    skip_listener: Option<Callback>,
}

struct BitrateState {
    target_bitrate_bps: i64,
    rate_ceiling_bps: i64,
    fixed_benchmark_bitrate_bps: Option<i64>,
    queued_bps: Option<i64>,
}

struct PacketizeState {
    sink: Option<Arc<dyn VideoFrameSink>>,
    flat_copy: Vec<u8>,
}

struct EncoderInner {
    weak_self: Weak<EncoderInner>,
    allow_software_encoder: bool,
    tuning: EncoderTuning,
    priority: Mutex<ContentPriority>,
    encode: Mutex<EncodeState>,
    intra_gate: Mutex<KeyFrameState>,
    bitrate: Mutex<BitrateState>,
    packetize: Mutex<PacketizeState>,
    stats: Mutex<EncodeTally>,
    /// Reads the slice QP of each frame against the parameter sets of the last key frame.
    slice_qp: Mutex<SliceQpReader>,
}

/// Hardware video encoder feeding a [`VideoFrameSink`]; cheap to clone, thread-safe.
#[derive(Clone)]
pub struct VideoEncoder {
    inner: Arc<EncoderInner>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn cf_flag(value: bool) -> &'static CFBoolean {
    CFBoolean::new(value)
}

fn set_property(session: &VTCompressionSession, key: &CFString, value: &CFType) {
    let _ = set_property_status(session, key, value);
}

fn set_property_status(session: &VTCompressionSession, key: &CFString, value: &CFType) -> i32 {
    // SAFETY: Keys are VideoToolbox property constants and values have the documented types.
    unsafe { VTSessionSetProperty(session, key, Some(value)) }
}

impl VideoEncoder {
    /// Creates an idle encoder sending to `sink`; `allow_software_encoder` permits the software
    /// fallback when no hardware encoder can be created.
    pub fn new(
        sink: Option<Arc<dyn VideoFrameSink>>,
        allow_software_encoder: bool,
    ) -> VideoEncoder {
        VideoEncoder::with_tuning(sink, allow_software_encoder, EncoderTuning::default())
    }

    /// Like [`VideoEncoder::new`] with explicit quality settings (the encode bench compares
    /// them).
    pub fn with_tuning(
        sink: Option<Arc<dyn VideoFrameSink>>,
        allow_software_encoder: bool,
        tuning: EncoderTuning,
    ) -> VideoEncoder {
        let inner = Arc::new_cyclic(|weak| EncoderInner {
            weak_self: weak.clone(),
            allow_software_encoder,
            tuning,
            priority: Mutex::new(ContentPriority::default()),
            encode: Mutex::new(EncodeState {
                is_shut: false,
                compressor: None,
                coded_width: 0,
                coded_height: 0,
                goal_fps: 30,
                prev_encode_ns: 0,
                fps_hint_in_force: 30,
                polish_in_force: false,
                in_wind_down: false,
                hevc: false,
                profile_tier: ProfileLevel::H264(H264Profile::High, H264Level::L5_0),
                colour: ColourFormat::Standard,
                qp_in_force: tuning::UNCAPPED_QP,
            }),
            intra_gate: Mutex::new(KeyFrameState {
                intra_due: false,
                intra_skip_run: 0,
                skip_listener: None,
            }),
            bitrate: Mutex::new(BitrateState {
                target_bitrate_bps: 4_000_000,
                rate_ceiling_bps: 25_000_000,
                fixed_benchmark_bitrate_bps: None,
                queued_bps: None,
            }),
            packetize: Mutex::new(PacketizeState {
                sink,
                flat_copy: Vec::new(),
            }),
            stats: Mutex::new(EncodeTally::default()),
            slice_qp: Mutex::new(SliceQpReader::new()),
        });
        VideoEncoder { inner }
    }

    /// Applies the negotiated codec, frame rate and profile/level.
    pub fn configure_codec(&self, hevc: bool, fps: i64, profile_tier: ProfileLevel) {
        let mut state = lock(&self.inner.encode);
        state.hevc = hevc;
        state.goal_fps = fps.max(1);
        state.profile_tier = profile_tier;
    }

    /// Applies the colour format granted to the session; sessions opened afterwards use it
    /// (falling back to [`ColourFormat::Standard`] when the hardware refuses it).
    pub fn configure_colour(&self, colour: ColourFormat) {
        lock(&self.inner.encode).colour = colour;
    }

    /// Applies the negotiated bitrate cap, fixed benchmark rate and initial target.
    pub fn configure_bitrate(&self, upper_bps: i64, fixed_bps: Option<i64>, initial_bps: i64) {
        let mut b = lock(&self.inner.bitrate);
        b.rate_ceiling_bps = upper_bps;
        b.fixed_benchmark_bitrate_bps = fixed_bps;
        b.target_bitrate_bps = initial_bps;
        b.queued_bps = None;
    }

    /// Chooses between readable text and smooth motion; takes effect on the next frame.
    pub fn set_content_priority(&self, priority: ContentPriority) {
        *lock(&self.inner.priority) = priority;
    }

    /// Sets the encoder name reported in stats.
    pub fn set_encoder_display_name(&self, name: &str) {
        lock(&self.inner.stats).encoder_label = name.to_string();
    }

    /// Sets the encoder's target frame rate (ignored unless positive).
    pub fn set_target_fps(&self, fps: i64) {
        if fps > 0 {
            lock(&self.inner.encode).goal_fps = fps;
        }
    }

    /// Applies a viewer bitrate cap; returns the new cap when the RTC bitrate limits must follow
    /// (that is, unless a fixed benchmark rate is active).
    pub fn update_bitrate_cap(&self, max_bitrate_mbps: Option<i64>) -> Option<i64> {
        let mut b = lock(&self.inner.bitrate);
        let ceiling_bps = policy::bitrate_cap_bps(max_bitrate_mbps);
        b.rate_ceiling_bps = ceiling_bps;
        let bps_in_force = b.queued_bps.unwrap_or(b.target_bitrate_bps);
        if bps_in_force > ceiling_bps {
            b.target_bitrate_bps = ceiling_bps;
            b.queued_bps = Some(ceiling_bps);
        } else if b.target_bitrate_bps > ceiling_bps {
            b.target_bitrate_bps = ceiling_bps;
        }
        if b.fixed_benchmark_bitrate_bps.is_none() {
            Some(ceiling_bps)
        } else {
            None
        }
    }

    /// Current target bitrate.
    pub fn target_bitrate_bps(&self) -> i64 {
        lock(&self.inner.bitrate).target_bitrate_bps
    }

    /// Queues a bandwidth-estimate target for the next frame; returns true when it dropped by at
    /// least 5% (the caller then signals congestion to file transfers).
    pub fn enqueue_target_bitrate(&self, bps: i64) -> bool {
        if bps <= 0 {
            return false;
        }
        let mut b = lock(&self.inner.bitrate);
        if b.fixed_benchmark_bitrate_bps.is_some() {
            return false;
        }
        let prior_bps = b.target_bitrate_bps.min(b.rate_ceiling_bps);
        let clamped = policy::clamp_target_bitrate(bps, b.rate_ceiling_bps);
        b.target_bitrate_bps = clamped;
        b.queued_bps = Some(clamped);
        policy::bitrate_dropped(prior_bps, clamped)
    }

    /// Requests a key frame for the next encoded frame.
    pub fn arm_key_frame(&self) {
        self.inner.arm_key_frame();
    }

    /// Requests a key frame after the encoder dropped a forced one.
    pub fn intra_after_skip(&self) {
        self.inner.intra_after_skip();
    }

    /// Clears the dropped-key-frame counter.
    pub fn reset_skip_run(&self) {
        lock(&self.inner.intra_gate).intra_skip_run = 0;
    }

    /// Sets the callback fired when the encoder drops a frame.
    pub fn set_on_frame_dropped(&self, callback: Option<Callback>) {
        lock(&self.inner.intra_gate).skip_listener = callback;
    }

    /// Fires the frame-dropped callback.
    pub fn report_skip(&self) {
        self.inner.report_skip();
    }

    /// Replaces the packetizer receiving encoded frames.
    pub fn set_sink(&self, sink: Option<Arc<dyn VideoFrameSink>>) {
        lock(&self.inner.packetize).sink = sink;
    }

    /// Marks the next frames as post-stop settle refinements (or live frames).
    pub fn set_post_stop_settle(&self, active: bool) {
        lock(&self.inner.encode).in_wind_down = active;
    }

    /// Encoder statistics.
    pub fn stats(&self) -> EncodeTally {
        lock(&self.inner.stats).clone()
    }

    /// Encoder figures derived from the statistics.
    pub fn encoder_snapshot(&self) -> EncoderReadout {
        lock(&self.inner.stats).snapshot()
    }

    /// Stops encoding: no frame is accepted afterwards, the session is invalidated and the sink
    /// is released.
    pub fn close(&self) {
        let encoder = {
            let mut state = lock(&self.inner.encode);
            state.is_shut = true;
            state.compressor.take()
        };
        if let Some(encoder) = encoder {
            encoder.shut_and_free();
        }
        lock(&self.inner.packetize).sink = None;
        lock(&self.inner.intra_gate).skip_listener = None;
    }

    /// Encodes one frame, (re)creating the compression session when the size changes.
    pub fn push_video_frame(
        &self,
        pixel_buffer: &PixelBuffer,
        timestamp_ns: i64,
        force_key_frame: bool,
    ) {
        self.inner
            .push_video_frame(pixel_buffer, timestamp_ns, force_key_frame);
    }
}

struct PushDecision {
    session: Option<VtHandle>,
    qp_change: Option<i64>,
    retired_encoder: Option<CompressionHandle>,
    ll_mode: bool,
    want_intra: bool,
    frame_span_ns: i64,
    fps_hint_change: Option<i64>,
    polish_on: bool,
}

impl EncoderInner {
    fn arm_key_frame(&self) {
        lock(&self.intra_gate).intra_due = true;
    }

    fn intra_after_skip(&self) {
        let mut k = lock(&self.intra_gate);
        k.intra_due = true;
        k.intra_skip_run += 1;
    }

    fn report_skip(&self) {
        let callback = lock(&self.intra_gate).skip_listener.clone();
        if let Some(callback) = callback {
            callback();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_rate_limits(
        &self,
        session: &VTCompressionSession,
        bps: i64,
        is_pinned: bool,
        is_polish: bool,
        is_intra: bool,
        pixels: i64,
        ll_mode: bool,
    ) {
        let upper_bps = if !is_pinned && is_polish && !is_intra {
            lock(&self.bitrate).rate_ceiling_bps
        } else {
            0
        };
        let effective = policy::live_share_bitrate_bps(
            bps,
            is_pinned,
            is_polish,
            is_intra,
            pixels,
            upper_bps,
            self.tuning.live_share_percent,
        );
        let clamped = policy::MIN_BITRATE_BPS.max(effective);
        // SAFETY: Reading an immutable VideoToolbox key constant.
        let key = unsafe { kVTCompressionPropertyKey_AverageBitRate };
        set_property(session, key, &CFNumber::new_i64(clamped));
        if !ll_mode {
            let window_bytes = policy::data_rate_limit_bytes(clamped, is_polish);
            let bytes = CFNumber::new_i64(window_bytes);
            let window = CFNumber::new_f64(policy::DATA_RATE_WINDOW_SEC);
            let limits = CFArray::<CFNumber>::from_objects(&[&*bytes, &*window]);
            // SAFETY: Reading an immutable VideoToolbox key constant.
            let key = unsafe { kVTCompressionPropertyKey_DataRateLimits };
            set_property(session, key, &limits);
        }
    }

    fn create_session(
        &self,
        width: i32,
        height: i32,
        codec_fourcc: u32,
        spec: Option<&CFDictionary>,
        attrs: &CFDictionary,
        refcon: *mut c_void,
    ) -> Option<CFRetained<VTCompressionSession>> {
        let mut out: *mut VTCompressionSession = std::ptr::null_mut();
        // SAFETY: Arguments are valid CF objects; `out` is a valid destination; `refcon` points to
        // a live callback box that outlives the session.
        let status = unsafe {
            VTCompressionSession::create(
                None,
                width,
                height,
                codec_fourcc,
                spec,
                Some(attrs),
                None,
                Some(vt_output_callback),
                refcon,
                NonNull::from(&mut out),
            )
        };
        if status != 0 {
            return None;
        }
        // SAFETY: On success VideoToolbox returns a +1 retained session (create rule).
        NonNull::new(out).map(|ptr| unsafe { CFRetained::from_raw(ptr) })
    }

    fn encoder_ready(
        &self,
        state: &mut EncodeState,
        width: i32,
        height: i32,
    ) -> (Option<VtHandle>, Option<CompressionHandle>, bool) {
        if let Some(encoder) = &state.compressor {
            if state.coded_width == width && state.coded_height == height {
                return (
                    Some(encoder.session.clone()),
                    None,
                    encoder.uses_ll_rate_control,
                );
            }
        }
        let retired_encoder = state.compressor.take();
        state.coded_width = 0;
        state.coded_height = 0;

        let codec_fourcc = if state.hevc {
            kCMVideoCodecType_HEVC
        } else {
            kCMVideoCodecType_H264
        };
        let is_uhd = policy::is_uhd(i64::from(width), i64::from(height));
        let want_ll_rate_control = !state.hevc || self.tuning.hevc_low_latency;
        // SAFETY: Reading immutable VideoToolbox / CoreVideo key constants.
        let (require_hw, low_latency_key, format_key, iosurface_key) = unsafe {
            (
                kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
                kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
                kCVPixelBufferPixelFormatTypeKey,
                kCVPixelBufferIOSurfacePropertiesKey,
            )
        };
        let yes: &CFType = cf_flag(true);
        let ll_spec = CFDictionary::<CFString, CFType>::from_slices(
            &[require_hw, low_latency_key],
            &[yes, yes],
        );
        let plain_spec = CFDictionary::<CFString, CFType>::from_slices(&[require_hw], &[yes]);
        let iosurface = CFDictionary::<CFString, CFType>::empty();
        // 10-bit and 4:4:4 need HEVC; a format the hardware refuses falls back to the standard
        // one, so asking for a format never costs the session.
        let wanted = if state.hevc || !state.colour.needs_hevc() {
            state.colour
        } else {
            ColourFormat::Standard
        };
        let attempts: &[ColourFormat] = if wanted == ColourFormat::Standard {
            &[ColourFormat::Standard]
        } else {
            &[wanted, ColourFormat::Standard]
        };

        let cookie = Box::new(EncoderCookie {
            session: Mutex::new(self.weak_self.clone()),
        });
        let cookie = NonNull::from(Box::leak(cookie));
        let refcon = cookie.as_ptr().cast::<c_void>();
        let starting_fps_hint = state.goal_fps.max(1);
        let mut opened = None;
        for &colour in attempts {
            let pixel_fourcc = CFNumber::new_i64(i64::from(colour.capture_format().fourcc()));
            let attrs = CFDictionary::<CFString, CFType>::from_slices(
                &[format_key, iosurface_key],
                &[&pixel_fourcc, &iosurface],
            );
            let want_ll_rate_control =
                want_ll_rate_control && colour.allows_low_latency_rate_control();
            let mut ll_rate_control = want_ll_rate_control;
            let mut created = None;
            if want_ll_rate_control {
                created = self.create_session(
                    width,
                    height,
                    codec_fourcc,
                    Some(ll_spec.as_opaque()),
                    attrs.as_opaque(),
                    refcon,
                );
            }
            if created.is_none() {
                ll_rate_control = false;
                created = self.create_session(
                    width,
                    height,
                    codec_fourcc,
                    Some(plain_spec.as_opaque()),
                    attrs.as_opaque(),
                    refcon,
                );
            }
            // The software encoder only ever runs the standard format.
            if created.is_none() && self.allow_software_encoder && colour == ColourFormat::Standard
            {
                created = self.create_session(
                    width,
                    height,
                    codec_fourcc,
                    None,
                    attrs.as_opaque(),
                    refcon,
                );
            }
            let Some(created) = created else {
                continue;
            };
            // SAFETY: Reading immutable VideoToolbox constants.
            unsafe {
                set_property(&created, kVTCompressionPropertyKey_RealTime, yes);
                set_property(
                    &created,
                    kVTCompressionPropertyKey_AllowFrameReordering,
                    cf_flag(false),
                );
            }
            // SAFETY: Reading an immutable VideoToolbox key constant.
            let profile_key = unsafe { kVTCompressionPropertyKey_ProfileLevel };
            // The colour profiles have no exported constants: they are set by name, and a
            // refusal falls back to the standard format.
            let profile_status = match colour.hevc_profile_name().filter(|_| state.hevc) {
                Some(name) => set_property_status(&created, profile_key, &CFString::from_str(name)),
                None => {
                    set_property(&created, profile_key, profile_level_cf(state.profile_tier));
                    0
                }
            };
            if profile_status != 0 {
                // SAFETY: Invalidating a session we own; it delivers no further callbacks.
                unsafe { created.invalidate() };
                continue;
            }
            opened = Some((created, ll_rate_control, colour));
            break;
        }
        let Some((created, ll_rate_control, colour)) = opened else {
            // SAFETY: The box came from `Box::leak` and no live session references it.
            drop(unsafe { Box::from_raw(cookie.as_ptr()) });
            return (None, retired_encoder, false);
        };

        // SAFETY: Reading immutable VideoToolbox / CoreVideo constants.
        unsafe {
            let required_props: [(&CFString, &CFType); 6] = [
                (
                    kVTCompressionPropertyKey_ColorPrimaries,
                    kCVImageBufferColorPrimaries_ITU_R_709_2,
                ),
                (
                    kVTCompressionPropertyKey_TransferFunction,
                    kCVImageBufferTransferFunction_ITU_R_709_2,
                ),
                (
                    kVTCompressionPropertyKey_YCbCrMatrix,
                    kCVImageBufferYCbCrMatrix_ITU_R_709_2,
                ),
                (
                    kVTCompressionPropertyKey_ExpectedFrameRate,
                    &CFNumber::new_i64(starting_fps_hint),
                ),
                (
                    kVTCompressionPropertyKey_MaxKeyFrameInterval,
                    &CFNumber::new_i64(7200),
                ),
                (
                    kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration,
                    &CFNumber::new_i64(240),
                ),
            ];
            for (key, value) in required_props {
                set_property(&created, key, value);
            }
        }
        let (init_bps, init_fixed) = {
            let b = lock(&self.bitrate);
            (
                b.target_bitrate_bps,
                b.fixed_benchmark_bitrate_bps.is_some(),
            )
        };
        self.push_rate_limits(
            &created,
            init_bps,
            init_fixed,
            false,
            false,
            0,
            ll_rate_control,
        );

        let reorder_depth = if state.hevc && is_uhd { 1 } else { 0 };
        // Decided once: VideoToolbox accepts later changes of this property but ignores them.
        let speed_first = !tuning::favour_quality(
            self.tuning.speed,
            i64::from(width),
            i64::from(height),
            state.goal_fps,
        );
        let max_qp = self.tuning.max_frame_qp(*lock(&self.priority));
        // SAFETY: Reading immutable VideoToolbox constants.
        unsafe {
            let tuning_props: [(&CFString, &CFType); 3] = [
                (
                    kVTCompressionPropertyKey_MaxFrameDelayCount,
                    &CFNumber::new_i64(reorder_depth),
                ),
                (
                    kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality,
                    cf_flag(speed_first),
                ),
                (
                    kVTCompressionPropertyKey_MaxAllowedFrameQP,
                    &CFNumber::new_i64(max_qp),
                ),
            ];
            for (key, value) in tuning_props {
                set_property(&created, key, value);
            }
        }

        // SAFETY: Preparing a freshly created session has no other preconditions.
        let _ = unsafe { created.prepare_to_encode_frames() };

        let session = VtHandle(created);
        state.compressor = Some(CompressionHandle {
            session: session.clone(),
            cookie,
            uses_ll_rate_control: ll_rate_control,
        });
        state.coded_width = width;
        state.coded_height = height;
        state.prev_encode_ns = 0;
        state.fps_hint_in_force = starting_fps_hint;
        state.polish_in_force = false;
        state.qp_in_force = max_qp;
        {
            let mut stats = lock(&self.stats);
            stats.width = i64::from(width);
            stats.height = i64::from(height);
            stats.colour = colour;
            // HEVC streams report what they hold from their first parameter sets; VideoToolbox
            // H.264 streams follow the source format.
            stats.stream_format = (!state.hevc).then(|| colour.stream_format());
        }
        (Some(session), retired_encoder, ll_rate_control)
    }

    fn decide_push(
        &self,
        width: i32,
        height: i32,
        timestamp_ns: i64,
        force_key_frame: bool,
    ) -> PushDecision {
        let mut state = lock(&self.encode);
        let none = PushDecision {
            session: None,
            qp_change: None,
            retired_encoder: None,
            ll_mode: false,
            want_intra: false,
            frame_span_ns: 0,
            fps_hint_change: None,
            polish_on: false,
        };
        if state.is_shut {
            return none;
        }
        let (enc, old, is_ll) = self.encoder_ready(&mut state, width, height);
        let (kf, kf_dropped) = {
            let mut k = lock(&self.intra_gate);
            let result = force_key_frame || k.intra_due;
            k.intra_due = false;
            (result, k.intra_skip_run > 0)
        };
        let Some(enc) = enc else {
            return PushDecision {
                retired_encoder: old,
                want_intra: kf,
                ..none
            };
        };

        let polish_mode = state.in_wind_down && !kf;
        let encode_rate = state.goal_fps.max(1);
        let bounded_step = policy::clamped_frame_duration_ns(
            state.prev_encode_ns,
            timestamp_ns,
            encode_rate,
            polish_mode,
        );
        if timestamp_ns > state.prev_encode_ns {
            state.prev_encode_ns = timestamp_ns;
        }

        let is_uhd = policy::is_uhd(i64::from(width), i64::from(height));
        let rate_bps = if polish_mode || kf {
            lock(&self.bitrate).target_bitrate_bps
        } else {
            0
        };
        let key_frame_paced = kf_dropped || (kf && self.tuning.pace_key_frames);
        let (desired_expected_fps, polish_on) = policy::expected_frame_rate(
            polish_mode,
            kf,
            state.in_wind_down,
            key_frame_paced,
            encode_rate,
            rate_bps,
            is_uhd,
        );
        let fps_hint_next = if desired_expected_fps != state.fps_hint_in_force {
            state.fps_hint_in_force = desired_expected_fps;
            Some(desired_expected_fps)
        } else {
            None
        };
        let qp_wanted = self
            .tuning
            .frame_qp_cap(*lock(&self.priority), kf && kf_dropped);
        let qp_change = (qp_wanted != state.qp_in_force).then(|| {
            state.qp_in_force = qp_wanted;
            qp_wanted
        });
        if fps_hint_next.is_some() || polish_on != state.polish_in_force {
            state.polish_in_force = polish_on;
            let mut b = lock(&self.bitrate);
            if b.queued_bps.is_none() {
                b.queued_bps = Some(b.target_bitrate_bps);
            }
        }
        PushDecision {
            session: Some(enc),
            qp_change,
            retired_encoder: old,
            ll_mode: is_ll,
            want_intra: kf,
            frame_span_ns: bounded_step,
            fps_hint_change: fps_hint_next,
            polish_on,
        }
    }

    fn push_video_frame(
        &self,
        pixel_buffer: &PixelBuffer,
        timestamp_ns: i64,
        force_key_frame: bool,
    ) {
        let width = pixel_buffer.width() as i32;
        let height = pixel_buffer.height() as i32;
        if width <= 0 || height <= 0 {
            return;
        }
        let decision = self.decide_push(width, height, timestamp_ns, force_key_frame);
        if let Some(old) = decision.retired_encoder {
            old.shut_and_free();
        }
        let Some(session) = decision.session else {
            return;
        };

        // Apply pending encoder property updates outside the encode lock.
        let fresh_bps = lock(&self.bitrate).queued_bps.take();
        let pixel_area = i64::from(width) * i64::from(height);
        if let Some(fresh_bps) = fresh_bps {
            self.push_rate_limits(
                &session.0,
                fresh_bps,
                false,
                decision.polish_on,
                decision.want_intra,
                pixel_area,
                decision.ll_mode,
            );
        }
        if let Some(max_qp) = decision.qp_change {
            // SAFETY: Reading an immutable VideoToolbox key constant.
            let key = unsafe { kVTCompressionPropertyKey_MaxAllowedFrameQP };
            set_property(&session.0, key, &CFNumber::new_i64(max_qp));
        }
        if let Some(fps) = decision.fps_hint_change {
            // SAFETY: Reading an immutable VideoToolbox key constant.
            let key = unsafe { kVTCompressionPropertyKey_ExpectedFrameRate };
            set_property(&session.0, key, &CFNumber::new_i64(fps));
        }

        if lock(&self.stats).colour != ColourFormat::Standard {
            tag_rgb_as_session(pixel_buffer);
        }
        // SAFETY: CMTimeMake only builds a value.
        let (pts, duration) = unsafe {
            (
                CMTime::new(timestamp_ns, 1_000_000_000),
                CMTime::new(decision.frame_span_ns, 1_000_000_000),
            )
        };
        let submit_us = uptime_ns() / 1_000;
        let refcon = policy::pack_source_refcon(submit_us, decision.want_intra);
        let force_props = if decision.want_intra {
            // SAFETY: Reading an immutable VideoToolbox key constant.
            let key = unsafe { kVTEncodeFrameOptionKey_ForceKeyFrame };
            let yes: &CFType = cf_flag(true);
            Some(CFDictionary::<CFString, CFType>::from_slices(
                &[key],
                &[yes],
            ))
        } else {
            None
        };
        // SAFETY: The session and pixel buffer are live; the refcon is an integer the callback
        // decodes and never dereferences.
        let status = unsafe {
            session.0.encode_frame(
                pixel_buffer.as_cv(),
                pts,
                duration,
                force_props.as_deref().map(|d| d.as_opaque()),
                refcon as *mut c_void,
                std::ptr::null_mut(),
            )
        };
        if status != 0 && decision.want_intra {
            self.arm_key_frame();
        }
    }

    fn on_encoded(&self, sample: &CMSampleBuffer, rtp_ticks: u32, encode_cost_ns: u64) {
        // SAFETY: `sample` is a live sample buffer delivered by VideoToolbox.
        let (block, format) = unsafe { (sample.data_buffer(), sample.format_description()) };
        let (Some(block), Some(format)) = (block, format) else {
            return;
        };

        // SAFETY: As above.
        let attachments = unsafe { sample.sample_attachments_array(false) };
        let is_keyframe = match attachments.as_deref().and_then(first_attachment) {
            None => true,
            Some(dict) => {
                // SAFETY: Reading an immutable CoreMedia key constant.
                let key = unsafe { kCMSampleAttachmentKey_NotSync };
                let key = (key as *const CFString).cast::<c_void>();
                if dict.contains(key) {
                    !dict.as_flag(key).unwrap_or(false)
                } else {
                    true
                }
            }
        };

        // SAFETY: `format` is a live format description.
        let hevc_sample = unsafe { format.media_sub_type() } == kCMVideoCodecType_HEVC;

        let mut vps: Option<&[u8]> = None;
        let mut sps: Option<&[u8]> = None;
        let mut pps: Option<&[u8]> = None;
        if is_keyframe {
            if hevc_sample {
                let mut set_count: usize = 0;
                // SAFETY: Valid out-pointer; null outputs are allowed.
                let _ = unsafe {
                    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                        &format,
                        0,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        &mut set_count,
                        std::ptr::null_mut(),
                    )
                };
                let mut sets: Vec<&[u8]> = Vec::new();
                for idx in 0..set_count.min(policy::MAX_HEVC_PARAMETER_SETS) {
                    let mut p: *const u8 = std::ptr::null();
                    let mut l: usize = 0;
                    // SAFETY: Valid out-pointers for one parameter set.
                    let status = unsafe {
                        CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                            &format,
                            idx,
                            &mut p,
                            &mut l,
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                        )
                    };
                    if status == 0 && !p.is_null() && l >= 2 {
                        // SAFETY: The parameter set lives inside `format`, which outlives `sets`.
                        sets.push(unsafe { std::slice::from_raw_parts(p, l) });
                    }
                }
                (vps, sps, pps) = policy::select_hevc_parameter_sets(&sets);
                if let Some(format) = sps.and_then(hevc_sps_format) {
                    lock(&self.stats).stream_format = Some(format);
                }
            } else {
                sps = h264_parameter_set(&format, 0);
                pps = h264_parameter_set(&format, 1);
            }
            let mut reader = lock(&self.slice_qp);
            for set in [sps, pps].into_iter().flatten() {
                reader.parameter_set(hevc_sample, set);
            }
        }
        let mut frame_qp = None;

        let mut piece_len: usize = 0;
        let mut combined_len: usize = 0;
        let mut bytes_ptr: *mut c_char = std::ptr::null_mut();
        // SAFETY: Valid out-pointers for the block buffer query.
        let ptr_rc =
            unsafe { block.data_pointer(0, &mut piece_len, &mut combined_len, &mut bytes_ptr) };
        let in_one_piece = ptr_rc == kCMBlockBufferNoErr
            && !bytes_ptr.is_null()
            && piece_len == combined_len
            && combined_len > 0;
        if !in_one_piece {
            // SAFETY: Reading the length of a live block buffer.
            combined_len = unsafe { block.data_length() };
            if combined_len == 0 {
                return;
            }
        }

        let instant_ns = uptime_ns();
        let was_submitted = {
            let mut p = lock(&self.packetize);
            let PacketizeState { sink, flat_copy } = &mut *p;
            match sink {
                None => false,
                Some(sink) => {
                    let data: Option<&[u8]> = if in_one_piece {
                        // SAFETY: The block buffer is contiguous for `combined_len` bytes at
                        // `bytes_ptr` and stays alive for this scope.
                        Some(unsafe {
                            std::slice::from_raw_parts(bytes_ptr.cast::<u8>(), combined_len)
                        })
                    } else {
                        if flat_copy.len() < combined_len {
                            *flat_copy = vec![0u8; combined_len];
                        }
                        // SAFETY: The destination holds at least `combined_len` bytes.
                        let copy_rc = unsafe {
                            block.copy_data_bytes(
                                0,
                                combined_len,
                                NonNull::new_unchecked(flat_copy.as_mut_ptr().cast()),
                            )
                        };
                        if copy_rc == kCMBlockBufferNoErr {
                            Some(&flat_copy[..combined_len])
                        } else {
                            None
                        }
                    };
                    match data {
                        None => false,
                        Some(data) => {
                            frame_qp =
                                lock(&self.slice_qp).frame_length_prefixed(hevc_sample, data);
                            let frame = VideoFrame {
                                codec: if hevc_sample {
                                    VideoCodec::H265
                                } else {
                                    VideoCodec::H264
                                },
                                data,
                                len: combined_len,
                                is_avcc: 1,
                                rtp_timestamp_90khz: rtp_ticks,
                                is_keyframe: i32::from(is_keyframe),
                                vps,
                                vps_len: vps.map_or(0, <[u8]>::len),
                                sps,
                                sps_len: sps.map_or(0, <[u8]>::len),
                                pps,
                                pps_len: pps.map_or(0, <[u8]>::len),
                            };
                            let submit_rc = sink.send_video_frame_ex(&frame);
                            if submit_rc <= 0 {
                                lock(&self.intra_gate).intra_due = true;
                                false
                            } else {
                                true
                            }
                        }
                    }
                }
            }
        };
        if was_submitted {
            if is_keyframe {
                lock(&self.intra_gate).intra_skip_run = 0;
            }
            let mut stats = lock(&self.stats);
            if stats.first_stamp_ns == 0 {
                stats.first_stamp_ns = instant_ns;
            }
            stats.prev_stamp_ns = instant_ns;
            stats.encode_ns_sum = stats.encode_ns_sum.wrapping_add(encode_cost_ns);
            stats.frames_encoded += 1;
            if let Some(qp) = frame_qp {
                stats.note_qp(qp);
            }
        }
    }
}

impl Drop for EncoderInner {
    fn drop(&mut self) {
        let encoder = lock(&self.encode).compressor.take();
        if let Some(encoder) = encoder {
            encoder.shut_and_free();
        }
    }
}

/// Tags a BGRA picture with the session's BT.709 primaries and transfer function, dropping the
/// capture's colour space. ScreenCaptureKit tags BGRA as sRGB, and VideoToolbox then converts the
/// transfer function on its way to Y'CbCr, which lifted dark gradients in the encode bench; the
/// 4:2:0 capture formats are converted by ScreenCaptureKit without that step. Y'CbCr pictures
/// are left alone, and so is every picture of a standard session.
fn tag_rgb_as_session(picture: &PixelBuffer) {
    let buffer = picture.as_cv();
    if CVPixelBufferGetPixelFormatType(buffer) != CaptureFormat::Bgra.fourcc() {
        return;
    }
    // SAFETY: Setting and removing attachments of a live buffer with immutable CoreVideo keys
    // and values; the capture does not read them.
    unsafe {
        buffer.remove_attachment(kCVImageBufferCGColorSpaceKey);
        buffer.remove_attachment(kCVImageBufferICCProfileKey);
        buffer.set_attachment(
            kCVImageBufferColorPrimariesKey,
            kCVImageBufferColorPrimaries_ITU_R_709_2,
            CVAttachmentMode::ShouldPropagate,
        );
        buffer.set_attachment(
            kCVImageBufferTransferFunctionKey,
            kCVImageBufferTransferFunction_ITU_R_709_2,
            CVAttachmentMode::ShouldPropagate,
        );
    }
}

fn h264_parameter_set(format: &CMFormatDescription, index: usize) -> Option<&[u8]> {
    let mut p: *const u8 = std::ptr::null();
    let mut l: usize = 0;
    // SAFETY: Valid out-pointers for one parameter set; the result status is ignored
    // because a failure leaves the pointer null, which is checked below.
    let _ = unsafe {
        CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
            format,
            index,
            &mut p,
            &mut l,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if p.is_null() {
        None
    } else {
        // SAFETY: The parameter set lives inside `format`, which outlives the slice.
        Some(unsafe { std::slice::from_raw_parts(p, l) })
    }
}

/// 90 kHz RTP timestamp of a presentation time: exact for nanosecond timescales, otherwise
/// converted by CoreMedia; 0 for invalid times.
pub fn rtp_timestamp_90khz(pts: CMTime) -> u32 {
    if pts.flags.contains(CMTimeFlags::Valid) && pts.timescale > 0 {
        if pts.timescale == 1_000_000_000 {
            policy::rtp_timestamp_90khz_from_ns(pts.value)
        } else {
            // SAFETY: Converting a valid CMTime value has no preconditions.
            let scaled = unsafe { pts.convert_scale(90_000, CMTimeRoundingMethod::Default) };
            scaled.value as u32
        }
    } else {
        0
    }
}

unsafe extern "C-unwind" fn vt_output_callback(
    callback_ctx: *mut c_void,
    frame_ctx: *mut c_void,
    status: i32,
    encode_flags: VTEncodeInfoFlags,
    encoded_sample: *mut CMSampleBuffer,
) {
    if callback_ctx.is_null() {
        return;
    }
    // SAFETY: The refcon is the callback box of the session, alive until the session is
    // invalidated.
    let cookie = unsafe { &*callback_ctx.cast::<EncoderCookie>() };
    let Some(session) = cookie.session() else {
        return;
    };
    let (was_forced_key_frame, submit_us) = policy::unpack_source_refcon(frame_ctx as usize);
    if status == 0 && encode_flags.contains(VTEncodeInfoFlags::FrameDropped) {
        if was_forced_key_frame {
            session.intra_after_skip();
        }
        session.report_skip();
        return;
    }
    // SAFETY: VideoToolbox passes a valid sample buffer (or null) for the callback's duration.
    let Some(sample) = (unsafe { encoded_sample.as_ref() }) else {
        session.arm_key_frame();
        return;
    };
    if status != 0 {
        session.arm_key_frame();
        return;
    }
    let stamp_us = uptime_ns() / 1_000;
    let encode_cost_ns = policy::encode_cost_ns(submit_us, stamp_us);
    // SAFETY: `sample` is live for the callback.
    let pts = unsafe { sample.presentation_time_stamp() };
    let rtp_ticks = rtp_timestamp_90khz(pts);
    session.on_encoded(sample, rtp_ticks, encode_cost_ns);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtp_timestamps_of_cm_times() {
        // SAFETY: CMTimeMake only builds a value.
        let ns = unsafe { CMTime::new(2_000_000_000, 1_000_000_000) };
        assert_eq!(rtp_timestamp_90khz(ns), 180_000);
        // SAFETY: As above.
        let ms = unsafe { CMTime::new(1500, 1000) };
        assert_eq!(rtp_timestamp_90khz(ms), 135_000);
        let invalid = CMTime {
            value: 5,
            timescale: 1000,
            flags: CMTimeFlags(0),
            epoch: 0,
        };
        assert_eq!(rtp_timestamp_90khz(invalid), 0);
    }

    #[test]
    fn bitrate_cap_updates() {
        let encoder = VideoEncoder::new(None, false);
        encoder.configure_bitrate(25_000_000, None, 4_000_000);
        assert_eq!(encoder.update_bitrate_cap(Some(2)), Some(2_000_000));
        assert_eq!(encoder.target_bitrate_bps(), 2_000_000);
        assert!(encoder.enqueue_target_bitrate(1_000_000));
        assert!(!encoder.enqueue_target_bitrate(0));
        assert!(!encoder.enqueue_target_bitrate(1_000_000));
        assert_eq!(encoder.target_bitrate_bps(), 1_000_000);
        encoder.configure_bitrate(6_000_000, Some(6_000_000), 6_000_000);
        assert!(!encoder.enqueue_target_bitrate(300_000));
        assert_eq!(encoder.target_bitrate_bps(), 6_000_000);
        assert_eq!(encoder.update_bitrate_cap(None), None);
    }

    #[test]
    fn stats_snapshot() {
        let stats = EncodeTally {
            frames_encoded: 30,
            encode_ns_sum: 60_000_000,
            first_stamp_ns: 1_000_000_000,
            prev_stamp_ns: 2_000_000_000,
            ..EncodeTally::default()
        };
        let snap = stats.snapshot();
        assert_eq!(snap.fps, 30.0);
        assert_eq!(snap.avg_encode_ms, 2.0);
        assert_eq!(snap.name, "VideoToolbox Low Latency");
        assert_eq!(EncodeTally::default().snapshot().fps, 0.0);
    }

    #[test]
    fn profile_constants_match_names() {
        for profile in [
            ProfileLevel::HevcMainAuto,
            ProfileLevel::H264(H264Profile::High, H264Level::L5_2),
            ProfileLevel::H264(H264Profile::Baseline, H264Level::Auto),
            ProfileLevel::H264(H264Profile::Main, H264Level::L3_1),
        ] {
            assert_eq!(profile_level_cf(profile).to_string(), profile.name());
        }
    }
}
