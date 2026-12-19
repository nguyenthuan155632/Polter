//! The real-time encode runs and their scoring.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_video::{
    kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, CVPixelBuffer,
    CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane,
    CVPixelBufferGetPixelFormatType, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferPool, CVPixelBufferUnlockBaseAddress,
};
use polter_media::clock::monotonic_host_ns;
use polter_media::policy::{avcc_nal_units, rtp_timestamp_90khz_from_ns};
use polter_media::{
    Callback, CaptureLimits, ContentPriority, DataCallback, EncoderTuning, H264Level, H264Profile,
    LabelCallback, MediaError, MediaTransportAnswerResult, MediaTransportOfferOptions,
    MediaTransportSession, MediaTransportSessionSnapshot, PixelBuffer, ProfileLevel, ScreenFeed,
    SpeedPreference, StatsMap, VideoEncoder, VideoFrame, VideoFrameSink,
};

use crate::scenes::{Nv12, Scene, SceneKind};

const FFMPEG: &str = "/opt/homebrew/bin/ffmpeg";

/// IOSurface-backed NV12 pictures like the ones ScreenCaptureKit delivers.
pub struct PicturePool {
    pool: CFRetained<CVPixelBufferPool>,
}

impl PicturePool {
    pub fn new(width: usize, height: usize) -> PicturePool {
        // SAFETY: Reading immutable CoreVideo key constants.
        let (format_key, width_key, height_key, iosurface_key) = unsafe {
            (
                kCVPixelBufferPixelFormatTypeKey,
                kCVPixelBufferWidthKey,
                kCVPixelBufferHeightKey,
                kCVPixelBufferIOSurfacePropertiesKey,
            )
        };
        let format = CFNumber::new_i64(i64::from(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange));
        let w = CFNumber::new_i64(width as i64);
        let h = CFNumber::new_i64(height as i64);
        let iosurface = CFDictionary::<CFString, CFType>::empty();
        let attrs = CFDictionary::<CFString, CFType>::from_slices(
            &[format_key, width_key, height_key, iosurface_key],
            &[&format, &w, &h, &iosurface],
        );
        let mut out: *mut CVPixelBufferPool = std::ptr::null_mut();
        // SAFETY: Valid attributes and out-pointer.
        let status = unsafe {
            CVPixelBufferPool::create(None, None, Some(attrs.as_opaque()), NonNull::from(&mut out))
        };
        assert_eq!(status, 0, "pixel buffer pool");
        PicturePool {
            // SAFETY: A created pool is returned +1.
            pool: unsafe { CFRetained::from_raw(NonNull::new(out).expect("pool")) },
        }
    }

    /// A new picture holding `content`.
    pub fn picture(&self, content: &Nv12) -> PixelBuffer {
        let mut out: *mut CVPixelBuffer = std::ptr::null_mut();
        // SAFETY: Valid pool and out-pointer.
        let status = unsafe {
            CVPixelBufferPool::create_pixel_buffer(None, &self.pool, NonNull::from(&mut out))
        };
        assert_eq!(status, 0, "pixel buffer");
        // SAFETY: A created buffer is returned +1.
        let buffer = unsafe { CFRetained::from_raw(NonNull::new(out).expect("buffer")) };
        // SAFETY: Locking a live buffer for writing.
        unsafe { CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags(0)) };
        let w = content.width;
        for (plane, data, rows) in [
            (0, &content.luma, content.height),
            (1, &content.chroma, content.height / 2),
        ] {
            let base = CVPixelBufferGetBaseAddressOfPlane(&buffer, plane).cast::<u8>();
            let stride = CVPixelBufferGetBytesPerRowOfPlane(&buffer, plane);
            for row in 0..rows {
                // SAFETY: The plane holds `rows` rows of `stride >= w` bytes while locked.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        data[row * w..].as_ptr(),
                        base.add(row * stride),
                        w,
                    );
                }
            }
        }
        // SAFETY: Balances the lock above.
        unsafe { CVPixelBufferUnlockBaseAddress(&buffer, CVPixelBufferLockFlags(0)) };
        PixelBuffer::new(buffer)
    }
}

/// One frame handed to the encoder.
pub struct Submission {
    pub mark_ns: i64,
    pub at: Instant,
    key: bool,
    settle: bool,
}

/// One encoded frame.
pub struct Output {
    pub rtp: u32,
    pub bytes: usize,
    pub at: Instant,
}

/// Writes the encoded frames as Annex B and records their sizes.
pub struct Recorder {
    pub file: Mutex<BufWriter<File>>,
    pub outputs: Mutex<Vec<Output>>,
}

impl VideoFrameSink for Recorder {
    fn send_video_frame_ex(&self, frame: &VideoFrame<'_>) -> i32 {
        let at = Instant::now();
        let mut file = self.file.lock().unwrap();
        let start = [0u8, 0, 0, 1];
        if frame.is_keyframe == 1 {
            for set in [frame.vps, frame.sps, frame.pps].into_iter().flatten() {
                let _ = file.write_all(&start);
                let _ = file.write_all(set);
            }
        }
        let Some(units) = avcc_nal_units(&frame.data[..frame.len]) else {
            return -1;
        };
        for unit in units {
            let _ = file.write_all(&start);
            let _ = file.write_all(unit);
        }
        self.outputs.lock().unwrap().push(Output {
            rtp: frame.rtp_timestamp_90khz,
            bytes: frame.len,
            at,
        });
        1
    }
}

/// Transport that only encodes, recording what reaches the encoder.
pub struct BenchTransport {
    pub encoder: VideoEncoder,
    pub submissions: Mutex<Vec<Submission>>,
    pub settle: Mutex<bool>,
    /// Pixel format code of every submitted picture.
    pub formats: Mutex<Vec<u32>>,
}

impl MediaTransportSession for BenchTransport {
    fn has_audio(&self) -> bool {
        false
    }
    fn set_on_connected(&self, _: Option<Callback>) {}
    fn set_on_disconnected(&self, _: Option<Callback>) {}
    fn set_on_data_channel_open(&self, _: Option<LabelCallback>) {}
    fn set_on_data_channel_message(&self, _: Option<DataCallback>) {}
    fn set_on_frame_dropped(&self, callback: Option<Callback>) {
        self.encoder.set_on_frame_dropped(callback);
    }
    fn set_on_keyframe_request(&self, _: Option<Callback>) {}
    fn negotiate_offer(
        &self,
        _: &MediaTransportOfferOptions,
        _: &mut dyn FnMut(CaptureLimits) -> Result<(), MediaError>,
    ) -> Result<MediaTransportAnswerResult, MediaError> {
        Err(MediaError::SessionClosed)
    }
    fn renegotiate_audio(&self, _: &str) -> Result<Option<String>, MediaError> {
        Ok(None)
    }
    fn update_stream(&self, _: Option<i64>, _: bool, _: Option<i64>) -> bool {
        true
    }
    fn send_data_channel_text(&self, _: &str) -> bool {
        true
    }
    fn snapshot(&self) -> MediaTransportSessionSnapshot {
        MediaTransportSessionSnapshot {
            connection_state: "connected".into(),
            ice_state: "connected".into(),
            encoder: None,
            width: None,
            height: None,
            frames_encoded: None,
            fps: None,
        }
    }
    fn stats(&self, _: bool) -> StatsMap {
        StatsMap::new()
    }
    fn close(&self) {
        self.encoder.close();
    }
    fn push_video_frame(&self, picture: &PixelBuffer, timestamp_ns: i64, key: bool) {
        let settle = *self.settle.lock().unwrap();
        self.formats
            .lock()
            .unwrap()
            .push(CVPixelBufferGetPixelFormatType(picture.as_cv()));
        self.submissions.lock().unwrap().push(Submission {
            mark_ns: timestamp_ns,
            at: Instant::now(),
            key,
            settle,
        });
        self.encoder.push_video_frame(picture, timestamp_ns, key);
    }
    fn push_audio_pcm(&self, _: &[i16], _: u64) {}
    fn set_post_stop_settle(&self, active: bool) {
        *self.settle.lock().unwrap() = active;
        self.encoder.set_post_stop_settle(active);
    }
}

/// A named tuning with the content priority it runs under.
#[derive(Clone)]
struct NamedTuning {
    label: String,
    tuning: EncoderTuning,
    priority: ContentPriority,
}

fn parse_tuning(spec: &str) -> NamedTuning {
    let (label, rest) = match spec.split_once('=') {
        Some((label, rest)) => (label.to_string(), rest),
        None => (spec.to_string(), spec),
    };
    let mut parts = rest.split(',');
    let base = parts.next().unwrap_or("new");
    let mut tuning = match base {
        "legacy" => EncoderTuning::legacy(),
        "new" => EncoderTuning::default(),
        other => panic!("unknown tuning base {other}"),
    };
    let mut priority = ContentPriority::Text;
    for part in parts {
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        match key {
            "share" => tuning.live_share_percent = value.parse().expect("share"),
            "hevcll" => tuning.hevc_low_latency = value == "1",
            "speed" => {
                tuning.speed = match value {
                    "speed" => SpeedPreference::Speed,
                    "quality" => SpeedPreference::Quality,
                    "adaptive" => SpeedPreference::Adaptive,
                    other => panic!("unknown speed {other}"),
                }
            }
            "qp" => tuning.text_max_qp = value.parse().ok(),
            "pace" => tuning.pace_key_frames = value == "1",
            "priority" => {
                priority = if value == "motion" {
                    ContentPriority::Motion
                } else {
                    ContentPriority::Text
                }
            }
            other => panic!("unknown tuning key {other}"),
        }
    }
    NamedTuning {
        label,
        tuning,
        priority,
    }
}

struct Config {
    out: PathBuf,
    csv: Option<PathBuf>,
    scenes: Vec<SceneKind>,
    sizes: Vec<(usize, usize)>,
    fps: Vec<u32>,
    mbps: Vec<f64>,
    codecs: Vec<bool>,
    tunings: Vec<NamedTuning>,
    keep: bool,
}

fn parse_args(args: &[String]) -> Config {
    let mut config = Config {
        out: PathBuf::new(),
        csv: None,
        scenes: SceneKind::ALL.to_vec(),
        sizes: vec![(1920, 1080), (2560, 1440)],
        fps: vec![60, 30],
        mbps: vec![0.5, 1.0, 2.0, 4.0, 8.0],
        codecs: vec![false, true],
        tunings: vec![parse_tuning("legacy"), parse_tuning("new")],
        keep: false,
    };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = || it.next().cloned().unwrap_or_default();
        match arg.as_str() {
            "--out" => config.out = PathBuf::from(value()),
            "--csv" => config.csv = Some(PathBuf::from(value())),
            "--scenes" => {
                config.scenes = value()
                    .split(',')
                    .map(|s| SceneKind::parse(s).unwrap_or_else(|| panic!("unknown scene {s}")))
                    .collect()
            }
            "--sizes" => {
                config.sizes = value()
                    .split(',')
                    .map(|s| {
                        let (w, h) = s.split_once('x').expect("WxH");
                        (w.parse().expect("width"), h.parse().expect("height"))
                    })
                    .collect()
            }
            "--fps" => {
                config.fps = value()
                    .split(',')
                    .map(|s| s.parse().expect("fps"))
                    .collect()
            }
            "--mbps" => {
                config.mbps = value()
                    .split(',')
                    .map(|s| s.parse().expect("mbps"))
                    .collect()
            }
            "--codecs" => config.codecs = value().split(',').map(|s| s == "hevc").collect(),
            "--tunings" => config.tunings = value().split(';').map(parse_tuning).collect(),
            "--keep" => config.keep = true,
            other => panic!("unknown argument {other}"),
        }
    }
    if config.out.as_os_str().is_empty() {
        eprintln!("--out DIR is required");
        std::process::exit(2);
    }
    config
}

/// Scores of one run.
struct RunResult {
    scene: SceneKind,
    width: usize,
    height: usize,
    fps: u32,
    mbps: f64,
    hevc: bool,
    tuning: String,
    ssim_mean: f64,
    ssim_p5: f64,
    ssim_last: f64,
    psnr_mean: f64,
    psnr_p5: f64,
    actual_mbps: f64,
    peak_mbps: f64,
    encode_ms_mean: f64,
    encode_ms_p95: f64,
    submitted: usize,
    encoded: usize,
    dropped: usize,
    max_frame_kb: f64,
    late_ticks: usize,
}

pub fn percentile(values: &[f64], p: f64) -> f64 {
    if values.is_empty() {
        return f64::NAN;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let rank = ((p / 100.0) * (sorted.len() - 1) as f64).round() as usize;
    sorted[rank]
}

pub fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        f64::NAN
    } else {
        values.iter().sum::<f64>() / values.len() as f64
    }
}

/// Encodes one scene in real time; returns the tick host times, submissions, outputs and drops.
fn encode_run(
    scene: &Scene,
    hevc: bool,
    mbps: f64,
    tuning: &NamedTuning,
    stream_path: &Path,
) -> (Vec<i64>, Vec<Submission>, Vec<Output>, usize, usize) {
    let (w, h) = scene.size();
    let recorder = Arc::new(Recorder {
        file: Mutex::new(BufWriter::new(
            File::create(stream_path).expect("stream file"),
        )),
        outputs: Mutex::new(Vec::new()),
    });
    let encoder = VideoEncoder::with_tuning(Some(recorder.clone()), false, tuning.tuning);
    let profile = if hevc {
        ProfileLevel::HevcMainAuto
    } else {
        ProfileLevel::H264(H264Profile::High, H264Level::L5_2)
    };
    let fps = i64::from(scene.fps);
    let target_bps = (mbps * 1_000_000.0) as i64;
    encoder.configure_codec(hevc, fps, profile);
    encoder.configure_bitrate(25_000_000, None, target_bps);
    encoder.set_content_priority(tuning.priority);
    let pool = PicturePool::new(w, h);
    let transport = Arc::new(BenchTransport {
        encoder: encoder.clone(),
        submissions: Mutex::new(Vec::new()),
        settle: Mutex::new(false),
        formats: Mutex::new(Vec::new()),
    });
    let feed = ScreenFeed::new(transport.clone());
    let _ = feed.update(Some(fps), None);
    feed.clear_frame_state();
    feed.viewer_painted();
    let drops = Arc::new(AtomicUsize::new(0));
    {
        let drops = drops.clone();
        let feed = feed.clone();
        transport.set_on_frame_dropped(Some(Arc::new(move || {
            drops.fetch_add(1, Ordering::SeqCst);
            feed.count_skip();
        })));
    }

    let interval = Duration::from_secs_f64(1.0 / f64::from(scene.fps));
    let ticks = scene.ticks();
    let mut tick_ns = Vec::with_capacity(ticks as usize);
    let mut content = Nv12::new(w, h);
    let mut late = 0usize;
    let mut last_state = None;
    let started = Instant::now() + Duration::from_millis(50);
    for tick in 0..ticks {
        let state = scene.state(tick);
        let picture = if last_state != Some(state) {
            scene.draw(state, &mut content);
            last_state = Some(state);
            Some(pool.picture(&content))
        } else {
            None
        };
        let due = started + interval * tick as u32;
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        } else if now - due > Duration::from_millis(2) {
            late += 1;
        }
        let host_ns = monotonic_host_ns();
        tick_ns.push(host_ns);
        if let Some(picture) = picture {
            feed.accept_frame(picture, host_ns, false);
        }
    }
    std::thread::sleep(interval + Duration::from_millis(150));
    feed.stop();
    std::thread::sleep(Duration::from_millis(50));
    encoder.close();
    let _ = recorder.file.lock().unwrap().flush();
    let submissions = std::mem::take(&mut *transport.submissions.lock().unwrap());
    let outputs = std::mem::take(&mut *recorder.outputs.lock().unwrap());
    (
        tick_ns,
        submissions,
        outputs,
        drops.load(Ordering::SeqCst),
        late,
    )
}

pub fn read_exact_or_eof(reader: &mut impl Read, buf: &mut [u8]) -> bool {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) | Err(_) => return false,
            Ok(n) => filled += n,
        }
    }
    true
}

/// Scores the decoded stream against the source, tick by tick; returns per-tick SSIM and PSNR.
fn score(
    scene: &Scene,
    hevc: bool,
    stream_path: &Path,
    displayed: &[Option<usize>],
    work: &Path,
) -> (Vec<f64>, Vec<f64>) {
    let (w, h) = scene.size();
    let ssim_path = work.join("ssim.log");
    let psnr_path = work.join("psnr.log");
    let mut decoder = Command::new(FFMPEG)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            if hevc { "hevc" } else { "h264" },
            "-i",
        ])
        .arg(stream_path)
        .args([
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "nv12",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("ffmpeg decoder");
    let graph = format!(
        "[0:v]split=2[p][q];[p]split=2[a][b];[q]split=2[c][d];\
         [a]crop={w}:{h}:0:0[s1];[b]crop={w}:{h}:0:{h}[d1];\
         [c]crop={w}:{h}:0:0[s2];[d]crop={w}:{h}:0:{h}[d2];\
         [d1][s1]ssim=stats_file={}[o1];[d2][s2]psnr=stats_file={}[o2]",
        ssim_path.display(),
        psnr_path.display()
    );
    let mut metric = Command::new(FFMPEG)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "nv12",
            "-s",
        ])
        .arg(format!("{w}x{}", h * 2))
        .args([
            "-r",
            &scene.fps.to_string(),
            "-i",
            "pipe:0",
            "-filter_complex",
            &graph,
        ])
        .args([
            "-map", "[o1]", "-f", "null", "-", "-map", "[o2]", "-f", "null", "-",
        ])
        .stdin(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("ffmpeg metrics");
    let mut decoded_out = decoder.stdout.take().expect("decoder stdout");
    let mut metric_in =
        BufWriter::with_capacity(1 << 22, metric.stdin.take().expect("metric stdin"));
    let frame_len = w * h * 3 / 2;
    let mut decoded = vec![16u8; frame_len];
    decoded[w * h..].fill(128);
    let mut decoded_index: Option<usize> = None;
    let mut source = Nv12::new(w, h);
    let mut last_state = None;
    for (tick, want) in displayed.iter().enumerate() {
        if let Some(want) = *want {
            while decoded_index.is_none_or(|i| i < want) {
                if !read_exact_or_eof(&mut decoded_out, &mut decoded) {
                    break;
                }
                decoded_index = Some(decoded_index.map_or(0, |i| i + 1));
            }
        }
        let state = scene.state(tick as u64);
        if last_state != Some(state) {
            scene.draw(state, &mut source);
            last_state = Some(state);
        }
        let ok = metric_in.write_all(&source.luma).is_ok()
            && metric_in.write_all(&decoded[..w * h]).is_ok()
            && metric_in.write_all(&source.chroma).is_ok()
            && metric_in.write_all(&decoded[w * h..]).is_ok();
        if !ok {
            break;
        }
    }
    drop(metric_in);
    let _ = metric.wait();
    drop(decoded_out);
    let _ = decoder.kill();
    let _ = decoder.wait();
    let ssim = parse_stats(&ssim_path, "All:");
    let psnr = parse_stats(&psnr_path, "psnr_avg:");
    (ssim, psnr)
}

fn parse_stats(path: &Path, key: &str) -> Vec<f64> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let rest = &line[line.find(key)? + key.len()..];
            let value = rest.split_whitespace().next()?;
            Some(if value == "inf" {
                100.0
            } else {
                value.parse::<f64>().ok()?.min(100.0)
            })
        })
        .collect()
}

fn run_one(
    config: &Config,
    scene: &Scene,
    hevc: bool,
    mbps: f64,
    tuning: &NamedTuning,
) -> RunResult {
    let (w, h) = scene.size();
    let name = format!(
        "{}-{w}x{h}-{}-{}-{mbps}-{}",
        scene.kind.name(),
        scene.fps,
        if hevc { "hevc" } else { "h264" },
        tuning.label
    );
    let work = config.out.join(&name);
    std::fs::create_dir_all(&work).expect("work dir");
    let stream_path = work.join(if hevc { "stream.hevc" } else { "stream.h264" });
    let (tick_ns, submissions, outputs, dropped, late_ticks) =
        encode_run(scene, hevc, mbps, tuning, &stream_path);

    // Output order is submission order (no frame reordering); match each output to its
    // submission through its RTP timestamp.
    let by_rtp: HashMap<u32, usize> = submissions
        .iter()
        .enumerate()
        .map(|(i, s)| (rtp_timestamp_90khz_from_ns(s.mark_ns), i))
        .collect();
    let matched: Vec<(i64, &Output, &Submission)> = outputs
        .iter()
        .filter_map(|o| {
            let s = &submissions[*by_rtp.get(&o.rtp)?];
            Some((s.mark_ns, o, s))
        })
        .collect();
    // A tick shows what was submitted before the next tick started (that tick's own picture is
    // stamped at or after its start).
    let interval_ns = 1_000_000_000 / i64::from(scene.fps);
    let mut displayed = Vec::with_capacity(tick_ns.len());
    let mut next = 0usize;
    for (i, &tick) in tick_ns.iter().enumerate() {
        let until = tick_ns.get(i + 1).copied().unwrap_or(tick + interval_ns);
        while next < matched.len() && matched[next].0 < until {
            next += 1;
        }
        displayed.push(next.checked_sub(1));
    }
    let (ssim, psnr) = score(scene, hevc, &stream_path, &displayed, &work);

    let seconds = tick_ns.len() as f64 / f64::from(scene.fps);
    let total_bytes: usize = outputs.iter().map(|o| o.bytes).sum();
    let mut peak_bytes = 0usize;
    let mut window_start = 0usize;
    let mut window_bytes = 0usize;
    for (i, o) in outputs.iter().enumerate() {
        window_bytes += o.bytes;
        while o.at - outputs[window_start].at > Duration::from_millis(500) {
            window_bytes -= outputs[window_start].bytes;
            window_start += 1;
        }
        let _ = i;
        peak_bytes = peak_bytes.max(window_bytes);
    }
    let encode_ms: Vec<f64> = matched
        .iter()
        .map(|(_, o, s)| (o.at - s.at).as_secs_f64() * 1000.0)
        .collect();
    if config.keep {
        write_trace(
            &work,
            &tick_ns,
            &submissions,
            &outputs,
            &by_rtp,
            &displayed,
            &ssim,
        );
    } else {
        let _ = std::fs::remove_dir_all(&work);
    }
    RunResult {
        scene: scene.kind,
        width: w,
        height: h,
        fps: scene.fps,
        mbps,
        hevc,
        tuning: tuning.label.clone(),
        ssim_mean: mean(&ssim),
        ssim_p5: percentile(&ssim, 5.0),
        ssim_last: ssim.last().copied().unwrap_or(f64::NAN),
        psnr_mean: mean(&psnr),
        psnr_p5: percentile(&psnr, 5.0),
        actual_mbps: total_bytes as f64 * 8.0 / seconds / 1_000_000.0,
        peak_mbps: peak_bytes as f64 * 8.0 / 0.5 / 1_000_000.0,
        encode_ms_mean: mean(&encode_ms),
        encode_ms_p95: percentile(&encode_ms, 95.0),
        submitted: submissions.len(),
        encoded: outputs.len(),
        dropped,
        max_frame_kb: outputs.iter().map(|o| o.bytes).max().unwrap_or(0) as f64 / 1000.0,
        late_ticks,
    }
}

/// Writes `frames.csv` (every submission: time, key, settle, bytes or -1 when dropped) and
/// `ticks.csv` (every tick: time, displayed output, SSIM) next to a kept stream.
fn write_trace(
    work: &Path,
    tick_ns: &[i64],
    submissions: &[Submission],
    outputs: &[Output],
    by_rtp: &HashMap<u32, usize>,
    displayed: &[Option<usize>],
    ssim: &[f64],
) {
    let origin = tick_ns.first().copied().unwrap_or(0);
    let mut bytes = vec![-1i64; submissions.len()];
    for o in outputs {
        if let Some(&i) = by_rtp.get(&o.rtp) {
            bytes[i] = o.bytes as i64;
        }
    }
    let mut frames = String::from("ms,key,settle,bytes\n");
    for (s, b) in submissions.iter().zip(&bytes) {
        frames += &format!(
            "{:.1},{},{},{b}\n",
            (s.mark_ns - origin) as f64 / 1e6,
            u8::from(s.key),
            u8::from(s.settle)
        );
    }
    let _ = std::fs::write(work.join("frames.csv"), frames);
    let mut ticks = String::from("tick,ms,displayed,ssim\n");
    for (i, t) in tick_ns.iter().enumerate() {
        ticks += &format!(
            "{i},{:.1},{},{}\n",
            (t - origin) as f64 / 1e6,
            displayed[i].map_or(-1, |d| d as i64),
            ssim.get(i).copied().unwrap_or(f64::NAN)
        );
    }
    let _ = std::fs::write(work.join("ticks.csv"), ticks);
}

const CSV_HEADER: &str = "scene,width,height,fps,target_mbps,codec,tuning,ssim_mean,ssim_p5,ssim_last,psnr_mean,psnr_p5,actual_mbps,peak500ms_mbps,encode_ms_mean,encode_ms_p95,submitted,encoded,dropped,max_frame_kb,late_ticks";

fn csv_line(r: &RunResult) -> String {
    format!(
        "{},{},{},{},{},{},{},{:.5},{:.5},{:.5},{:.3},{:.3},{:.3},{:.3},{:.2},{:.2},{},{},{},{:.1},{}",
        r.scene.name(),
        r.width,
        r.height,
        r.fps,
        r.mbps,
        if r.hevc { "hevc" } else { "h264" },
        r.tuning,
        r.ssim_mean,
        r.ssim_p5,
        r.ssim_last,
        r.psnr_mean,
        r.psnr_p5,
        r.actual_mbps,
        r.peak_mbps,
        r.encode_ms_mean,
        r.encode_ms_p95,
        r.submitted,
        r.encoded,
        r.dropped,
        r.max_frame_kb,
        r.late_ticks
    )
}

fn table_line(r: &RunResult) -> String {
    format!(
        "{:<8} {:>9} {:>2} {:>4} {:<4} {:<10} {:.4} {:.4} {:.4} {:>5.2} {:>5.2} {:>6.2} {:>6.2} {:>5.2} {:>5.2} {:>4}/{:<4} {:>4} {:>6.1}{}",
        r.scene.name(),
        format!("{}x{}", r.width, r.height),
        r.fps,
        r.mbps,
        if r.hevc { "hevc" } else { "h264" },
        r.tuning,
        r.ssim_mean,
        r.ssim_p5,
        r.ssim_last,
        r.psnr_mean,
        r.psnr_p5,
        r.actual_mbps,
        r.peak_mbps,
        r.encode_ms_mean,
        r.encode_ms_p95,
        r.encoded,
        r.submitted,
        r.dropped,
        r.max_frame_kb,
        if r.late_ticks > 0 { format!(" late:{}", r.late_ticks) } else { String::new() }
    )
}

pub fn main(args: &[String]) {
    let config = parse_args(args);
    std::fs::create_dir_all(&config.out).expect("out dir");
    let mut csv = config.csv.as_ref().map(|path| {
        let mut file = BufWriter::new(File::create(path).expect("csv file"));
        let _ = writeln!(file, "{CSV_HEADER}");
        file
    });
    println!(
        "{:<8} {:>9} {:>2} {:>4} {:<4} {:<10} {:<6} {:<6} {:<6} {:>5} {:>5} {:>6} {:>6} {:>5} {:>5} {:>9} {:>4} {:>6}",
        "scene", "size", "fps", "Mbps", "codec", "tuning", "ssim", "ssimP5", "ssimLst", "psnr", "psnP5", "actual", "peak", "encMs", "encP95", "enc/sub", "drop", "maxKB"
    );
    for &kind in &config.scenes {
        for &(w, h) in &config.sizes {
            for &fps in &config.fps {
                let scene = Scene::new(kind, w, h, fps);
                for &hevc in &config.codecs {
                    for &mbps in &config.mbps {
                        for tuning in &config.tunings {
                            let result = run_one(&config, &scene, hevc, mbps, tuning);
                            println!("{}", table_line(&result));
                            if let Some(csv) = csv.as_mut() {
                                let _ = writeln!(csv, "{}", csv_line(&result));
                                let _ = csv.flush();
                            }
                        }
                    }
                }
            }
        }
    }
}
