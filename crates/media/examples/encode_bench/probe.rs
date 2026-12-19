//! What VideoToolbox accepts on this machine, asked directly of the framework.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{kCMVideoCodecType_H264, kCMVideoCodecType_HEVC, CMSampleBuffer, CMTime};
use objc2_core_video::{
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use objc2_video_toolbox::*;

use crate::bench::PicturePool;
use crate::scenes::{Nv12, Scene, SceneKind};

static OUTPUTS: AtomicUsize = AtomicUsize::new(0);
static DROPS: AtomicUsize = AtomicUsize::new(0);
static SIZES: Mutex<Vec<(usize, Instant)>> = Mutex::new(Vec::new());
/// Per output: key frame, LTR acknowledgement token.
static LTR: Mutex<Vec<(bool, Option<i64>)>> = Mutex::new(Vec::new());

extern "C" {
    fn CFArrayGetCount(array: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
    fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
    fn CFBooleanGetValue(boolean: *const c_void) -> u8;
    fn CFNumberGetValue(number: *const c_void, number_type: isize, value: *mut c_void) -> u8;
}

/// Key frame flag and LTR token of an encoded sample.
fn ltr_facts(sample: &CMSampleBuffer) -> (bool, Option<i64>) {
    // SAFETY: Reading the attachments of a live sample.
    let Some(array) = (unsafe { sample.sample_attachments_array(false) }) else {
        return (true, None);
    };
    let raw = (&*array as *const objc2_core_foundation::CFArray).cast::<c_void>();
    // SAFETY: `raw` is a live CFArray of CFDictionary values; keys are CF constants.
    unsafe {
        if CFArrayGetCount(raw) < 1 {
            return (true, None);
        }
        let dict = CFArrayGetValueAtIndex(raw, 0);
        let not_sync = CFDictionaryGetValue(
            dict,
            (objc2_core_media::kCMSampleAttachmentKey_NotSync as *const CFString).cast(),
        );
        let key = not_sync.is_null() || CFBooleanGetValue(not_sync) == 0;
        let token = CFDictionaryGetValue(
            dict,
            (kVTSampleAttachmentKey_RequireLTRAcknowledgementToken as *const CFString).cast(),
        );
        let token = (!token.is_null()).then(|| {
            let mut value = 0i64;
            CFNumberGetValue(token, 4, (&mut value as *mut i64).cast());
            value
        });
        (key, token)
    }
}

unsafe extern "C-unwind" fn on_output(
    _ctx: *mut c_void,
    _frame: *mut c_void,
    status: i32,
    flags: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    if status == 0 && flags.contains(VTEncodeInfoFlags::FrameDropped) {
        DROPS.fetch_add(1, Ordering::SeqCst);
        return;
    }
    // SAFETY: VideoToolbox passes a valid sample buffer (or null) for the callback's duration.
    if let Some(sample) = unsafe { sample.as_ref() } {
        // SAFETY: As above.
        let len = unsafe { sample.total_sample_size() };
        LTR.lock().unwrap().push(ltr_facts(sample));
        OUTPUTS.fetch_add(1, Ordering::SeqCst);
        SIZES.lock().unwrap().push((len, Instant::now()));
    }
}

fn create(
    codec: u32,
    width: i32,
    height: i32,
    low_latency: bool,
) -> Result<CFRetained<VTCompressionSession>, i32> {
    // SAFETY: Reading immutable VideoToolbox / CoreVideo key constants.
    let (require_hw, ll_key, format_key, iosurface_key) = unsafe {
        (
            kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
            kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
            kCVPixelBufferPixelFormatTypeKey,
            kCVPixelBufferIOSurfacePropertiesKey,
        )
    };
    let yes: &CFType = CFBoolean::new(true);
    let spec = if low_latency {
        CFDictionary::<CFString, CFType>::from_slices(&[require_hw, ll_key], &[yes, yes])
    } else {
        CFDictionary::<CFString, CFType>::from_slices(&[require_hw], &[yes])
    };
    let fourcc = CFNumber::new_i64(i64::from(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange));
    let iosurface = CFDictionary::<CFString, CFType>::empty();
    let attrs = CFDictionary::<CFString, CFType>::from_slices(
        &[format_key, iosurface_key],
        &[&fourcc, &iosurface],
    );
    let mut out: *mut VTCompressionSession = std::ptr::null_mut();
    // SAFETY: Valid CF arguments and out-pointer; the callback ignores its refcon.
    let status = unsafe {
        VTCompressionSession::create(
            None,
            width,
            height,
            codec,
            Some(spec.as_opaque()),
            Some(attrs.as_opaque()),
            None,
            Some(on_output),
            std::ptr::null_mut(),
            NonNull::from(&mut out),
        )
    };
    if status != 0 {
        return Err(status);
    }
    // SAFETY: A created session is returned +1.
    Ok(unsafe { CFRetained::from_raw(NonNull::new(out).ok_or(-1)?) })
}

fn set(session: &VTCompressionSession, key: &CFString, value: &CFType) -> i32 {
    // SAFETY: Keys are VideoToolbox constants; values have the documented types.
    unsafe { VTSessionSetProperty(session, key, Some(value)) }
}

fn get(session: &VTCompressionSession, key: &CFString) -> String {
    let mut out: *const CFType = std::ptr::null();
    // SAFETY: `out` receives a +1 CF object or stays null.
    let status = unsafe {
        VTSessionCopyProperty(session, key, None, (&mut out as *mut *const CFType).cast())
    };
    if status != 0 || out.is_null() {
        return format!("<status {status}>");
    }
    // SAFETY: Copied (+1) object.
    let value = unsafe { CFRetained::from_raw(NonNull::new(out.cast_mut()).unwrap()) };
    format!("{value:?}")
}

fn supported(session: &VTCompressionSession, keys: &[(&str, &CFString)]) -> Vec<String> {
    let mut dict: *const CFDictionary = std::ptr::null();
    // SAFETY: `dict` receives a +1 dictionary.
    let status =
        unsafe { VTSessionCopySupportedPropertyDictionary(session, NonNull::from(&mut dict)) };
    if status != 0 || dict.is_null() {
        return vec![format!("<status {status}>")];
    }
    // SAFETY: Copied (+1) dictionary.
    let dict = unsafe { CFRetained::from_raw(NonNull::new(dict.cast_mut()).unwrap()) };
    keys.iter()
        .map(|(name, key)| {
            // SAFETY: Looking up a CFString key.
            let has = unsafe { dict.contains_ptr_key((*key as *const CFString).cast()) };
            format!("{name}={}", if has { "yes" } else { "NO" })
        })
        .collect()
}

/// Encodes `count` terminal frames at the given QP cap and bitrate; returns (outputs, drops,
/// mean bytes, mean encode ms).
fn encode_some(
    session: &VTCompressionSession,
    pool: &PicturePool,
    scene: &Scene,
    count: u64,
    start: u64,
) -> (usize, usize, usize, f64) {
    OUTPUTS.store(0, Ordering::SeqCst);
    DROPS.store(0, Ordering::SeqCst);
    SIZES.lock().unwrap().clear();
    let (w, h) = scene.size();
    let mut nv12 = Nv12::new(w, h);
    let mut costs = Vec::new();
    for i in 0..count {
        let tick = start + i;
        scene.draw(scene.state(tick), &mut nv12);
        let picture = pool.picture(&nv12);
        // SAFETY: CMTimeMake only builds a value.
        let (pts, dur) = unsafe { (CMTime::new(tick as i64 + 1, 60), CMTime::new(1, 60)) };
        let at = Instant::now();
        // SAFETY: Live session and buffer.
        unsafe {
            session.encode_frame(
                picture.as_cv(),
                pts,
                dur,
                None,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            session.complete_frames(pts);
        }
        costs.push(at.elapsed().as_secs_f64() * 1000.0);
    }
    let sizes = SIZES.lock().unwrap();
    let mean = sizes.iter().map(|s| s.0).sum::<usize>() / sizes.len().max(1);
    (
        OUTPUTS.load(Ordering::SeqCst),
        DROPS.load(Ordering::SeqCst),
        mean,
        costs.iter().sum::<f64>() / costs.len().max(1) as f64,
    )
}

/// What long-term references do without acknowledgements from the viewer.
fn probe_ltr(pool: &PicturePool, scene: &Scene) {
    let (w, h) = scene.size();
    let Ok(session) = create(kCMVideoCodecType_H264, w as i32, h as i32, true) else {
        println!("ltr: no low-latency H.264 session");
        return;
    };
    // SAFETY: Reading immutable VideoToolbox constants.
    let (rt, reorder, avg, ltr, refresh, acked) = unsafe {
        (
            kVTCompressionPropertyKey_RealTime,
            kVTCompressionPropertyKey_AllowFrameReordering,
            kVTCompressionPropertyKey_AverageBitRate,
            kVTCompressionPropertyKey_EnableLTR,
            kVTEncodeFrameOptionKey_ForceLTRRefresh,
            kVTEncodeFrameOptionKey_AcknowledgedLTRTokens,
        )
    };
    set(&session, rt, CFBoolean::new(true));
    set(&session, reorder, CFBoolean::new(false));
    set(&session, avg, &CFNumber::new_i64(4_000_000));
    println!(
        "ltr: enable -> {}",
        set(&session, ltr, CFBoolean::new(true))
    );
    LTR.lock().unwrap().clear();
    let mut nv12 = Nv12::new(w, h);
    let mut encode = |tick: u64, options: Option<&CFDictionary>| {
        scene.draw(scene.state(tick), &mut nv12);
        let picture = pool.picture(&nv12);
        // SAFETY: CMTimeMake only builds a value.
        let (pts, dur) = unsafe { (CMTime::new(tick as i64 + 1, 60), CMTime::new(1, 60)) };
        // SAFETY: Live session and buffer.
        unsafe {
            session.encode_frame(
                picture.as_cv(),
                pts,
                dur,
                options,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            session.complete_frames(pts);
        }
        std::thread::sleep(std::time::Duration::from_millis(16));
        *LTR.lock().unwrap().last().unwrap_or(&(false, None))
    };
    let mut first_token = None;
    for tick in 0..30 {
        let (key, token) = encode(tick, None);
        if first_token.is_none() {
            first_token = token;
        }
        if key || token.is_some() {
            println!("ltr: frame {tick} key={key} token={token:?}");
        }
    }
    let yes: &CFType = CFBoolean::new(true);
    let refresh_only = CFDictionary::<CFString, CFType>::from_slices(&[refresh], &[yes]);
    let (key, token) = encode(30, Some(refresh_only.as_opaque()));
    println!("ltr: refresh with nothing acknowledged -> key={key} token={token:?}");
    if let Some(first) = first_token {
        let tokens =
            objc2_core_foundation::CFArray::<CFNumber>::from_objects(&[&*CFNumber::new_i64(first)]);
        let ack = CFDictionary::<CFString, CFType>::from_slices(&[acked], &[&tokens]);
        let (key, token) = encode(31, Some(ack.as_opaque()));
        println!("ltr: acknowledged token {first} -> key={key} token={token:?}");
        let (key, token) = encode(32, Some(refresh_only.as_opaque()));
        println!("ltr: refresh after an acknowledgement -> key={key} token={token:?}");
    }
    // SAFETY: Invalidating our own session.
    unsafe { session.invalidate() };
}

pub fn main() {
    // SAFETY: Reading immutable VideoToolbox constants.
    let keys: Vec<(&str, &CFString)> = unsafe {
        vec![
            (
                "MaxAllowedFrameQP",
                kVTCompressionPropertyKey_MaxAllowedFrameQP,
            ),
            (
                "MinAllowedFrameQP",
                kVTCompressionPropertyKey_MinAllowedFrameQP,
            ),
            (
                "PrioritizeSpeed",
                kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality,
            ),
            ("EnableLTR", kVTCompressionPropertyKey_EnableLTR),
            ("DataRateLimits", kVTCompressionPropertyKey_DataRateLimits),
            ("ConstantBitRate", kVTCompressionPropertyKey_ConstantBitRate),
            (
                "MaxFrameDelayCount",
                kVTCompressionPropertyKey_MaxFrameDelayCount,
            ),
            (
                "SpatialAdaptiveQPLevel",
                kVTCompressionPropertyKey_SpatialAdaptiveQPLevel,
            ),
            (
                "ReferenceBufferCount",
                kVTCompressionPropertyKey_ReferenceBufferCount,
            ),
            ("Quality", kVTCompressionPropertyKey_Quality),
        ]
    };
    let (w, h) = (2560usize, 1440usize);
    let pool = PicturePool::new(w, h);
    let scene = Scene::new(SceneKind::Video, w, h, 60);
    probe_ltr(&pool, &Scene::new(SceneKind::Terminal, w, h, 60));
    for (codec_name, codec) in [
        ("h264", kCMVideoCodecType_H264),
        ("hevc", kCMVideoCodecType_HEVC),
    ] {
        for ll in [true, false] {
            let label = format!("{codec_name} {}", if ll { "low-latency" } else { "plain" });
            let session = match create(codec, w as i32, h as i32, ll) {
                Ok(s) => s,
                Err(status) => {
                    println!("{label}: create failed, status {status}");
                    continue;
                }
            };
            println!(
                "{label}: created; supports {}",
                supported(&session, &keys).join(" ")
            );
            // SAFETY: Reading immutable VideoToolbox constants.
            let (rt, reorder, avg, speed, max_qp, ltr) = unsafe {
                (
                    kVTCompressionPropertyKey_RealTime,
                    kVTCompressionPropertyKey_AllowFrameReordering,
                    kVTCompressionPropertyKey_AverageBitRate,
                    kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality,
                    kVTCompressionPropertyKey_MaxAllowedFrameQP,
                    kVTCompressionPropertyKey_EnableLTR,
                )
            };
            set(&session, rt, CFBoolean::new(true));
            set(&session, reorder, CFBoolean::new(false));
            set(&session, avg, &CFNumber::new_i64(1_000_000));
            println!(
                "  before encoding: set speed=true -> {}, set maxQP=40 -> {}, set LTR=true -> {}",
                set(&session, speed, CFBoolean::new(true)),
                set(&session, max_qp, &CFNumber::new_i64(40)),
                set(&session, ltr, CFBoolean::new(true)),
            );
            set(&session, ltr, CFBoolean::new(false));
            // SAFETY: Preparing a fresh session.
            unsafe { session.prepare_to_encode_frames() };
            let r = encode_some(&session, &pool, &scene, 60, 0);
            println!("  speed=on  qp<=40 1 Mbps: outputs {} drops {} mean {} B, submit+complete {:.2} ms", r.0, r.1, r.2, r.3);
            println!(
                "  live: set speed=false -> {} (reads {}), set maxQP=51 -> {} (reads {})",
                set(&session, speed, CFBoolean::new(false)),
                get(&session, speed),
                set(&session, max_qp, &CFNumber::new_i64(51)),
                get(&session, max_qp),
            );
            let r = encode_some(&session, &pool, &scene, 60, 60);
            println!("  speed=off qp<=51 1 Mbps: outputs {} drops {} mean {} B, submit+complete {:.2} ms", r.0, r.1, r.2, r.3);
            set(&session, speed, CFBoolean::new(true));
            let r = encode_some(&session, &pool, &scene, 60, 120);
            println!("  speed=on  qp<=51 1 Mbps: outputs {} drops {} mean {} B, submit+complete {:.2} ms", r.0, r.1, r.2, r.3);
            set(&session, max_qp, &CFNumber::new_i64(36));
            let r = encode_some(&session, &pool, &scene, 60, 180);
            println!("  speed=on  qp<=36 1 Mbps: outputs {} drops {} mean {} B, submit+complete {:.2} ms", r.0, r.1, r.2, r.3);
            // SAFETY: Invalidating our own session.
            unsafe { session.invalidate() };
        }
    }
}
