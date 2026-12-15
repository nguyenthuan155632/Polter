//! Hardware H.264/HEVC encoding with VideoToolbox and hand-off of encoded frames to the RTC
//! packetizer: the video half of a transport session.

use std::ffi::{c_char, c_int, c_void};
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType,
};
use objc2_core_media::{
    kCMBlockBufferNoErr, kCMSampleAttachmentKey_NotSync, kCMVideoCodecType_H264,
    kCMVideoCodecType_HEVC, CMFormatDescription, CMSampleBuffer, CMTime, CMTimeFlags,
    CMTimeRoundingMethod,
};
use objc2_core_video::{
    kCVImageBufferColorPrimaries_ITU_R_709_2, kCVImageBufferTransferFunction_ITU_R_709_2,
    kCVImageBufferYCbCrMatrix_ITU_R_709_2, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use objc2_video_toolbox::*;

use crate::cf::first_attachment;
use crate::clock::uptime_ns;
use crate::limits::{H264Level, H264Profile, ProfileLevel};
use crate::pixel::PixelBuffer;
use crate::policy;
use crate::transport::{Callback, VideoCodec, VideoFrame, VideoFrameSink};

extern "C-unwind" {
    fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
        video_desc: &CMFormatDescription,
        parameter_set_index: usize,
        parameter_set_pointer_out: *mut *const u8,
        parameter_set_size_out: *mut usize,
        parameter_set_count_out: *mut usize,
        nal_unit_header_length_out: *mut c_int,
    ) -> i32;
    fn CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
        video_desc: &CMFormatDescription,
        parameter_set_index: usize,
        parameter_set_pointer_out: *mut *const u8,
        parameter_set_size_out: *mut usize,
        parameter_set_count_out: *mut usize,
        nal_unit_header_length_out: *mut c_int,
    ) -> i32;
}

/// Encoder statistics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoStats {
    /// Encoded width.
    pub width: i64,
    /// Encoded height.
    pub height: i64,
    /// Frames handed to the packetizer.
    pub frames_encoded: i64,
    /// Sum of encode durations.
    pub total_encode_ns: u64,
    /// Uptime of the first sent frame.
    pub first_frame_uptime_ns: u64,
    /// Uptime of the last sent frame.
    pub last_frame_uptime_ns: u64,
    /// Encoder display name.
    pub encoder_display_name: String,
}

impl Default for VideoStats {
    fn default() -> VideoStats {
        VideoStats {
            width: 0,
            height: 0,
            frames_encoded: 0,
            total_encode_ns: 0,
            first_frame_uptime_ns: 0,
            last_frame_uptime_ns: 0,
            encoder_display_name: "VideoToolbox Low Latency".to_string(),
        }
    }
}

/// Derived encoder figures for snapshots and stats.
#[derive(Debug, Clone, PartialEq)]
pub struct EncoderSnapshot {
    /// Encoded width.
    pub width: i64,
    /// Encoded height.
    pub height: i64,
    /// Frames encoded.
    pub frames: i64,
    /// Average frame rate between the first and last frame (0 under 50 ms).
    pub fps: f64,
    /// Total encode time in seconds.
    pub total_encode_sec: f64,
    /// Average encode time in ms.
    pub avg_encode_ms: f64,
    /// Encoder display name.
    pub name: String,
}

impl VideoStats {
    /// Average rate and encode time derived from the counters.
    pub fn snapshot(&self) -> EncoderSnapshot {
        let elapsed_sec = if self.last_frame_uptime_ns > self.first_frame_uptime_ns {
            (self.last_frame_uptime_ns - self.first_frame_uptime_ns) as f64 / 1_000_000_000.0
        } else {
            0.0
        };
        let avg_fps = if elapsed_sec > 0.05 {
            self.frames_encoded as f64 / elapsed_sec
        } else {
            0.0
        };
        let total_encode_sec = self.total_encode_ns as f64 / 1_000_000_000.0;
        let avg_encode_ms = if self.frames_encoded > 0 {
            (self.total_encode_ns as f64 / 1_000_000.0) / self.frames_encoded as f64
        } else {
            0.0
        };
        EncoderSnapshot {
            width: self.width,
            height: self.height,
            frames: self.frames_encoded,
            fps: avg_fps,
            total_encode_sec,
            avg_encode_ms,
            name: self.encoder_display_name.clone(),
        }
    }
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
struct VtSession(CFRetained<VTCompressionSession>);

// SAFETY: VideoToolbox compression sessions are internally synchronized; the encoder only sets
// properties, encodes and invalidates, which VideoToolbox allows from any thread.
unsafe impl Send for VtSession {}
// SAFETY: See `Send`.
unsafe impl Sync for VtSession {}

/// Target of the output callback: a weak, detachable link back to the encoder.
struct CallbackBox {
    session: Mutex<Weak<EncoderInner>>,
}

impl CallbackBox {
    fn session(&self) -> Option<Arc<EncoderInner>> {
        lock(&self.session).upgrade()
    }

    fn detach(&self) {
        *lock(&self.session) = Weak::new();
    }
}

/// A live compression session with its callback box.
struct OwnedVtEncoder {
    session: VtSession,
    callback_box: NonNull<CallbackBox>,
    is_low_latency_rate_control: bool,
}

// SAFETY: The callback box is a heap allocation owned by this value and only freed by
// `invalidate_and_release`; its contents are behind a mutex.
unsafe impl Send for OwnedVtEncoder {}

impl OwnedVtEncoder {
    fn invalidate_and_release(self) {
        // SAFETY: The box stays allocated until the end of this function.
        unsafe { self.callback_box.as_ref() }.detach();
        // SAFETY: Invalidating a session we own is always allowed.
        unsafe { self.session.0.invalidate() };
        // SAFETY: The box came from `Box::into_raw` and the invalidated session no longer
        // delivers callbacks that could reference it.
        drop(unsafe { Box::from_raw(self.callback_box.as_ptr()) });
    }
}

struct EncodeState {
    is_closed: bool,
    vt_encoder: Option<OwnedVtEncoder>,
    vt_width: i32,
    vt_height: i32,
    target_fps: i64,
    last_encode_timestamp_ns: i64,
    applied_expected_fps: i64,
    applied_settle_active: bool,
    is_post_stop_settle: bool,
    is_hevc: bool,
    profile_level: ProfileLevel,
}

struct KeyFrameState {
    pending_key_frame: bool,
    key_frame_drop_count: i64,
    on_frame_dropped: Option<Callback>,
}

struct BitrateState {
    target_bitrate_bps: i64,
    max_bitrate_cap_bps: i64,
    fixed_benchmark_bitrate_bps: Option<i64>,
    pending_bitrate_bps: Option<i64>,
}

struct PacketizeState {
    sink: Option<Arc<dyn VideoFrameSink>>,
    contiguous_scratch: Vec<u8>,
}

struct EncoderInner {
    weak_self: Weak<EncoderInner>,
    allow_software_encoder: bool,
    encode: Mutex<EncodeState>,
    key_frame: Mutex<KeyFrameState>,
    bitrate: Mutex<BitrateState>,
    packetize: Mutex<PacketizeState>,
    stats: Mutex<VideoStats>,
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

fn cf_bool(value: bool) -> &'static CFBoolean {
    CFBoolean::new(value)
}

fn set_property(session: &VTCompressionSession, key: &CFString, value: &CFType) {
    // SAFETY: Keys are VideoToolbox property constants and values have the documented types.
    let _ = unsafe { VTSessionSetProperty(session, key, Some(value)) };
}

impl VideoEncoder {
    /// Creates an idle encoder sending to `sink`; `allow_software_encoder` permits the software
    /// fallback when no hardware encoder can be created.
    pub fn new(
        sink: Option<Arc<dyn VideoFrameSink>>,
        allow_software_encoder: bool,
    ) -> VideoEncoder {
        let inner = Arc::new_cyclic(|weak| EncoderInner {
            weak_self: weak.clone(),
            allow_software_encoder,
            encode: Mutex::new(EncodeState {
                is_closed: false,
                vt_encoder: None,
                vt_width: 0,
                vt_height: 0,
                target_fps: 30,
                last_encode_timestamp_ns: 0,
                applied_expected_fps: 30,
                applied_settle_active: false,
                is_post_stop_settle: false,
                is_hevc: false,
                profile_level: ProfileLevel::H264(H264Profile::High, H264Level::L5_0),
            }),
            key_frame: Mutex::new(KeyFrameState {
                pending_key_frame: false,
                key_frame_drop_count: 0,
                on_frame_dropped: None,
            }),
            bitrate: Mutex::new(BitrateState {
                target_bitrate_bps: 4_000_000,
                max_bitrate_cap_bps: 25_000_000,
                fixed_benchmark_bitrate_bps: None,
                pending_bitrate_bps: None,
            }),
            packetize: Mutex::new(PacketizeState {
                sink,
                contiguous_scratch: Vec::new(),
            }),
            stats: Mutex::new(VideoStats::default()),
        });
        VideoEncoder { inner }
    }

    /// Applies the negotiated codec, frame rate and profile/level.
    pub fn configure_codec(&self, is_hevc: bool, fps: i64, profile_level: ProfileLevel) {
        let mut state = lock(&self.inner.encode);
        state.is_hevc = is_hevc;
        state.target_fps = fps.max(1);
        state.profile_level = profile_level;
    }

    /// Applies the negotiated bitrate cap, fixed benchmark rate and initial target.
    pub fn configure_bitrate(&self, cap_bps: i64, fixed_bps: Option<i64>, initial_bps: i64) {
        let mut b = lock(&self.inner.bitrate);
        b.max_bitrate_cap_bps = cap_bps;
        b.fixed_benchmark_bitrate_bps = fixed_bps;
        b.target_bitrate_bps = initial_bps;
        b.pending_bitrate_bps = None;
    }

    /// Sets the encoder name reported in stats.
    pub fn set_encoder_display_name(&self, name: &str) {
        lock(&self.inner.stats).encoder_display_name = name.to_string();
    }

    /// Sets the encoder's target frame rate (ignored unless positive).
    pub fn set_target_fps(&self, fps: i64) {
        if fps > 0 {
            lock(&self.inner.encode).target_fps = fps;
        }
    }

    /// Applies a viewer bitrate cap; returns the new cap when the RTC bitrate limits must follow
    /// (that is, unless a fixed benchmark rate is active).
    pub fn update_bitrate_cap(&self, max_bitrate_mbps: Option<i64>) -> Option<i64> {
        let mut b = lock(&self.inner.bitrate);
        let new_cap_bps = policy::bitrate_cap_bps(max_bitrate_mbps);
        b.max_bitrate_cap_bps = new_cap_bps;
        let current_effective_bps = b.pending_bitrate_bps.unwrap_or(b.target_bitrate_bps);
        if current_effective_bps > new_cap_bps {
            b.target_bitrate_bps = new_cap_bps;
            b.pending_bitrate_bps = Some(new_cap_bps);
        } else if b.target_bitrate_bps > new_cap_bps {
            b.target_bitrate_bps = new_cap_bps;
        }
        if b.fixed_benchmark_bitrate_bps.is_none() {
            Some(new_cap_bps)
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
        let effective_prev = b.target_bitrate_bps.min(b.max_bitrate_cap_bps);
        let clamped = policy::clamp_target_bitrate(bps, b.max_bitrate_cap_bps);
        b.target_bitrate_bps = clamped;
        b.pending_bitrate_bps = Some(clamped);
        policy::bitrate_dropped(effective_prev, clamped)
    }

    /// Requests a key frame for the next encoded frame.
    pub fn arm_key_frame(&self) {
        self.inner.arm_key_frame();
    }

    /// Requests a key frame after the encoder dropped a forced one.
    pub fn arm_key_frame_after_drop(&self) {
        self.inner.arm_key_frame_after_drop();
    }

    /// Clears the dropped-key-frame counter.
    pub fn clear_key_frame_drop_count(&self) {
        lock(&self.inner.key_frame).key_frame_drop_count = 0;
    }

    /// Sets the callback fired when the encoder drops a frame.
    pub fn set_on_frame_dropped(&self, callback: Option<Callback>) {
        lock(&self.inner.key_frame).on_frame_dropped = callback;
    }

    /// Fires the frame-dropped callback.
    pub fn notify_frame_dropped(&self) {
        self.inner.notify_frame_dropped();
    }

    /// Replaces the packetizer receiving encoded frames.
    pub fn set_sink(&self, sink: Option<Arc<dyn VideoFrameSink>>) {
        lock(&self.inner.packetize).sink = sink;
    }

    /// Marks the next frames as post-stop settle refinements (or live frames).
    pub fn set_post_stop_settle(&self, active: bool) {
        lock(&self.inner.encode).is_post_stop_settle = active;
    }

    /// Encoder statistics.
    pub fn stats(&self) -> VideoStats {
        lock(&self.inner.stats).clone()
    }

    /// Encoder figures derived from the statistics.
    pub fn encoder_snapshot(&self) -> EncoderSnapshot {
        lock(&self.inner.stats).snapshot()
    }

    /// Stops encoding: no frame is accepted afterwards, the session is invalidated and the sink
    /// is released.
    pub fn close(&self) {
        let encoder = {
            let mut state = lock(&self.inner.encode);
            state.is_closed = true;
            state.vt_encoder.take()
        };
        if let Some(encoder) = encoder {
            encoder.invalidate_and_release();
        }
        lock(&self.inner.packetize).sink = None;
        lock(&self.inner.key_frame).on_frame_dropped = None;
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
    session: Option<VtSession>,
    old_encoder: Option<OwnedVtEncoder>,
    low_latency: bool,
    should_force_kf: bool,
    frame_duration_ns: i64,
    expected_fps_update: Option<i64>,
    settle_active: bool,
}

impl EncoderInner {
    fn arm_key_frame(&self) {
        lock(&self.key_frame).pending_key_frame = true;
    }

    fn arm_key_frame_after_drop(&self) {
        let mut k = lock(&self.key_frame);
        k.pending_key_frame = true;
        k.key_frame_drop_count += 1;
    }

    fn notify_frame_dropped(&self) {
        let callback = lock(&self.key_frame).on_frame_dropped.clone();
        if let Some(callback) = callback {
            callback();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_bitrate_properties(
        &self,
        session: &VTCompressionSession,
        bps: i64,
        is_fixed: bool,
        is_settle: bool,
        is_key_frame: bool,
        pixels: i64,
        low_latency: bool,
    ) {
        let cap_bps = if !is_fixed && is_settle && !is_key_frame {
            lock(&self.bitrate).max_bitrate_cap_bps
        } else {
            0
        };
        let effective =
            policy::effective_bitrate_bps(bps, is_fixed, is_settle, is_key_frame, pixels, cap_bps);
        let clamped = policy::MIN_BITRATE_BPS.max(effective);
        // SAFETY: Reading an immutable VideoToolbox key constant.
        let key = unsafe { kVTCompressionPropertyKey_AverageBitRate };
        set_property(session, key, &CFNumber::new_i64(clamped));
        if !low_latency {
            let bytes_limit = policy::data_rate_limit_bytes(clamped, is_settle);
            let bytes = CFNumber::new_i64(bytes_limit);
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
        codec_type: u32,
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
                codec_type,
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

    fn ensure_encoder_locked(
        &self,
        state: &mut EncodeState,
        width: i32,
        height: i32,
    ) -> (Option<VtSession>, Option<OwnedVtEncoder>, bool) {
        if let Some(encoder) = &state.vt_encoder {
            if state.vt_width == width && state.vt_height == height {
                return (
                    Some(encoder.session.clone()),
                    None,
                    encoder.is_low_latency_rate_control,
                );
            }
        }
        let old_encoder = state.vt_encoder.take();
        state.vt_width = 0;
        state.vt_height = 0;

        let codec_type = if state.is_hevc {
            kCMVideoCodecType_HEVC
        } else {
            kCMVideoCodecType_H264
        };
        let is_4k = policy::is_4k(i64::from(width), i64::from(height));
        let use_low_latency_rate_control = !state.is_hevc;
        // SAFETY: Reading immutable VideoToolbox / CoreVideo key constants.
        let (require_hw, low_latency_key, format_key, iosurface_key) = unsafe {
            (
                kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
                kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
                kCVPixelBufferPixelFormatTypeKey,
                kCVPixelBufferIOSurfacePropertiesKey,
            )
        };
        let yes: &CFType = cf_bool(true);
        let low_latency_spec = CFDictionary::<CFString, CFType>::from_slices(
            &[require_hw, low_latency_key],
            &[yes, yes],
        );
        let fallback_spec = CFDictionary::<CFString, CFType>::from_slices(&[require_hw], &[yes]);
        let pixel_format =
            CFNumber::new_i64(i64::from(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange));
        let iosurface = CFDictionary::<CFString, CFType>::empty();
        let attrs = CFDictionary::<CFString, CFType>::from_slices(
            &[format_key, iosurface_key],
            &[&pixel_format, &iosurface],
        );

        let callback_box = Box::new(CallbackBox {
            session: Mutex::new(self.weak_self.clone()),
        });
        let callback_box = NonNull::from(Box::leak(callback_box));
        let refcon = callback_box.as_ptr().cast::<c_void>();
        let mut low_latency_rate_control = use_low_latency_rate_control;
        let mut created = None;
        if use_low_latency_rate_control {
            created = self.create_session(
                width,
                height,
                codec_type,
                Some(low_latency_spec.as_opaque()),
                attrs.as_opaque(),
                refcon,
            );
        }
        if created.is_none() {
            low_latency_rate_control = false;
            created = self.create_session(
                width,
                height,
                codec_type,
                Some(fallback_spec.as_opaque()),
                attrs.as_opaque(),
                refcon,
            );
        }
        if created.is_none() && self.allow_software_encoder {
            created =
                self.create_session(width, height, codec_type, None, attrs.as_opaque(), refcon);
        }
        let Some(created) = created else {
            // SAFETY: The box came from `Box::leak` and no session references it.
            drop(unsafe { Box::from_raw(callback_box.as_ptr()) });
            return (None, old_encoder, false);
        };

        let init_expected_fps = state.target_fps.max(1);
        // SAFETY: Reading immutable VideoToolbox / CoreVideo constants.
        unsafe {
            let no: &CFType = cf_bool(false);
            let core_props: [(&CFString, &CFType); 9] = [
                (kVTCompressionPropertyKey_RealTime, yes),
                (kVTCompressionPropertyKey_AllowFrameReordering, no),
                (
                    kVTCompressionPropertyKey_ProfileLevel,
                    profile_level_cf(state.profile_level),
                ),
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
                    &CFNumber::new_i64(init_expected_fps),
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
            for (key, value) in core_props {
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
        self.apply_bitrate_properties(
            &created,
            init_bps,
            init_fixed,
            false,
            false,
            0,
            low_latency_rate_control,
        );

        let max_delay_count = if state.is_hevc && is_4k { 1 } else { 0 };
        // SAFETY: Reading immutable VideoToolbox constants.
        unsafe {
            let optional_props: [(&CFString, &CFType); 3] = [
                (
                    kVTCompressionPropertyKey_MaxFrameDelayCount,
                    &CFNumber::new_i64(max_delay_count),
                ),
                (
                    kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality,
                    yes,
                ),
                (
                    kVTCompressionPropertyKey_MaxAllowedFrameQP,
                    &CFNumber::new_i64(51),
                ),
            ];
            for (key, value) in optional_props {
                set_property(&created, key, value);
            }
        }

        // SAFETY: Preparing a freshly created session has no other preconditions.
        let _ = unsafe { created.prepare_to_encode_frames() };

        let session = VtSession(created);
        state.vt_encoder = Some(OwnedVtEncoder {
            session: session.clone(),
            callback_box,
            is_low_latency_rate_control: low_latency_rate_control,
        });
        state.vt_width = width;
        state.vt_height = height;
        state.last_encode_timestamp_ns = 0;
        state.applied_expected_fps = init_expected_fps;
        state.applied_settle_active = false;
        {
            let mut stats = lock(&self.stats);
            stats.width = i64::from(width);
            stats.height = i64::from(height);
        }
        (Some(session), old_encoder, low_latency_rate_control)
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
            old_encoder: None,
            low_latency: false,
            should_force_kf: false,
            frame_duration_ns: 0,
            expected_fps_update: None,
            settle_active: false,
        };
        if state.is_closed {
            return none;
        }
        let (enc, old, is_ll) = self.ensure_encoder_locked(&mut state, width, height);
        let (kf, kf_dropped) = {
            let mut k = lock(&self.key_frame);
            let result = force_key_frame || k.pending_key_frame;
            k.pending_key_frame = false;
            (result, k.key_frame_drop_count > 0)
        };
        let Some(enc) = enc else {
            return PushDecision {
                old_encoder: old,
                should_force_kf: kf,
                ..none
            };
        };

        let settle_mode = state.is_post_stop_settle && !kf;
        let enc_fps = state.target_fps.max(1);
        let clamped_delta_ns = policy::clamped_frame_duration_ns(
            state.last_encode_timestamp_ns,
            timestamp_ns,
            enc_fps,
            settle_mode,
        );
        if timestamp_ns > state.last_encode_timestamp_ns {
            state.last_encode_timestamp_ns = timestamp_ns;
        }

        let is_4k = policy::is_4k(i64::from(width), i64::from(height));
        let target_bps = if settle_mode || kf {
            lock(&self.bitrate).target_bitrate_bps
        } else {
            0
        };
        let (desired_expected_fps, settle_active) = policy::expected_frame_rate(
            settle_mode,
            kf,
            state.is_post_stop_settle,
            kf_dropped,
            enc_fps,
            target_bps,
            is_4k,
        );
        let next_expected_fps = if desired_expected_fps != state.applied_expected_fps {
            state.applied_expected_fps = desired_expected_fps;
            Some(desired_expected_fps)
        } else {
            None
        };
        if next_expected_fps.is_some() || settle_active != state.applied_settle_active {
            state.applied_settle_active = settle_active;
            let mut b = lock(&self.bitrate);
            if b.pending_bitrate_bps.is_none() {
                b.pending_bitrate_bps = Some(b.target_bitrate_bps);
            }
        }
        PushDecision {
            session: Some(enc),
            old_encoder: old,
            low_latency: is_ll,
            should_force_kf: kf,
            frame_duration_ns: clamped_delta_ns,
            expected_fps_update: next_expected_fps,
            settle_active,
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
        if let Some(old) = decision.old_encoder {
            old.invalidate_and_release();
        }
        let Some(session) = decision.session else {
            return;
        };

        // Apply pending encoder property updates outside the encode lock.
        let new_bps = lock(&self.bitrate).pending_bitrate_bps.take();
        let frame_pixels = i64::from(width) * i64::from(height);
        if let Some(new_bps) = new_bps {
            self.apply_bitrate_properties(
                &session.0,
                new_bps,
                false,
                decision.settle_active,
                decision.should_force_kf,
                frame_pixels,
                decision.low_latency,
            );
        }
        if let Some(fps) = decision.expected_fps_update {
            // SAFETY: Reading an immutable VideoToolbox key constant.
            let key = unsafe { kVTCompressionPropertyKey_ExpectedFrameRate };
            set_property(&session.0, key, &CFNumber::new_i64(fps));
        }

        // SAFETY: CMTimeMake only builds a value.
        let (pts, duration) = unsafe {
            (
                CMTime::new(timestamp_ns, 1_000_000_000),
                CMTime::new(decision.frame_duration_ns, 1_000_000_000),
            )
        };
        let encode_start_us = uptime_ns() / 1_000;
        let refcon = policy::pack_source_refcon(encode_start_us, decision.should_force_kf);
        let force_props = if decision.should_force_kf {
            // SAFETY: Reading an immutable VideoToolbox key constant.
            let key = unsafe { kVTEncodeFrameOptionKey_ForceKeyFrame };
            let yes: &CFType = cf_bool(true);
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
        if status != 0 && decision.should_force_kf {
            self.arm_key_frame();
        }
    }

    fn handle_encoded_sample(
        &self,
        sample: &CMSampleBuffer,
        rtp_ts_90k: u32,
        encode_duration_ns: u64,
    ) {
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
                    !dict.bool_value(key).unwrap_or(false)
                } else {
                    true
                }
            }
        };

        // SAFETY: `format` is a live format description.
        let sample_is_hevc = unsafe { format.media_sub_type() } == kCMVideoCodecType_HEVC;

        let mut vps: Option<&[u8]> = None;
        let mut sps: Option<&[u8]> = None;
        let mut pps: Option<&[u8]> = None;
        if is_keyframe {
            if sample_is_hevc {
                let mut param_count: usize = 0;
                // SAFETY: Valid out-pointer; null outputs are allowed.
                let _ = unsafe {
                    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                        &format,
                        0,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        &mut param_count,
                        std::ptr::null_mut(),
                    )
                };
                let mut sets: Vec<&[u8]> = Vec::new();
                for idx in 0..param_count.min(policy::MAX_HEVC_PARAMETER_SETS) {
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
            } else {
                sps = h264_parameter_set(&format, 0);
                pps = h264_parameter_set(&format, 1);
            }
        }

        let mut length_at_offset: usize = 0;
        let mut total_len: usize = 0;
        let mut data_ptr: *mut c_char = std::ptr::null_mut();
        // SAFETY: Valid out-pointers for the block buffer query.
        let ptr_status =
            unsafe { block.data_pointer(0, &mut length_at_offset, &mut total_len, &mut data_ptr) };
        let is_contiguous = ptr_status == kCMBlockBufferNoErr
            && !data_ptr.is_null()
            && length_at_offset == total_len
            && total_len > 0;
        if !is_contiguous {
            // SAFETY: Reading the length of a live block buffer.
            total_len = unsafe { block.data_length() };
            if total_len == 0 {
                return;
            }
        }

        let now_ns = uptime_ns();
        let sent_ok = {
            let mut p = lock(&self.packetize);
            let PacketizeState {
                sink,
                contiguous_scratch,
            } = &mut *p;
            match sink {
                None => false,
                Some(sink) => {
                    let data: Option<&[u8]> = if is_contiguous {
                        // SAFETY: The block buffer is contiguous for `total_len` bytes at
                        // `data_ptr` and stays alive for this scope.
                        Some(unsafe {
                            std::slice::from_raw_parts(data_ptr.cast::<u8>(), total_len)
                        })
                    } else {
                        if contiguous_scratch.len() < total_len {
                            *contiguous_scratch = vec![0u8; total_len];
                        }
                        // SAFETY: The destination holds at least `total_len` bytes.
                        let copy_status = unsafe {
                            block.copy_data_bytes(
                                0,
                                total_len,
                                NonNull::new_unchecked(contiguous_scratch.as_mut_ptr().cast()),
                            )
                        };
                        if copy_status == kCMBlockBufferNoErr {
                            Some(&contiguous_scratch[..total_len])
                        } else {
                            None
                        }
                    };
                    match data {
                        None => false,
                        Some(data) => {
                            let frame = VideoFrame {
                                codec: if sample_is_hevc {
                                    VideoCodec::H265
                                } else {
                                    VideoCodec::H264
                                },
                                data,
                                len: total_len,
                                is_avcc: 1,
                                rtp_timestamp_90khz: rtp_ts_90k,
                                is_keyframe: i32::from(is_keyframe),
                                vps,
                                vps_len: vps.map_or(0, <[u8]>::len),
                                sps,
                                sps_len: sps.map_or(0, <[u8]>::len),
                                pps,
                                pps_len: pps.map_or(0, <[u8]>::len),
                            };
                            let send_rc = sink.send_video_frame_ex(&frame);
                            if send_rc <= 0 {
                                lock(&self.key_frame).pending_key_frame = true;
                                false
                            } else {
                                true
                            }
                        }
                    }
                }
            }
        };
        if sent_ok {
            if is_keyframe {
                lock(&self.key_frame).key_frame_drop_count = 0;
            }
            let mut stats = lock(&self.stats);
            if stats.first_frame_uptime_ns == 0 {
                stats.first_frame_uptime_ns = now_ns;
            }
            stats.last_frame_uptime_ns = now_ns;
            stats.total_encode_ns = stats.total_encode_ns.wrapping_add(encode_duration_ns);
            stats.frames_encoded += 1;
        }
    }
}

impl Drop for EncoderInner {
    fn drop(&mut self) {
        let encoder = lock(&self.encode).vt_encoder.take();
        if let Some(encoder) = encoder {
            encoder.invalidate_and_release();
        }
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
    output_callback_ref_con: *mut c_void,
    source_frame_ref_con: *mut c_void,
    status: i32,
    info_flags: VTEncodeInfoFlags,
    sample_buffer: *mut CMSampleBuffer,
) {
    if output_callback_ref_con.is_null() {
        return;
    }
    // SAFETY: The refcon is the callback box of the session, alive until the session is
    // invalidated.
    let callback_box = unsafe { &*output_callback_ref_con.cast::<CallbackBox>() };
    let Some(session) = callback_box.session() else {
        return;
    };
    let (was_forced_key_frame, encode_start_us) =
        policy::unpack_source_refcon(source_frame_ref_con as usize);
    if status == 0 && info_flags.contains(VTEncodeInfoFlags::FrameDropped) {
        if was_forced_key_frame {
            session.arm_key_frame_after_drop();
        }
        session.notify_frame_dropped();
        return;
    }
    // SAFETY: VideoToolbox passes a valid sample buffer (or null) for the callback's duration.
    let Some(sample) = (unsafe { sample_buffer.as_ref() }) else {
        session.arm_key_frame();
        return;
    };
    if status != 0 {
        session.arm_key_frame();
        return;
    }
    let now_us = uptime_ns() / 1_000;
    let encode_duration_ns = policy::encode_duration_ns(encode_start_us, now_us);
    // SAFETY: `sample` is live for the callback.
    let pts = unsafe { sample.presentation_time_stamp() };
    let rtp_ts_90k = rtp_timestamp_90khz(pts);
    session.handle_encoded_sample(sample, rtp_ts_90k, encode_duration_ns);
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
        let stats = VideoStats {
            frames_encoded: 30,
            total_encode_ns: 60_000_000,
            first_frame_uptime_ns: 1_000_000_000,
            last_frame_uptime_ns: 2_000_000_000,
            ..VideoStats::default()
        };
        let snap = stats.snapshot();
        assert_eq!(snap.fps, 30.0);
        assert_eq!(snap.avg_encode_ms, 2.0);
        assert_eq!(snap.name, "VideoToolbox Low Latency");
        assert_eq!(VideoStats::default().snapshot().fps, 0.0);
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
