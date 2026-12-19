//! What VideoToolbox and ScreenCaptureKit do with higher-fidelity colour formats on this
//! machine: which HEVC profiles and source formats a hardware real-time session accepts, what
//! the bitstream then holds (checked with ffprobe), and what the capture can deliver.

use std::ffi::{c_int, c_void};
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::ptr::NonNull;
use std::sync::Mutex;
use std::time::Instant;

use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{kCMVideoCodecType_HEVC, CMFormatDescription, CMSampleBuffer, CMTime};
use objc2_core_video::{
    kCVImageBufferColorPrimaries_ITU_R_709_2, kCVImageBufferTransferFunction_ITU_R_709_2,
    kCVImageBufferYCbCrMatrix_ITU_R_709_2, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferPixelFormatTypeKey,
};
use objc2_video_toolbox::*;
use polter_media::policy::avcc_nal_units;

use crate::colour_scene::ColourScene;
use crate::formats::{fourcc_text, Format, FormatPool};

extern "C-unwind" {
    fn CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
        video_desc: &CMFormatDescription,
        set_index: usize,
        set_ptr_out: *mut *const u8,
        set_len_out: *mut usize,
        total_out: *mut usize,
        nal_len_size_out: *mut c_int,
    ) -> i32;
}

/// Annex B of the samples of the session being probed, and the count of drops.
static STREAM: Mutex<(Vec<u8>, usize, usize)> = Mutex::new((Vec::new(), 0, 0));

unsafe extern "C-unwind" fn on_output(
    _ctx: *mut c_void,
    _frame: *mut c_void,
    status: i32,
    flags: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    let mut stream = STREAM.lock().unwrap();
    if status != 0 || flags.contains(VTEncodeInfoFlags::FrameDropped) {
        stream.2 += 1;
        return;
    }
    // SAFETY: VideoToolbox passes a valid sample buffer (or null) for the callback's duration.
    let Some(sample) = (unsafe { sample.as_ref() }) else {
        return;
    };
    // SAFETY: As above.
    let (Some(block), Some(format)) = (unsafe { sample.data_buffer() }, unsafe {
        sample.format_description()
    }) else {
        return;
    };
    if stream.1 == 0 {
        let mut count = 0usize;
        // SAFETY: Valid out-pointer; null outputs are allowed.
        unsafe {
            CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                &format,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut count,
                std::ptr::null_mut(),
            )
        };
        for index in 0..count {
            let (mut p, mut l) = (std::ptr::null::<u8>(), 0usize);
            // SAFETY: Valid out-pointers for one parameter set.
            let status = unsafe {
                CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                    &format,
                    index,
                    &mut p,
                    &mut l,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if status == 0 && !p.is_null() {
                stream.0.extend_from_slice(&[0, 0, 0, 1]);
                // SAFETY: The set lives inside `format` for this scope.
                stream
                    .0
                    .extend_from_slice(unsafe { std::slice::from_raw_parts(p, l) });
            }
        }
    }
    // SAFETY: Reading the length of a live block buffer.
    let len = unsafe { block.data_length() };
    let mut data = vec![0u8; len];
    // SAFETY: `data` holds `len` bytes.
    let rc =
        unsafe { block.copy_data_bytes(0, len, NonNull::new(data.as_mut_ptr().cast()).unwrap()) };
    if rc != 0 {
        return;
    }
    for unit in avcc_nal_units(&data).unwrap_or_default() {
        stream.0.extend_from_slice(&[0, 0, 0, 1]);
        stream.0.extend_from_slice(unit);
    }
    stream.1 += 1;
}

fn create(
    width: i32,
    height: i32,
    source: Format,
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
    let fourcc = CFNumber::new_i64(i64::from(source.fourcc()));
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
            kCMVideoCodecType_HEVC,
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

fn get(session: &VTCompressionSession, key: &CFString) -> Option<CFRetained<CFType>> {
    let mut out: *const CFType = std::ptr::null();
    // SAFETY: `out` receives a +1 CF object or stays null.
    let status = unsafe {
        VTSessionCopyProperty(session, key, None, (&mut out as *mut *const CFType).cast())
    };
    if status != 0 {
        return None;
    }
    // SAFETY: Copied (+1) object.
    NonNull::new(out.cast_mut()).map(|p| unsafe { CFRetained::from_raw(p) })
}

/// The profile/level values a session lists as supported, as text.
fn supported_profiles(session: &VTCompressionSession) -> String {
    let mut dict: *const CFDictionary = std::ptr::null();
    // SAFETY: `dict` receives a +1 dictionary.
    let status =
        unsafe { VTSessionCopySupportedPropertyDictionary(session, NonNull::from(&mut dict)) };
    if status != 0 || dict.is_null() {
        return format!("<status {status}>");
    }
    // SAFETY: Copied (+1) dictionary.
    let dict = unsafe { CFRetained::from_raw(NonNull::new(dict.cast_mut()).unwrap()) };
    // SAFETY: Reading an immutable key constant; the value is a CF object owned by `dict`.
    let entry =
        unsafe { dict.value((kVTCompressionPropertyKey_ProfileLevel as *const CFString).cast()) };
    if entry.is_null() {
        return "<not listed>".into();
    }
    // SAFETY: The entry is a CF object kept alive by `dict`.
    let entry: &CFType = unsafe { &*entry.cast::<CFType>() };
    format!("{entry:?}")
}

/// A profile to ask for: a VideoToolbox constant, a name looked up by string, or none.
#[derive(Clone, Copy)]
enum Profile {
    Unset,
    Named(&'static str),
}

impl Profile {
    fn label(self) -> &'static str {
        match self {
            Profile::Unset => "(unset)",
            Profile::Named(name) => name,
        }
    }
}

struct Probe {
    created: Result<(), i32>,
    profile_status: i32,
    hardware: String,
    native: String,
    outputs: usize,
    drops: usize,
    mean_ms: f64,
    p95_ms: f64,
    ffprobe: String,
}

fn ffprobe(path: &Path) -> String {
    let out = Command::new("/opt/homebrew/bin/ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=profile,pix_fmt,color_range,color_space,color_primaries,color_transfer",
            "-of",
            "compact=p=0:nk=0",
        ])
        .arg(path)
        .output();
    match out {
        Ok(out) => String::from_utf8_lossy(&out.stdout)
            .trim()
            .replace('|', " "),
        Err(e) => format!("<ffprobe: {e}>"),
    }
}

fn percentile(values: &[f64], p: f64) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    sorted
        .get(((p / 100.0) * (sorted.len().max(1) - 1) as f64).round() as usize)
        .copied()
        .unwrap_or(f64::NAN)
}

/// Creates a session for `source` and `profile`, encodes `frames` frames of the colour scene
/// one at a time and reports what happened.
fn probe_one(
    scene: &ColourScene,
    source: Format,
    profile: Profile,
    full_range_tags: bool,
    low_latency: bool,
    frames: u64,
    stream_path: &Path,
) -> Probe {
    let (w, h) = (scene.width as i32, scene.height as i32);
    let mut probe = Probe {
        created: Ok(()),
        profile_status: 0,
        hardware: String::new(),
        native: String::new(),
        outputs: 0,
        drops: 0,
        mean_ms: f64::NAN,
        p95_ms: f64::NAN,
        ffprobe: String::new(),
    };
    let session = match create(w, h, source, low_latency) {
        Ok(session) => session,
        Err(status) => {
            probe.created = Err(status);
            return probe;
        }
    };
    *STREAM.lock().unwrap() = (Vec::new(), 0, 0);
    // SAFETY: Reading immutable VideoToolbox / CoreVideo constants.
    unsafe {
        set(
            &session,
            kVTCompressionPropertyKey_RealTime,
            CFBoolean::new(true),
        );
        set(
            &session,
            kVTCompressionPropertyKey_AllowFrameReordering,
            CFBoolean::new(false),
        );
        set(
            &session,
            kVTCompressionPropertyKey_AverageBitRate,
            &CFNumber::new_i64(8_000_000),
        );
        set(
            &session,
            kVTCompressionPropertyKey_ExpectedFrameRate,
            &CFNumber::new_i64(60),
        );
        set(
            &session,
            kVTCompressionPropertyKey_ColorPrimaries,
            kCVImageBufferColorPrimaries_ITU_R_709_2,
        );
        set(
            &session,
            kVTCompressionPropertyKey_TransferFunction,
            kCVImageBufferTransferFunction_ITU_R_709_2,
        );
        set(
            &session,
            kVTCompressionPropertyKey_YCbCrMatrix,
            kCVImageBufferYCbCrMatrix_ITU_R_709_2,
        );
        if let Profile::Named(name) = profile {
            let value = CFString::from_str(&format!("HEVC_{name}"));
            probe.profile_status = set(&session, kVTCompressionPropertyKey_ProfileLevel, &value);
        }
        let _ = full_range_tags;
        probe.hardware = get(
            &session,
            kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,
        )
        .map_or("?".into(), |v| format!("{v:?}"));
        probe.native = get(
            &session,
            kVTCompressionPropertyKey_VideoEncoderPixelBufferAttributes,
        )
        .map_or("?".into(), |v| native_formats(&format!("{v:?}")));
        session.prepare_to_encode_frames();
    }
    let pool = FormatPool::new(source, scene.width, scene.height);
    let planes = scene.planes(source);
    let mut costs = Vec::new();
    for tick in 0..frames {
        let state = scene.state(tick * 2);
        let picture = pool.picture(&mut |plane, row, out| planes.fill(state, plane, row, out));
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
    // SAFETY: Invalidating our own session.
    unsafe { session.invalidate() };
    let (bytes, outputs, drops) = std::mem::take(&mut *STREAM.lock().unwrap());
    probe.outputs = outputs;
    probe.drops = drops;
    // The first frames include start-up; time the rest.
    let steady = &costs[costs.len().min(5)..];
    probe.mean_ms = steady.iter().sum::<f64>() / steady.len().max(1) as f64;
    probe.p95_ms = percentile(steady, 95.0);
    if !bytes.is_empty() {
        File::create(stream_path)
            .and_then(|mut f| f.write_all(&bytes))
            .expect("probe stream");
        probe.ffprobe = ffprobe(stream_path);
    }
    probe
}

/// The pixel format codes in a printed attribute dictionary.
fn native_formats(text: &str) -> String {
    let mut codes = Vec::new();
    for token in text.split(|c: char| !c.is_ascii_digit()) {
        if let Ok(value) = token.parse::<u64>() {
            if value > 0x2020_2020 && value <= u64::from(u32::MAX) {
                codes.push(fourcc_text(value as u32));
            }
        }
    }
    codes.sort();
    codes.dedup();
    codes.join("/")
}

pub fn main(out: &Path) {
    std::fs::create_dir_all(out).expect("probe dir");
    let (w, h) = (2560usize, 1440usize);
    let scene = ColourScene::new(w, h, 60);
    if let Ok(session) = create(w as i32, h as i32, Format::NV12_VIDEO, true) {
        println!(
            "hevc profile levels listed: {}",
            supported_profiles(&session)
        );
        // SAFETY: Invalidating our own session.
        unsafe { session.invalidate() };
    }
    let ycc = |bits, full444, full_range| Format::Ycc {
        bits,
        full444,
        full_range,
    };
    let main = Profile::Named("Main_AutoLevel");
    let main10 = Profile::Named("Main10_AutoLevel");
    let main42210 = Profile::Named("Main42210_AutoLevel");
    let rext_names = [
        Profile::Named("Main444_AutoLevel"),
        Profile::Named("Main44410_AutoLevel"),
        Profile::Named("Main444_10_AutoLevel"),
        Profile::Named("RExt_AutoLevel"),
    ];
    let mut cases: Vec<(Format, Profile)> = vec![
        (ycc(8, false, false), main),
        (ycc(8, false, true), main),
        (ycc(10, false, false), main10),
        (ycc(10, false, true), main10),
        (ycc(10, false, false), main),
        (Format::Bgra, main),
        (Format::Bgra, main10),
        (Format::Bgra, main42210),
        (Format::Bgra, Profile::Unset),
    ];
    for source in [
        ycc(8, true, false),
        ycc(8, true, true),
        ycc(10, true, false),
        ycc(10, true, true),
    ] {
        cases.push((source, Profile::Unset));
        cases.push((source, main));
        cases.push((source, main10));
        cases.push((source, main42210));
        for name in rext_names {
            cases.push((source, name));
        }
    }
    for name in rext_names {
        cases.push((Format::Bgra, name));
    }
    println!(
        "{:<5} {:<22} {:<3} {:<9} {:>4} {:<5} {:<14} {:>7} {:>6} {:>6}  ffprobe",
        "src", "profile", "ll", "create", "set", "hw", "native", "out/drp", "ms", "p95"
    );
    for (i, (source, profile)) in cases.iter().enumerate() {
        for ll in [true, false] {
            let path = out.join(format!("probe-{i}-{}.hevc", u8::from(ll)));
            let p = probe_one(&scene, *source, *profile, false, ll, 40, &path);
            let created = match p.created {
                Ok(()) => "ok".to_string(),
                Err(status) => format!("err {status}"),
            };
            println!(
                "{:<5} {:<22} {:<3} {:<9} {:>4} {:<5} {:<14} {:>3}/{:<3} {:>6.2} {:>6.2}  {}",
                source.name(),
                profile.label(),
                if ll { "yes" } else { "no" },
                created,
                p.profile_status,
                p.hardware.trim_start_matches("CFBoolean").trim(),
                p.native,
                p.outputs,
                p.drops,
                p.mean_ms,
                p.p95_ms,
                p.ffprobe
            );
        }
    }
}

/// Asks ScreenCaptureKit for each candidate pixel format on the main display and reports what
/// it delivered. Needs screen recording permission; without it, it says so and asks nothing
/// (so no permission prompt appears).
pub fn capture_main() {
    use objc2_core_graphics::{CGMainDisplayID, CGPreflightScreenCaptureAccess};
    use polter_media::{CaptureLimits, CaptureSource, EncoderTuning, ScreenFeed, VideoEncoder};

    use crate::bench::BenchTransport;

    if !CGPreflightScreenCaptureAccess() {
        println!("capture: no screen recording permission for this process; nothing asked");
        return;
    }
    let display = CGMainDisplayID();
    let limits = CaptureLimits {
        block_edge: 1,
        frame_budget: 8_912_896,
        rate_budget: 534_773_760,
    };
    let candidates: [&[u8; 4]; 12] = [
        b"420v", b"420f", b"BGRA", b"l10r", b"x420", b"xf20", b"444v", b"444f", b"x444", b"xf44",
        b"RGhA", b"w30r",
    ];
    for code in candidates {
        let fourcc = u32::from_be_bytes(*code);
        let transport = std::sync::Arc::new(BenchTransport {
            encoder: VideoEncoder::with_tuning(None, false, EncoderTuning::default()),
            submissions: Mutex::new(Vec::new()),
            settle: Mutex::new(false),
            formats: Mutex::new(Vec::new()),
        });
        let feed = ScreenFeed::new(transport.clone());
        feed.set_pixel_format_code(fourcc);
        feed.clear_frame_state();
        feed.viewer_painted();
        let started = feed
            .prepare(
                CaptureSource::Display(display),
                30,
                limits,
                Some((1280, 720)),
                false,
                None,
            )
            .and_then(|()| feed.stream().ok_or(polter_media::MediaError::SessionClosed))
            .and_then(|stream| stream.begin_feed().map(|()| stream));
        let outcome = match started {
            Err(error) => format!("refused: {error}"),
            Ok(stream) => {
                std::thread::sleep(std::time::Duration::from_millis(800));
                let _ = stream.end_feed();
                let formats = transport.formats.lock().unwrap();
                match formats.first() {
                    None => "started, no picture delivered".to_string(),
                    Some(&got) => format!("{} pictures in {}", formats.len(), fourcc_text(got)),
                }
            }
        };
        feed.stop();
        transport.encoder.close();
        println!("capture {}: {outcome}", fourcc_text(fourcc));
    }
}
