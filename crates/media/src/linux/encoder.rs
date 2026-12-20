//! Video encoding on Linux and Windows and hand-off of encoded frames to the RTC packetizer:
//! the video half of a transport session.
//!
//! Frames go into a one-slot mailbox and are encoded on a dedicated thread, so capture never
//! waits on the encoder: a frame that arrives while the previous one is still waiting replaces
//! it (counted as a dropped frame). The thread uses the first backend that opens, in the order
//! NVENC, VA-API, openh264 (Windows: hardware Media Foundation, then software), except that a
//! backend found able to encode the negotiated codec in the granted colour format goes first
//! (two GPUs: only one may do HEVC 4:4:4). It moves to the next one, with a key frame, when a
//! backend fails or hangs.

use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use super::backend::{
    all_backends, BackendKind, Codec, EncodedUnit, EncoderBackend, OpenParams, LAST_RESORT,
    NO_ENCODER,
};
use crate::clock::uptime_ns;
use crate::colour::{hevc_sps_format, ColourFormat, StreamFormat};
use crate::limits::{H264Level, H264Profile, ProfileLevel};
use crate::pixel::PixelBuffer;
use crate::policy;
use crate::slice_qp::{annex_b_units, SliceQpReader};
pub use crate::tally::{EncodeTally, EncoderReadout};
use crate::transport::{Callback, VideoCodec, VideoFrame, VideoFrameSink};
use crate::tuning::{ContentPriority, EncoderTuning, UNCAPPED_QP};

/// An encode call running longer than this counts as hung: the backend is abandoned.
const HUNG_AFTER: Duration = Duration::from_secs(3);
/// Longest stretch without a key frame (as VideoToolbox's MaxKeyFrameIntervalDuration).
const KEY_FRAME_REFRESH: Duration = Duration::from_secs(240);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Codecs the host can offer, preferred first: `["H265", "H264"]` when a GPU backend encodes
/// HEVC, `["H264"]` with any working backend, and empty when none works (no libopenh264 and no
/// GPU); `encoder_unavailable_reason` then says what to install.
pub fn supported_codecs() -> Vec<String> {
    let (h264, hevc) = probe_all();
    let mut codecs = Vec::new();
    if hevc {
        codecs.push("H265".to_string());
    }
    if h264 || hevc {
        codecs.push("H264".to_string());
    }
    codecs
}

/// Whether HEVC may be negotiated: only when a GPU backend encodes it.
pub fn hardware_hevc_supported() -> bool {
    probe_all().1
}

/// Why no video encoder works, naming the packages to install; `None` when one works.
pub fn encoder_unavailable_reason() -> Option<String> {
    let mut reasons = Vec::new();
    for kind in all_backends() {
        match (kind.probe)() {
            Ok(_) => return None,
            Err(reason) => reasons.push(reason),
        }
    }
    // The last resort is last and its reason names what to install.
    reasons.pop().or_else(|| Some(NO_ENCODER.to_string()))
}

/// (H.264 works, HEVC works) over all backends.
fn probe_all() -> (bool, bool) {
    all_backends()
        .iter()
        .filter_map(|kind| (kind.probe)().ok())
        .fold((false, false), |(h264, hevc), caps| {
            (h264 || caps.h264, hevc || caps.hevc)
        })
}

/// The colour formats beyond the standard one this host encodes. On Linux: full range, which
/// every backend converts and signals itself, and 4:4:4 (HEVC Main 4:4:4 10) when a GPU
/// backend encodes a picture in it whose SPS reads back as 10-bit 4:4:4 (probed once per
/// process and per backend, as macOS does). None on Windows.
pub fn supported_colour_formats() -> Vec<ColourFormat> {
    if !cfg!(target_os = "linux") || supported_codecs().is_empty() {
        return Vec::new();
    }
    let mut formats = vec![ColourFormat::FullRange];
    if !chroma444_backends().is_empty() {
        formats.push(ColourFormat::Chroma444);
    }
    formats
}

/// The backends whose 4:4:4 probe passed, probed once per process. The offer is their union;
/// a session granted 4:4:4 opens one of them first.
fn chroma444_backends() -> Vec<&'static str> {
    static FOUND: OnceLock<Vec<&'static str>> = OnceLock::new();
    FOUND
        .get_or_init(|| probe_chroma444(all_backends()))
        .clone()
}

/// How long the 4:4:4 probe of one backend may take (opening it and encoding one picture).
const CHROMA444_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// The names of `kinds` that encode HEVC and produce a real 4:4:4 picture: opened for it, the
/// backend says it encodes 4:4:4 and the SPS of a key frame it encodes reads back as 10-bit
/// 4:4:4. Each backend is probed (two GPUs may differ) and gets a bounded time; one that hangs
/// is left behind.
fn probe_chroma444(kinds: Vec<BackendKind>) -> Vec<&'static str> {
    let mut capable = Vec::new();
    for kind in kinds {
        if !(kind.probe)().is_ok_and(|caps| caps.allows(Codec::Hevc, 640, 360)) {
            continue;
        }
        let (tx, rx) = mpsc::channel();
        let spawned = thread::Builder::new()
            .name(format!("{} 4:4:4 probe", kind.name))
            .spawn(move || {
                let params = OpenParams {
                    width: 640,
                    height: 360,
                    codec: Codec::Hevc,
                    fps: 30,
                    bitrate_bps: 2_000_000,
                    profile: ProfileLevel::HevcMainAuto,
                    full_range: false,
                    chroma444: true,
                    max_qp: None,
                };
                let found = (kind.open)(&params)
                    .ok()
                    .is_some_and(|mut backend| encodes_chroma444(backend.as_mut()));
                let _ = tx.send(found);
            });
        if spawned.is_ok() && rx.recv_timeout(CHROMA444_PROBE_TIMEOUT) == Ok(true) {
            capable.push(kind.name);
        }
    }
    capable
}

/// Whether `backend` (opened for 4:4:4) encodes a key frame whose SPS is 10-bit 4:4:4.
pub(crate) fn encodes_chroma444(backend: &mut dyn EncoderBackend) -> bool {
    if !backend.chroma444() || backend.codec() != Codec::Hevc {
        return false;
    }
    let picture = PixelBuffer::from_bgrx(640, 360, 640 * 4, Arc::new(vec![128; 640 * 360 * 4]));
    let mut out = EncodedUnit::default();
    if !backend.encode(&picture, true, &mut out).unwrap_or(false) {
        return false;
    }
    let found = annexb_units(&out.data)
        .filter(|nal| (nal[0] >> 1) & 0x3f == 33)
        .filter_map(hevc_sps_format)
        .any(|format| ColourFormat::Chroma444.produced_by(&format));
    found
}

/// 90 kHz RTP timestamp of a presentation time in nanoseconds.
pub fn rtp_timestamp_90khz(pts_ns: i64) -> u32 {
    policy::rtp_timestamp_90khz_from_ns(pts_ns)
}

struct EncodeConfig {
    is_shut: bool,
    hevc: bool,
    goal_fps: i64,
    profile_tier: ProfileLevel,
    colour: ColourFormat,
    in_wind_down: bool,
    fallback_label: String,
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

struct Job {
    frame: PixelBuffer,
    timestamp_ns: i64,
    force_key_frame: bool,
    submitted_ns: u64,
}

#[derive(Default)]
struct Mailbox {
    job: Option<Job>,
    /// Bumped to retire the current worker (close, or a hung backend).
    generation: u64,
    worker_running: bool,
    busy_since: Option<Instant>,
    /// Name of the backend kind in use by the worker, for the hang watchdog.
    backend_kind: Option<&'static str>,
}

struct Failure {
    message: Option<String>,
    listener: Option<Callback>,
}

struct Shared {
    config: Mutex<EncodeConfig>,
    intra_gate: Mutex<KeyFrameState>,
    bitrate: Mutex<BitrateState>,
    sink: Mutex<Option<Arc<dyn VideoFrameSink>>>,
    stats: Mutex<EncodeTally>,
    mailbox: Mutex<Mailbox>,
    wake: Condvar,
    /// Backend kinds that failed or hung in this encoder; skipped from then on.
    excluded: Mutex<Vec<&'static str>>,
    /// Backend kinds in preference order (tests substitute their own).
    backends: fn() -> Vec<BackendKind>,
    /// Names of the backend kinds that encode HEVC 4:4:4 (tests substitute their own).
    chroma444: fn() -> Vec<&'static str>,
    failure: Mutex<Failure>,
    /// Readable text or smooth motion, chosen by the viewer.
    priority: Mutex<ContentPriority>,
    tuning: EncoderTuning,
}

/// Owner handle: dropping the last `VideoEncoder` clone retires the worker thread.
struct Owner {
    shared: Arc<Shared>,
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.shared.retire_worker();
    }
}

/// Video encoder feeding a [`VideoFrameSink`]; cheap to clone, thread-safe.
#[derive(Clone)]
pub struct VideoEncoder {
    owner: Arc<Owner>,
}

impl VideoEncoder {
    /// Creates an idle encoder sending to `sink`. Software encoding is the last resort on Linux
    /// and always allowed, so `_allow_software_encoder` has no effect.
    pub fn new(
        sink: Option<Arc<dyn VideoFrameSink>>,
        _allow_software_encoder: bool,
    ) -> VideoEncoder {
        VideoEncoder::with_backends(sink, all_backends, chroma444_backends)
    }

    fn with_backends(
        sink: Option<Arc<dyn VideoFrameSink>>,
        backends: fn() -> Vec<BackendKind>,
        chroma444: fn() -> Vec<&'static str>,
    ) -> VideoEncoder {
        let shared = Arc::new(Shared {
            config: Mutex::new(EncodeConfig {
                is_shut: false,
                hevc: false,
                goal_fps: 30,
                profile_tier: ProfileLevel::H264(H264Profile::High, H264Level::L5_0),
                colour: ColourFormat::Standard,
                in_wind_down: false,
                fallback_label: EncodeTally::default().encoder_label,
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
            sink: Mutex::new(sink),
            stats: Mutex::new(EncodeTally::default()),
            mailbox: Mutex::new(Mailbox::default()),
            wake: Condvar::new(),
            excluded: Mutex::new(Vec::new()),
            backends,
            chroma444,
            failure: Mutex::new(Failure {
                message: None,
                listener: None,
            }),
            priority: Mutex::new(ContentPriority::default()),
            tuning: EncoderTuning::default(),
        });
        VideoEncoder {
            owner: Arc::new(Owner { shared }),
        }
    }

    fn shared(&self) -> &Arc<Shared> {
        &self.owner.shared
    }

    /// Applies the negotiated codec, frame rate and profile/level.
    pub fn configure_codec(&self, hevc: bool, fps: i64, profile_tier: ProfileLevel) {
        let mut config = lock(&self.shared().config);
        config.hevc = hevc;
        config.goal_fps = fps.max(1);
        config.profile_tier = profile_tier;
    }

    /// Applies the colour format granted to the session; backends opened afterwards use it
    /// (falling back to [`ColourFormat::Standard`] when the backend cannot produce it).
    pub fn configure_colour(&self, colour: ColourFormat) {
        lock(&self.shared().config).colour = colour;
    }

    /// Chooses between readable text and smooth motion; takes effect on the next frame.
    pub fn set_content_priority(&self, priority: ContentPriority) {
        *lock(&self.shared().priority) = priority;
    }

    /// Applies the negotiated bitrate cap, fixed benchmark rate and initial target.
    pub fn configure_bitrate(&self, upper_bps: i64, fixed_bps: Option<i64>, initial_bps: i64) {
        let mut b = lock(&self.shared().bitrate);
        b.rate_ceiling_bps = upper_bps;
        b.fixed_benchmark_bitrate_bps = fixed_bps;
        b.target_bitrate_bps = initial_bps;
        b.queued_bps = Some(initial_bps);
    }

    /// Sets the name reported in stats until a backend opens; afterwards the backend's own
    /// name ("openh264 2.4.1 ...", "VA-API ...") is reported, since that is what runs.
    pub fn set_encoder_display_name(&self, name: &str) {
        lock(&self.shared().config).fallback_label = name.to_string();
        let mut stats = lock(&self.shared().stats);
        if stats.width == 0 {
            stats.encoder_label = name.to_string();
        }
    }

    /// Sets the encoder's target frame rate (ignored unless positive).
    pub fn set_target_fps(&self, fps: i64) {
        if fps > 0 {
            lock(&self.shared().config).goal_fps = fps;
        }
    }

    /// Applies a viewer bitrate cap; returns the new cap when the RTC bitrate limits must follow
    /// (that is, unless a fixed benchmark rate is active).
    pub fn update_bitrate_cap(&self, max_bitrate_mbps: Option<i64>) -> Option<i64> {
        let mut b = lock(&self.shared().bitrate);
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
        lock(&self.shared().bitrate).target_bitrate_bps
    }

    /// Queues a bandwidth-estimate target for the next frame; returns true when it dropped by at
    /// least 5% (the caller then signals congestion to file transfers).
    pub fn enqueue_target_bitrate(&self, bps: i64) -> bool {
        if bps <= 0 {
            return false;
        }
        let mut b = lock(&self.shared().bitrate);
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
        self.shared().arm_key_frame();
    }

    /// Sets the callback fired when the encoder drops a frame.
    pub fn set_on_frame_dropped(&self, callback: Option<Callback>) {
        lock(&self.shared().intra_gate).skip_listener = callback;
    }

    /// Sets the callback fired when no backend can encode the negotiated codec (for example
    /// HEVC after the GPU failed: openh264 cannot take over, the viewer must renegotiate
    /// H.264). [`VideoEncoder::failure`] then holds the reason.
    pub fn set_on_encoder_failure(&self, callback: Option<Callback>) {
        lock(&self.shared().failure).listener = callback;
    }

    /// Why encoding stopped, when no backend can encode the negotiated codec.
    pub fn failure(&self) -> Option<String> {
        lock(&self.shared().failure).message.clone()
    }

    /// Replaces the packetizer receiving encoded frames.
    pub fn set_sink(&self, sink: Option<Arc<dyn VideoFrameSink>>) {
        *lock(&self.shared().sink) = sink;
    }

    /// Marks the next frames as post-stop settle refinements (or live frames).
    pub fn set_post_stop_settle(&self, active: bool) {
        lock(&self.shared().config).in_wind_down = active;
    }

    /// Encoder statistics.
    pub fn stats(&self) -> EncodeTally {
        lock(&self.shared().stats).clone()
    }

    /// Encoder figures derived from the statistics.
    pub fn encoder_snapshot(&self) -> EncoderReadout {
        lock(&self.shared().stats).snapshot()
    }

    /// Stops encoding: no frame is accepted afterwards, the backend is closed on the encoder
    /// thread and the sink is released.
    pub fn close(&self) {
        lock(&self.shared().config).is_shut = true;
        self.shared().retire_worker();
        *lock(&self.shared().sink) = None;
        lock(&self.shared().intra_gate).skip_listener = None;
    }

    /// Queues one frame for encoding and returns at once. A frame still waiting from before is
    /// replaced (and reported as dropped); its key-frame request carries over.
    pub fn push_video_frame(
        &self,
        pixel_buffer: &PixelBuffer,
        timestamp_ns: i64,
        force_key_frame: bool,
    ) {
        if pixel_buffer.width() == 0 || pixel_buffer.height() == 0 {
            return;
        }
        if lock(&self.shared().config).is_shut {
            return;
        }
        let shared = self.shared();
        let mut dropped = false;
        let mut spawn = None;
        {
            let mut mailbox = lock(&shared.mailbox);
            let carried_key = mailbox.job.take().is_some_and(|old| {
                dropped = true;
                old.force_key_frame
            });
            mailbox.job = Some(Job {
                frame: pixel_buffer.clone(),
                timestamp_ns,
                force_key_frame: force_key_frame || carried_key,
                submitted_ns: uptime_ns(),
            });
            if let Some(since) = mailbox.busy_since {
                if since.elapsed() > HUNG_AFTER {
                    // The worker is stuck in a backend call: leave it behind and start over
                    // without that backend.
                    let hung = mailbox.backend_kind.take();
                    eprintln!(
                        "Video encoder {} stopped responding; switching backend",
                        hung.unwrap_or("backend")
                    );
                    if let Some(kind) = hung {
                        lock(&shared.excluded).push(kind);
                    }
                    mailbox.generation += 1;
                    mailbox.worker_running = false;
                    mailbox.busy_since = None;
                    lock(&shared.intra_gate).intra_due = true;
                }
            }
            if !mailbox.worker_running {
                mailbox.worker_running = true;
                spawn = Some(mailbox.generation);
            }
        }
        shared.wake.notify_all();
        if dropped {
            shared.report_skip();
        }
        if let Some(generation) = spawn {
            let worker_shared = shared.clone();
            let started = thread::Builder::new()
                .name("video-encoder".into())
                .spawn(move || Worker::new(worker_shared, generation).run());
            if started.is_err() {
                lock(&shared.mailbox).worker_running = false;
            }
        }
    }
}

impl Shared {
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

    fn retire_worker(&self) {
        let mut mailbox = lock(&self.mailbox);
        mailbox.job = None;
        mailbox.generation += 1;
        mailbox.worker_running = false;
        mailbox.busy_since = None;
        drop(mailbox);
        self.wake.notify_all();
    }

    fn set_failure(&self, message: Option<String>) {
        let listener = {
            let mut failure = lock(&self.failure);
            if failure.message == message {
                return;
            }
            failure.message = message.clone();
            failure.listener.clone()
        };
        if let Some(message) = message {
            eprintln!("Video encoding unavailable: {message}");
            if let Some(listener) = listener {
                listener();
            }
        }
    }
}

/// An open backend and what it was opened for.
struct Session {
    backend: Box<dyn EncoderBackend>,
    kind: &'static str,
    width: u32,
    height: u32,
    codec: Codec,
    profile: ProfileLevel,
    fps_in_force: i64,
    polish_in_force: bool,
    /// QP cap the backend was given last (`None`: uncapped).
    qp_in_force: Option<u32>,
    colour: ColourFormat,
    last_key: Instant,
}

/// Annex B access unit split for the packetizer.
#[derive(Default)]
struct Packetized {
    avcc: Vec<u8>,
    vps: Vec<u8>,
    sps: Vec<u8>,
    pps: Vec<u8>,
    has_idr: bool,
}

struct Worker {
    shared: Arc<Shared>,
    generation: u64,
    session: Option<Session>,
    out: EncodedUnit,
    split: Packetized,
    /// Parameter sets of the last key frame, for a key frame that comes without them.
    last_sets: (Vec<u8>, Vec<u8>, Vec<u8>),
    /// Reads the slice QP of each frame of the open session.
    qp_reader: SliceQpReader,
}

impl Worker {
    fn new(shared: Arc<Shared>, generation: u64) -> Worker {
        Worker {
            shared,
            generation,
            session: None,
            out: EncodedUnit::default(),
            split: Packetized::default(),
            last_sets: Default::default(),
            qp_reader: SliceQpReader::new(),
        }
    }

    fn current(&self) -> bool {
        lock(&self.shared.mailbox).generation == self.generation
    }

    fn run(mut self) {
        loop {
            let job = {
                let mut mailbox = lock(&self.shared.mailbox);
                loop {
                    if mailbox.generation != self.generation {
                        return;
                    }
                    if let Some(job) = mailbox.job.take() {
                        mailbox.busy_since = Some(Instant::now());
                        break job;
                    }
                    mailbox = self
                        .shared
                        .wake
                        .wait(mailbox)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
            };
            self.encode(job);
            let mut mailbox = lock(&self.shared.mailbox);
            if mailbox.generation != self.generation {
                return;
            }
            mailbox.busy_since = None;
        }
    }

    /// Opens the first usable backend for this frame, skipping those excluded; see
    /// [`session_order`].
    fn open(&mut self, width: u32, height: u32, codec: Codec, config: &EncodeConfig) -> bool {
        let (bps, pinned) = {
            let b = lock(&self.shared.bitrate);
            (
                b.target_bitrate_bps,
                b.fixed_benchmark_bitrate_bps.is_some(),
            )
        };
        let fps = config.goal_fps.clamp(1, 240);
        let opening_qp = max_qp(
            self.shared
                .tuning
                .max_frame_qp(*lock(&self.shared.priority)),
        );
        let params = OpenParams {
            width,
            height,
            codec,
            fps: fps as u32,
            bitrate_bps: self.effective_bps(bps, pinned, false, false, 0, 0),
            profile: config.profile_tier,
            full_range: config.colour == ColourFormat::FullRange,
            chroma444: config.colour == ColourFormat::Chroma444 && codec == Codec::Hevc,
            max_qp: opening_qp,
        };
        let excluded = lock(&self.shared.excluded).clone();
        let kinds = (self.shared.backends)()
            .into_iter()
            .filter(|kind| !excluded.contains(&kind.name))
            .collect();
        // The 4:4:4 probe results are only needed (and only looked up) when 4:4:4 is granted.
        let chroma444 = if params.chroma444 {
            (self.shared.chroma444)()
        } else {
            Vec::new()
        };
        let mut reasons = Vec::new();
        for kind in session_order(kinds, &params, &chroma444) {
            match open_kind(&kind, &params) {
                Ok(backend) => {
                    let (colour, format) = backend_colour(backend.as_ref());
                    {
                        let mut stats = lock(&self.shared.stats);
                        stats.width = i64::from(width);
                        stats.height = i64::from(height);
                        stats.encoder_label = backend.name().to_string();
                        stats.colour = colour;
                        stats.stream_format = Some(format);
                    }
                    self.qp_reader = SliceQpReader::new();
                    lock(&self.shared.mailbox).backend_kind = Some(kind.name);
                    self.session = Some(Session {
                        backend,
                        kind: kind.name,
                        width,
                        height,
                        codec,
                        profile: config.profile_tier,
                        fps_in_force: fps,
                        polish_in_force: false,
                        qp_in_force: opening_qp,
                        colour: config.colour,
                        last_key: Instant::now(),
                    });
                    self.shared.set_failure(None);
                    return true;
                }
                Err(reason) => reasons.push(format!("{}: {reason}", kind.name)),
            }
        }
        let codec_name = if codec == Codec::Hevc {
            "HEVC"
        } else {
            "H.264"
        };
        let hint = if codec == Codec::Hevc {
            "; renegotiate with H.264"
        } else {
            ""
        };
        self.shared.set_failure(Some(format!(
            "no encoder for {codec_name} at {width}x{height} ({}){hint}",
            reasons.join("; ")
        )));
        false
    }

    fn encode(&mut self, job: Job) {
        let config = {
            let c = lock(&self.shared.config);
            EncodeConfig {
                is_shut: c.is_shut,
                hevc: c.hevc,
                goal_fps: c.goal_fps,
                profile_tier: c.profile_tier,
                colour: c.colour,
                in_wind_down: c.in_wind_down,
                fallback_label: String::new(),
            }
        };
        if config.is_shut {
            return;
        }
        let width = job.frame.width() as u32;
        let height = job.frame.height() as u32;
        let codec = if config.hevc {
            Codec::Hevc
        } else {
            Codec::H264
        };
        let (mut key_frame, key_frame_dropped) = {
            let mut k = lock(&self.shared.intra_gate);
            let due = job.force_key_frame || k.intra_due;
            k.intra_due = false;
            (due, k.intra_skip_run > 0)
        };
        // A backend that fails is replaced by the next one; each kind is tried at most once.
        for _ in 0..=(self.shared.backends)().len() {
            let reopen = self.session.as_ref().is_none_or(|s| {
                (s.width, s.height, s.codec, s.profile, s.colour)
                    != (width, height, codec, config.profile_tier, config.colour)
            });
            if reopen {
                self.session = None;
                if !self.open(width, height, codec, &config) {
                    lock(&self.shared.intra_gate).intra_due = true;
                    return;
                }
                key_frame = true;
            }
            match self.encode_with_session(&job, &config, key_frame, key_frame_dropped) {
                Ok(()) => return,
                Err(error) => {
                    let Some(session) = self.session.take() else {
                        return;
                    };
                    eprintln!("Video encoder {} failed: {error}", session.kind);
                    // The last resort is kept: a fresh instance may work.
                    if session.kind != LAST_RESORT {
                        lock(&self.shared.excluded).push(session.kind);
                    }
                    drop(session);
                    if !self.current() {
                        return;
                    }
                    key_frame = true;
                }
            }
        }
        lock(&self.shared.intra_gate).intra_due = true;
    }

    fn encode_with_session(
        &mut self,
        job: &Job,
        config: &EncodeConfig,
        mut key_frame: bool,
        key_frame_dropped: bool,
    ) -> Result<(), String> {
        let Some(session) = self.session.as_mut() else {
            return Err("no session".to_string());
        };
        if session.last_key.elapsed() > KEY_FRAME_REFRESH {
            key_frame = true;
        }
        let polish_mode = config.in_wind_down && !key_frame;
        let encode_rate = config.goal_fps.max(1);
        let is_uhd = policy::is_uhd(i64::from(session.width), i64::from(session.height));
        let (target_bps, pinned, ceiling) = {
            let b = lock(&self.shared.bitrate);
            (
                b.target_bitrate_bps,
                b.fixed_benchmark_bitrate_bps.is_some(),
                b.rate_ceiling_bps,
            )
        };
        let rate_bps = if polish_mode || key_frame {
            target_bps
        } else {
            0
        };
        let tuning = self.shared.tuning;
        let key_frame_paced = key_frame_dropped || (key_frame && tuning.pace_key_frames);
        let (expected_fps, polish_on) = policy::expected_frame_rate(
            polish_mode,
            key_frame,
            config.in_wind_down,
            key_frame_paced,
            encode_rate,
            rate_bps,
            is_uhd,
        );
        let priority = *lock(&self.shared.priority);
        let qp_cap = max_qp(tuning.frame_qp_cap(priority, key_frame && key_frame_dropped));
        if qp_cap != session.qp_in_force {
            session
                .backend
                .set_max_qp(qp_cap)
                .map_err(|e| e.to_string())?;
            session.qp_in_force = qp_cap;
        }
        let mut queued = lock(&self.shared.bitrate).queued_bps.take();
        if expected_fps != session.fps_in_force || polish_on != session.polish_in_force {
            queued.get_or_insert(target_bps);
        }
        if expected_fps != session.fps_in_force {
            session
                .backend
                .set_fps(expected_fps.clamp(1, 240) as u32)
                .map_err(|e| e.to_string())?;
            session.fps_in_force = expected_fps;
        }
        session.polish_in_force = polish_on;
        if let Some(bps) = queued {
            let upper = if !pinned && polish_on && !key_frame {
                ceiling
            } else {
                0
            };
            let pixels = i64::from(session.width) * i64::from(session.height);
            let effective = live_bps(
                bps,
                pinned,
                polish_on,
                key_frame,
                pixels,
                upper,
                tuning.live_share_percent,
            );
            session
                .backend
                .set_bitrate(effective)
                .map_err(|e| e.to_string())?;
        }

        self.out.data.clear();
        self.out.key_frame = false;
        let Some(frame) = picture_for(session.backend.as_ref(), &job.frame) else {
            // A GPU picture this backend cannot read: the capture goes back to memory, and
            // the first picture from there is a key frame.
            self.shared.arm_key_frame();
            self.shared.report_skip();
            return Ok(());
        };
        let produced = session
            .backend
            .encode(&frame, key_frame, &mut self.out)
            .map_err(|e| e.to_string())?;
        if lock(&self.shared.mailbox).generation != self.generation {
            return Ok(());
        }
        if !produced {
            if key_frame {
                self.shared.intra_after_skip();
            }
            self.shared.report_skip();
            return Ok(());
        }
        let hevc = session.backend.codec() == Codec::Hevc;
        split_access_unit(&self.out.data, hevc, &mut self.split);
        let qp = frame_qp(&mut self.qp_reader, hevc, &self.out.data);
        let is_keyframe = self.out.key_frame || self.split.has_idr;
        if is_keyframe {
            session.last_key = Instant::now();
            let sets = &mut self.last_sets;
            for (fresh, kept) in [
                (&self.split.vps, &mut sets.0),
                (&self.split.sps, &mut sets.1),
                (&self.split.pps, &mut sets.2),
            ] {
                if !fresh.is_empty() {
                    kept.clone_from(fresh);
                }
            }
        }
        self.deliver(job, hevc, is_keyframe, qp);
        Ok(())
    }

    /// Bitrate written to the backend for a requested rate, with the tuning's live share.
    fn effective_bps(
        &self,
        bps: i64,
        pinned: bool,
        polish: bool,
        key_frame: bool,
        pixels: i64,
        upper: i64,
    ) -> u32 {
        let share = self.shared.tuning.live_share_percent;
        live_bps(bps, pinned, polish, key_frame, pixels, upper, share)
    }

    fn deliver(&mut self, job: &Job, hevc: bool, is_keyframe: bool, qp: Option<i32>) {
        if self.split.avcc.is_empty() {
            return;
        }
        let sink = lock(&self.shared.sink).clone();
        let Some(sink) = sink else {
            return;
        };
        fn present(v: &[u8], key: bool) -> Option<&[u8]> {
            (key && !v.is_empty()).then_some(v)
        }
        let (vps, sps, pps) = (
            present(&self.last_sets.0, is_keyframe && hevc),
            present(&self.last_sets.1, is_keyframe),
            present(&self.last_sets.2, is_keyframe),
        );
        let frame = VideoFrame {
            codec: if hevc {
                VideoCodec::H265
            } else {
                VideoCodec::H264
            },
            data: &self.split.avcc,
            len: self.split.avcc.len(),
            is_avcc: 1,
            rtp_timestamp_90khz: rtp_timestamp_90khz(job.timestamp_ns),
            is_keyframe: i32::from(is_keyframe),
            vps,
            vps_len: vps.map_or(0, <[u8]>::len),
            sps,
            sps_len: sps.map_or(0, <[u8]>::len),
            pps,
            pps_len: pps.map_or(0, <[u8]>::len),
        };
        if sink.send_video_frame_ex(&frame) <= 0 {
            lock(&self.shared.intra_gate).intra_due = true;
            return;
        }
        if is_keyframe {
            lock(&self.shared.intra_gate).intra_skip_run = 0;
        }
        let now = uptime_ns();
        let mut stats = lock(&self.shared.stats);
        if stats.first_stamp_ns == 0 {
            stats.first_stamp_ns = now;
        }
        stats.prev_stamp_ns = now;
        stats.encode_ns_sum = stats
            .encode_ns_sum
            .wrapping_add(now.saturating_sub(job.submitted_ns));
        stats.frames_encoded += 1;
        if let Some(qp) = qp {
            stats.note_qp(qp);
        }
    }
}

/// The picture `backend` encodes for `frame`: the frame itself, or a GPU picture read back
/// into memory for a backend that cannot take it. `None` when it cannot be read back; the
/// picture's capture is then told to send pictures in memory.
#[cfg(target_os = "linux")]
fn picture_for(backend: &dyn EncoderBackend, frame: &PixelBuffer) -> Option<PixelBuffer> {
    let Some(gpu) = frame.dmabuf() else {
        return Some(frame.clone());
    };
    if backend.takes_gpu_picture(frame) {
        return Some(frame.clone());
    }
    gpu.route.refuse(&format!(
        "the {} encoder reads pictures from memory",
        backend.name()
    ));
    frame.to_memory()
}

/// Pictures on Windows go to the backend as they are.
#[cfg(not(target_os = "linux"))]
fn picture_for(_backend: &dyn EncoderBackend, frame: &PixelBuffer) -> Option<PixelBuffer> {
    Some(frame.clone())
}

/// The colour format an open backend delivers and the stream format it writes.
fn backend_colour(backend: &dyn EncoderBackend) -> (ColourFormat, StreamFormat) {
    if backend.chroma444() {
        let format = StreamFormat::new(10, 3, Some(backend.full_range()));
        (ColourFormat::Chroma444, format)
    } else if backend.full_range() {
        let colour = ColourFormat::FullRange;
        (colour, colour.stream_format())
    } else {
        let colour = ColourFormat::Standard;
        (colour, colour.stream_format())
    }
}

/// `kinds` in the order a session tries them: those found able to encode the codec at this
/// size in the granted colour format first, then the rest, each group in the given order. So
/// with two GPUs a session granted HEVC 4:4:4 opens on the one that does it, and when none
/// does the order is unchanged and the first one that opens encodes 4:2:0 as before. Full
/// range needs no choice: every backend converts and signals it itself.
fn session_order(
    kinds: Vec<BackendKind>,
    params: &OpenParams,
    chroma444: &[&str],
) -> Vec<BackendKind> {
    let honours = |kind: &BackendKind| {
        (kind.probe)().is_ok_and(|caps| caps.allows(params.codec, params.width, params.height))
            && (!params.chroma444 || chroma444.contains(&kind.name))
    };
    let (mut first, rest): (Vec<_>, Vec<_>) = kinds.into_iter().partition(honours);
    first.extend(rest);
    first
}

fn open_kind(kind: &BackendKind, params: &OpenParams) -> Result<Box<dyn EncoderBackend>, String> {
    let caps = (kind.probe)()?;
    if !caps.allows(params.codec, params.width, params.height) {
        return Err(format!(
            "cannot encode {:?} at {}x{} (limit {}x{})",
            params.codec, params.width, params.height, caps.max_width, caps.max_height
        ));
    }
    (kind.open)(params).map_err(|e| e.to_string())
}

/// Bitrate written to the backend, as macOS writes it to VideoToolbox: live frames get
/// `live_share_percent` of the target.
fn live_bps(
    bps: i64,
    pinned: bool,
    polish: bool,
    key_frame: bool,
    pixels: i64,
    upper: i64,
    live_share_percent: i64,
) -> u32 {
    let effective = policy::live_share_bitrate_bps(
        bps,
        pinned,
        polish,
        key_frame,
        pixels,
        upper,
        live_share_percent,
    );
    policy::MIN_BITRATE_BPS
        .max(effective)
        .min(i64::from(u32::MAX)) as u32
}

/// The cap given to a backend for a frame QP cap of the tuning: `None` when uncapped.
fn max_qp(cap: i64) -> Option<u32> {
    (cap < UNCAPPED_QP).then(|| cap.clamp(1, UNCAPPED_QP) as u32)
}

/// The slice QP of the first slice of an Annex B access unit; its parameter sets are taken in
/// first, and the reader keeps them for the frames that come without.
fn frame_qp(reader: &mut SliceQpReader, hevc: bool, annexb: &[u8]) -> Option<i32> {
    for nal in annex_b_units(annexb) {
        let Some(&first) = nal.first() else {
            continue;
        };
        let kind = if hevc {
            (first >> 1) & 0x3f
        } else {
            first & 0x1f
        };
        match (hevc, kind) {
            (false, 7 | 8) | (true, 33 | 34) => reader.parameter_set(hevc, nal),
            (false, 1 | 5) | (true, 0..=9 | 16..=21) => return reader.slice(hevc, nal),
            _ => {}
        }
    }
    None
}

/// Splits an Annex B access unit: parameter sets go to their own fields (the packetizer sends
/// them as one aggregation packet before a key frame), delimiters are dropped, and the rest is
/// written length-prefixed (4-byte big-endian lengths).
fn split_access_unit(annexb: &[u8], hevc: bool, out: &mut Packetized) {
    out.avcc.clear();
    out.vps.clear();
    out.sps.clear();
    out.pps.clear();
    out.has_idr = false;
    for nal in annexb_units(annexb) {
        let kind = if hevc {
            (nal[0] >> 1) & 0x3f
        } else {
            nal[0] & 0x1f
        };
        let slot = match (hevc, kind) {
            (false, 7) | (true, 33) => Some(&mut out.sps),
            (false, 8) | (true, 34) => Some(&mut out.pps),
            (true, 32) => Some(&mut out.vps),
            (false, 9) | (true, 35) => continue,
            _ => None,
        };
        match slot {
            Some(slot) => {
                if slot.is_empty() {
                    slot.extend_from_slice(nal);
                }
            }
            None => {
                out.has_idr |= if hevc {
                    (16..=21).contains(&kind)
                } else {
                    kind == 5
                };
                out.avcc
                    .extend_from_slice(&(nal.len() as u32).to_be_bytes());
                out.avcc.extend_from_slice(nal);
            }
        }
    }
}

/// NAL units of an Annex B stream (3- or 4-byte start codes); trailing zero bytes before the
/// next start code are not part of a unit.
fn annexb_units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let ends: Vec<usize> = starts
        .iter()
        .skip(1)
        .map(|s| s - 3)
        .chain(std::iter::once(data.len()))
        .collect();
    starts.into_iter().zip(ends).filter_map(move |(s, e)| {
        let mut e = e;
        while e > s && data[e - 1] == 0 {
            e -= 1;
        }
        (e > s).then(|| &data[s..e])
    })
}

#[cfg(all(test, target_os = "linux"))]
impl VideoEncoder {
    /// Waits until the queued frame has been encoded (tests only).
    fn wait_idle(&self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            {
                let m = lock(&self.shared().mailbox);
                if m.job.is_none() && m.busy_since.is_none() {
                    return;
                }
            }
            thread::sleep(Duration::from_millis(1));
        }
        panic!("encoder did not finish");
    }
}

// The tests use openh264 and Linux test pictures; the shared logic they cover is the same on
// Windows.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    //! Unit tests run everywhere. The `#[ignore]` ones need libopenh264 and write streams for
    //! external checks: `POLTER_H264_OUT=<dir> cargo test --release -- --ignored --nocapture`.

    use super::super::backend::I420;
    use super::*;

    /// Synthetic desktop: title bar, window chrome, lines of "text" (glyph-like strokes) that
    /// scroll by `scroll` pixels, and a small clock area that changes with `tick`.
    pub(crate) fn desktop(width: usize, height: usize, scroll: usize, tick: usize) -> PixelBuffer {
        let stride = width * 4 + 64;
        let mut px = vec![0u8; stride * height];
        for y in 0..height {
            for x in 0..width {
                let o = y * stride + x * 4;
                let (r, g, b) = if y < 28 {
                    (40, 44, 52)
                } else if x < width / 5 {
                    // Sidebar with a vertical gradient.
                    let t = (y * 255 / height) as u8;
                    (30 + t / 8, 60 + t / 6, 90 + t / 4)
                } else {
                    let ty = y + scroll;
                    let line = ty / 18;
                    let in_glyph_row = ty % 18 >= 4 && ty % 18 < 15;
                    let gx = x / 7;
                    let seed = (line * 131 + gx * 31) % 97;
                    let glyph_on = in_glyph_row && seed > 20 && !gx.is_multiple_of(13);
                    let stroke = (x % 7 == 1
                        || (ty % 18 == 9 && x % 7 < 5)
                        || ((x + ty).is_multiple_of(7) && seed.is_multiple_of(3)))
                        && x % 7 < 6;
                    if glyph_on && stroke {
                        (20, 20, 20)
                    } else {
                        (250, 250, 248)
                    }
                };
                px[o] = b;
                px[o + 1] = g;
                px[o + 2] = r;
            }
        }
        // A playing video in a window when `scroll` is odd (noise that changes every frame).
        if scroll % 2 == 1 {
            let mut seed = (tick as u32).wrapping_mul(2_654_435_761) | 1;
            for y in height / 3..height * 2 / 3 {
                for x in width / 3..width * 2 / 3 {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    let o = y * stride + x * 4;
                    let base = ((x + y + tick * 4) % 256) as u8;
                    px[o] = base.wrapping_add((seed & 0x1f) as u8);
                    px[o + 1] = base / 2 + ((seed >> 8) & 0x1f) as u8;
                    px[o + 2] = 255 - base;
                }
            }
        }
        // Clock in the title bar.
        for y in 6..22 {
            for x in width.saturating_sub(90)..width.saturating_sub(10) {
                let on = (x / 6 + tick).is_multiple_of(4) || (y == 13 && tick.is_multiple_of(2));
                let o = y * stride + x * 4;
                px[o..o + 3].fill(if on { 230 } else { 40 });
            }
        }
        PixelBuffer::from_bgrx(width, height, stride, Arc::new(px))
    }

    struct Recorder {
        frames: Mutex<Vec<(Vec<u8>, bool, u32)>>,
    }

    impl VideoFrameSink for Recorder {
        fn send_video_frame_ex(&self, frame: &VideoFrame<'_>) -> i32 {
            // Rebuild Annex B with the parameter sets in front of key frames.
            let mut au = Vec::new();
            for set in [frame.vps, frame.sps, frame.pps].into_iter().flatten() {
                au.extend_from_slice(&[0, 0, 0, 1]);
                au.extend_from_slice(set);
            }
            let units = policy::avcc_nal_units(&frame.data[..frame.len]).expect("valid AVCC");
            for unit in units {
                au.extend_from_slice(&[0, 0, 0, 1]);
                au.extend_from_slice(unit);
            }
            lock(&self.frames).push((au, frame.is_keyframe != 0, frame.rtp_timestamp_90khz));
            1
        }
    }

    fn recorder() -> Arc<Recorder> {
        Arc::new(Recorder {
            frames: Mutex::new(Vec::new()),
        })
    }

    fn out_dir() -> Option<std::path::PathBuf> {
        std::env::var_os("POLTER_H264_OUT").map(Into::into)
    }

    mod hang {
        //! Backends for the hang watchdog test: one that blocks in `encode` until released,
        //! and one that answers at once.
        use super::super::super::backend::{BackendError, Capabilities};
        use super::*;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        pub(super) static RELEASE: AtomicBool = AtomicBool::new(false);
        pub(super) static BLOCKED_RETURNED: AtomicBool = AtomicBool::new(false);
        pub(super) static STEADY_KEYS: AtomicUsize = AtomicUsize::new(0);

        struct Fake {
            name: &'static str,
            blocks: bool,
        }

        impl EncoderBackend for Fake {
            fn name(&self) -> &str {
                self.name
            }
            fn codec(&self) -> Codec {
                Codec::H264
            }
            fn encode(
                &mut self,
                _frame: &PixelBuffer,
                force_idr: bool,
                out: &mut EncodedUnit,
            ) -> Result<bool, BackendError> {
                if self.blocks {
                    while !RELEASE.load(Ordering::SeqCst) {
                        thread::sleep(Duration::from_millis(5));
                    }
                    BLOCKED_RETURNED.store(true, Ordering::SeqCst);
                }
                // SPS, PPS and an IDR slice, or a P slice; the blocking backend marks its slice
                // with 0xbb so a late delivery would show.
                let mark = if self.blocks { 0xbb } else { 0x88 };
                out.data.clear();
                if force_idr {
                    out.data
                        .extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1f]);
                    out.data
                        .extend_from_slice(&[0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80]);
                    out.data.extend_from_slice(&[0, 0, 0, 1, 0x65, mark, 0x80]);
                    if !self.blocks {
                        STEADY_KEYS.fetch_add(1, Ordering::SeqCst);
                    }
                } else {
                    out.data.extend_from_slice(&[0, 0, 0, 1, 0x41, mark, 0x80]);
                }
                out.key_frame = force_idr;
                Ok(true)
            }
            fn set_bitrate(&mut self, _bps: u32) -> Result<(), BackendError> {
                Ok(())
            }
            fn set_fps(&mut self, _fps: u32) -> Result<(), BackendError> {
                Ok(())
            }
        }

        fn caps() -> Result<Capabilities, String> {
            Ok(Capabilities {
                h264: true,
                hevc: false,
                max_width: 8192,
                max_height: 8192,
            })
        }

        pub(super) fn backends() -> Vec<BackendKind> {
            vec![
                BackendKind {
                    name: "blocking",
                    probe: caps,
                    open: |_| {
                        Ok(Box::new(Fake {
                            name: "blocking",
                            blocks: true,
                        }))
                    },
                },
                BackendKind {
                    name: "steady",
                    probe: caps,
                    open: |_| {
                        Ok(Box::new(Fake {
                            name: "steady",
                            blocks: false,
                        }))
                    },
                },
            ]
        }
    }

    mod rec {
        //! A backend that records what the encoder asks of it and writes real H.264 headers
        //! (slices of QP 26), so the QP reader has something to read.
        use super::super::super::backend::{BackendError, Capabilities};
        use super::super::super::gpu::AvcProfile;
        use super::super::super::vaapi_headers::{avc_parameter_sets, avc_slice_header, AvcStream};
        use super::*;

        pub(super) static CALLS: Mutex<Vec<String>> = Mutex::new(Vec::new());
        /// Held by each test that reads `CALLS`.
        pub(super) static SERIAL: Mutex<()> = Mutex::new(());

        fn note(call: String) {
            lock(&CALLS).push(call);
        }

        struct Recording {
            stream: AvcStream,
            frame_num: u32,
        }

        impl EncoderBackend for Recording {
            fn name(&self) -> &str {
                "recording"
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
                if frame.dmabuf().is_some() {
                    note("a GPU picture".to_string());
                } else if frame.bytes().len() < frame.width() * frame.height() * 4 {
                    note("a picture without its pixels".to_string());
                }
                note(format!("encode idr={force_idr}"));
                if force_idr {
                    self.frame_num = 0;
                    out.data.extend(avc_parameter_sets(&self.stream));
                }
                let (slice, _) = avc_slice_header(&self.stream, force_idr, self.frame_num, 0, 0);
                out.data.extend(slice);
                self.frame_num = (self.frame_num + 1) % 256;
                out.key_frame = force_idr;
                Ok(true)
            }
            fn set_bitrate(&mut self, bps: u32) -> Result<(), BackendError> {
                note(format!("bitrate {bps}"));
                Ok(())
            }
            fn set_fps(&mut self, fps: u32) -> Result<(), BackendError> {
                note(format!("fps {fps}"));
                Ok(())
            }
            fn set_max_qp(&mut self, qp: Option<u32>) -> Result<(), BackendError> {
                note(format!("max_qp {qp:?}"));
                Ok(())
            }
            fn full_range(&self) -> bool {
                self.stream.full_range
            }
        }

        fn caps() -> Result<Capabilities, String> {
            Ok(Capabilities {
                h264: true,
                hevc: false,
                max_width: 8192,
                max_height: 8192,
            })
        }

        pub(super) fn backends() -> Vec<BackendKind> {
            vec![BackendKind {
                name: "recording",
                probe: caps,
                open: |p| {
                    note(format!(
                        "open bps={} fps={} max_qp={:?} full={}",
                        p.bitrate_bps, p.fps, p.max_qp, p.full_range
                    ));
                    Ok(Box::new(Recording {
                        stream: AvcStream {
                            profile: AvcProfile::High,
                            level_idc: 40,
                            width: p.width,
                            height: p.height,
                            coded_width: p.width.div_ceil(16) * 16,
                            coded_height: p.height.div_ceil(16) * 16,
                            fps: p.fps,
                            full_range: p.full_range,
                        },
                        frame_num: 0,
                    }))
                },
            }]
        }
    }

    /// HEVC backends for the 4:4:4 probe: each writes the parameter sets of the stream it
    /// claims, or (the liar) claims 4:4:4 and writes 4:2:0.
    mod hevc444 {
        use super::super::super::backend::{BackendError, BackendKind, Capabilities};
        use super::super::super::vaapi_headers::{hevc_parameter_sets, HevcStream, HevcTools};
        use super::*;

        pub(super) struct Hevc {
            pub claims: bool,
            pub writes: bool,
        }

        impl EncoderBackend for Hevc {
            fn name(&self) -> &str {
                "hevc"
            }
            fn codec(&self) -> Codec {
                Codec::Hevc
            }
            fn encode(
                &mut self,
                _frame: &PixelBuffer,
                force_idr: bool,
                out: &mut EncodedUnit,
            ) -> Result<bool, BackendError> {
                if force_idr {
                    out.data.extend(hevc_parameter_sets(&HevcStream {
                        level_idc: 93,
                        width: 640,
                        height: 360,
                        coded_width: 640,
                        coded_height: 368,
                        fps: 30,
                        tools: HevcTools::default(),
                        full_range: false,
                        chroma444: self.writes,
                    }));
                }
                out.data.extend([0, 0, 0, 1, 19 << 1, 1, 0xaf]);
                out.key_frame = force_idr;
                Ok(true)
            }
            fn set_bitrate(&mut self, _: u32) -> Result<(), BackendError> {
                Ok(())
            }
            fn set_fps(&mut self, _: u32) -> Result<(), BackendError> {
                Ok(())
            }
            fn chroma444(&self) -> bool {
                self.claims
            }
        }

        fn caps() -> Result<Capabilities, String> {
            Ok(Capabilities {
                h264: false,
                hevc: true,
                max_width: 4096,
                max_height: 4096,
            })
        }

        /// A backend kind that opens `Hevc` with the claim and the stream given.
        pub(super) fn kind(
            open: fn(&OpenParams) -> Result<Box<dyn EncoderBackend>, BackendError>,
        ) -> BackendKind {
            BackendKind {
                name: "hevc",
                probe: caps,
                open,
            }
        }

        pub(super) fn real(p: &OpenParams) -> Result<Box<dyn EncoderBackend>, BackendError> {
            Ok(Box::new(Hevc {
                claims: p.chroma444,
                writes: p.chroma444,
            }))
        }

        pub(super) fn liar(_: &OpenParams) -> Result<Box<dyn EncoderBackend>, BackendError> {
            Ok(Box::new(Hevc {
                claims: true,
                writes: false,
            }))
        }

        pub(super) fn plain(_: &OpenParams) -> Result<Box<dyn EncoderBackend>, BackendError> {
            Ok(Box::new(Hevc {
                claims: false,
                writes: false,
            }))
        }

        pub(super) fn fails(_: &OpenParams) -> Result<Box<dyn EncoderBackend>, BackendError> {
            Err(BackendError::Unsupported("no".into()))
        }
    }

    #[test]
    fn chroma444_is_offered_only_when_the_stream_says_so() {
        use hevc444::*;
        assert_eq!(probe_chroma444(vec![kind(real)]), ["hevc"]);
        assert_eq!(
            probe_chroma444(vec![kind(fails), kind(plain), kind(real)]),
            ["hevc"]
        );
        // Saying so is not enough: the SPS must be 10-bit 4:4:4.
        assert!(probe_chroma444(vec![kind(liar)]).is_empty());
        assert!(probe_chroma444(vec![kind(plain), kind(fails)]).is_empty());
        assert!(probe_chroma444(Vec::new()).is_empty());
        // What a session reports for an open backend.
        let real444 = Hevc {
            claims: true,
            writes: true,
        };
        assert_eq!(
            backend_colour(&real444),
            (
                ColourFormat::Chroma444,
                StreamFormat::new(10, 3, Some(false))
            )
        );
        let plain = Hevc {
            claims: false,
            writes: false,
        };
        assert_eq!(
            backend_colour(&plain),
            (
                ColourFormat::Standard,
                ColourFormat::Standard.stream_format()
            )
        );
    }

    /// Backends for choosing one per session on a machine with two GPUs: each kind has fixed
    /// abilities, writes the parameter sets of the stream it encodes, and is named after them.
    mod duo {
        use super::super::super::backend::{BackendError, BackendKind, Capabilities};
        use super::super::super::gpu::AvcProfile;
        use super::super::super::vaapi_headers::{
            avc_parameter_sets, avc_slice_header, hevc_parameter_sets, AvcStream, HevcStream,
            HevcTools,
        };
        use super::*;

        /// The size the 4:4:4 probe opens at; the picky kinds misbehave at any other size.
        const PROBE_WIDTH: u32 = 640;

        struct Fake {
            name: &'static str,
            params: OpenParams,
            chroma444: bool,
            fails_encode: bool,
            frame_num: u32,
        }

        impl EncoderBackend for Fake {
            fn name(&self) -> &str {
                self.name
            }
            fn codec(&self) -> Codec {
                self.params.codec
            }
            fn encode(
                &mut self,
                _frame: &PixelBuffer,
                force_idr: bool,
                out: &mut EncodedUnit,
            ) -> Result<bool, BackendError> {
                if self.fails_encode {
                    return Err(BackendError::Failed("lost the device".into()));
                }
                let p = &self.params;
                let (coded_width, coded_height) =
                    (p.width.div_ceil(16) * 16, p.height.div_ceil(16) * 16);
                if p.codec == Codec::Hevc {
                    if force_idr {
                        out.data.extend(hevc_parameter_sets(&HevcStream {
                            level_idc: 93,
                            width: p.width,
                            height: p.height,
                            coded_width,
                            coded_height,
                            fps: p.fps,
                            tools: HevcTools::default(),
                            full_range: p.full_range,
                            chroma444: self.chroma444,
                        }));
                        out.data.extend([0, 0, 0, 1, 19 << 1, 1, 0xaf]);
                    } else {
                        out.data.extend([0, 0, 0, 1, 1 << 1, 1, 0xaf]);
                    }
                } else {
                    let stream = AvcStream {
                        profile: AvcProfile::High,
                        level_idc: 40,
                        width: p.width,
                        height: p.height,
                        coded_width,
                        coded_height,
                        fps: p.fps,
                        full_range: p.full_range,
                    };
                    if force_idr {
                        self.frame_num = 0;
                        out.data.extend(avc_parameter_sets(&stream));
                    }
                    out.data
                        .extend(avc_slice_header(&stream, force_idr, self.frame_num, 0, 0).0);
                    self.frame_num = (self.frame_num + 1) % 256;
                }
                out.key_frame = force_idr;
                Ok(true)
            }
            fn set_bitrate(&mut self, _: u32) -> Result<(), BackendError> {
                Ok(())
            }
            fn set_fps(&mut self, _: u32) -> Result<(), BackendError> {
                Ok(())
            }
            fn full_range(&self) -> bool {
                self.params.full_range
            }
            fn chroma444(&self) -> bool {
                self.chroma444
            }
        }

        fn h264_only() -> Result<Capabilities, String> {
            Ok(Capabilities {
                h264: true,
                hevc: false,
                max_width: 4096,
                max_height: 4096,
            })
        }

        fn h264_and_hevc() -> Result<Capabilities, String> {
            Ok(Capabilities {
                hevc: true,
                ..h264_only()?
            })
        }

        /// Opens `name`, encoding 4:4:4 when asked and `can444`.
        fn fake(
            name: &'static str,
            p: &OpenParams,
            can444: bool,
        ) -> Result<Box<dyn EncoderBackend>, BackendError> {
            Ok(Box::new(Fake {
                name,
                params: *p,
                chroma444: can444 && p.chroma444 && p.codec == Codec::Hevc,
                fails_encode: false,
                frame_num: 0,
            }))
        }

        /// NVENC on a GPU without HEVC.
        pub(super) const NV_H264: BackendKind = BackendKind {
            name: "nv-h264",
            probe: h264_only,
            open: |p| fake("nv-h264", p, false),
        };
        /// NVENC encoding HEVC 4:2:0 only.
        pub(super) const NV_HEVC420: BackendKind = BackendKind {
            name: "nv-hevc420",
            probe: h264_and_hevc,
            open: |p| fake("nv-hevc420", p, false),
        };
        /// VA-API encoding HEVC 4:2:0 only.
        pub(super) const VA_HEVC420: BackendKind = BackendKind {
            name: "va-hevc420",
            probe: h264_and_hevc,
            open: |p| fake("va-hevc420", p, false),
        };
        /// VA-API encoding HEVC 4:4:4.
        pub(super) const VA_HEVC444: BackendKind = BackendKind {
            name: "va-hevc444",
            probe: h264_and_hevc,
            open: |p| fake("va-hevc444", p, true),
        };
        /// HEVC 4:4:4 at the probe, but no session opens at any other size.
        pub(super) const VA_OPEN_FAILS: BackendKind = BackendKind {
            name: "va-open-fails",
            probe: h264_and_hevc,
            open: |p| {
                if p.width != PROBE_WIDTH {
                    return Err(BackendError::Failed("device busy".into()));
                }
                fake("va-open-fails", p, true)
            },
        };
        /// HEVC 4:4:4 at the probe, but every session fails on its first frame.
        pub(super) const VA_ENCODE_FAILS: BackendKind = BackendKind {
            name: "va-encode-fails",
            probe: h264_and_hevc,
            open: |p| {
                Ok(Box::new(Fake {
                    name: "va-encode-fails",
                    params: *p,
                    chroma444: p.chroma444,
                    fails_encode: p.width != PROBE_WIDTH,
                    frame_num: 0,
                }))
            },
        };
        /// The software last resort.
        pub(super) const SOFT: BackendKind = BackendKind {
            name: "soft",
            probe: h264_only,
            open: |p| fake("soft", p, false),
        };
    }

    /// Pushes one frame after configuring `codec` and `colour`; returns the backend that
    /// encoded it, the colour it delivered and whether the frame reached the sink as a key
    /// frame.
    fn encode_on(
        encoder: &VideoEncoder,
        sink: &Recorder,
        hevc: bool,
        colour: ColourFormat,
    ) -> (String, ColourFormat, bool) {
        let profile = if hevc {
            ProfileLevel::HevcMainAuto
        } else {
            ProfileLevel::H264(H264Profile::High, H264Level::L4_0)
        };
        encoder.configure_codec(hevc, 30, profile);
        encoder.configure_colour(colour);
        lock(&sink.frames).clear();
        encoder.push_video_frame(&desktop(64, 48, 0, 0), 0, false);
        encoder.wait_idle();
        let stats = encoder.stats();
        let key = lock(&sink.frames).first().is_some_and(|f| f.1);
        (stats.encoder_label, stats.colour, key)
    }

    #[test]
    fn a_session_opens_on_the_backend_that_honours_codec_and_colour() {
        use duo::*;
        use ColourFormat::{Chroma444, FullRange, Standard};
        // NVENC without HEVC, VA-API with HEVC 4:4:4.
        fn kinds() -> Vec<BackendKind> {
            vec![NV_H264, VA_HEVC444, SOFT]
        }
        fn capable() -> Vec<&'static str> {
            probe_chroma444(kinds())
        }
        assert_eq!(capable(), ["va-hevc444"]);
        let sink = recorder();
        let encoder = VideoEncoder::with_backends(Some(sink.clone()), kinds, capable);
        let on = |hevc, colour| {
            let (name, got, key) = encode_on(&encoder, &sink, hevc, colour);
            assert!(key, "{name}: the first frame of a session is a key frame");
            (name, got)
        };
        assert_eq!(on(true, Chroma444), ("va-hevc444".into(), Chroma444));
        assert_eq!(on(true, Standard), ("va-hevc444".into(), Standard));
        // H.264 keeps the usual order, whatever the colour.
        assert_eq!(on(false, Standard), ("nv-h264".into(), Standard));
        assert_eq!(on(false, FullRange), ("nv-h264".into(), FullRange));
        encoder.close();

        // NVENC with HEVC 4:2:0 only, VA-API with HEVC 4:4:4: only 4:4:4 moves to VA-API.
        fn kinds2() -> Vec<BackendKind> {
            vec![NV_HEVC420, VA_HEVC444, SOFT]
        }
        fn capable2() -> Vec<&'static str> {
            probe_chroma444(kinds2())
        }
        assert_eq!(capable2(), ["va-hevc444"]);
        let sink = recorder();
        let encoder = VideoEncoder::with_backends(Some(sink.clone()), kinds2, capable2);
        let on = |hevc, colour| {
            let (name, got, _) = encode_on(&encoder, &sink, hevc, colour);
            (name, got)
        };
        assert_eq!(on(true, Chroma444), ("va-hevc444".into(), Chroma444));
        assert_eq!(on(true, FullRange), ("nv-hevc420".into(), FullRange));
        assert_eq!(on(true, Standard), ("nv-hevc420".into(), Standard));
        assert_eq!(on(false, Standard), ("nv-hevc420".into(), Standard));
        encoder.close();

        // Both GPUs encode 4:4:4: the usual order.
        fn kinds3() -> Vec<BackendKind> {
            vec![VA_HEVC444, NV_HEVC420]
        }
        let sink = recorder();
        let encoder = VideoEncoder::with_backends(Some(sink.clone()), kinds3, || {
            vec!["va-hevc444", "nv-hevc420"]
        });
        assert_eq!(encode_on(&encoder, &sink, true, Chroma444).0, "va-hevc444");
        encoder.close();
    }

    #[test]
    fn without_a_capable_backend_the_order_holds_and_4_4_4_downgrades() {
        use duo::*;
        fn kinds() -> Vec<BackendKind> {
            vec![NV_HEVC420, VA_HEVC420, SOFT]
        }
        fn capable() -> Vec<&'static str> {
            probe_chroma444(kinds())
        }
        assert!(capable().is_empty());
        let sink = recorder();
        let encoder = VideoEncoder::with_backends(Some(sink.clone()), kinds, capable);
        let (name, colour, key) = encode_on(&encoder, &sink, true, ColourFormat::Chroma444);
        assert_eq!(
            (name.as_str(), colour, key),
            ("nv-hevc420", ColourFormat::Standard, true)
        );
        assert_eq!(
            encoder.stats().stream_format,
            Some(ColourFormat::Standard.stream_format())
        );
        encoder.close();
        // No GPU encodes HEVC: nothing opens and the viewer is told to renegotiate.
        fn h264() -> Vec<BackendKind> {
            vec![NV_H264, SOFT]
        }
        let sink = recorder();
        let encoder = VideoEncoder::with_backends(Some(sink.clone()), h264, Vec::new);
        encode_on(&encoder, &sink, true, ColourFormat::Chroma444);
        assert!(lock(&sink.frames).is_empty());
        let reason = encoder.failure().expect("failure");
        assert!(
            reason.contains("nv-h264") && reason.contains("soft") && reason.contains("H.264"),
            "{reason}"
        );
        encoder.close();
    }

    #[test]
    fn a_failed_capable_backend_falls_through_to_the_next() {
        use duo::*;
        // The 4:4:4 backend does not open for the session: the next one does, in 4:2:0.
        fn kinds() -> Vec<BackendKind> {
            vec![NV_HEVC420, VA_OPEN_FAILS]
        }
        fn capable() -> Vec<&'static str> {
            probe_chroma444(kinds())
        }
        assert_eq!(capable(), ["va-open-fails"]);
        let sink = recorder();
        let encoder = VideoEncoder::with_backends(Some(sink.clone()), kinds, capable);
        let (name, colour, key) = encode_on(&encoder, &sink, true, ColourFormat::Chroma444);
        assert_eq!(
            (name.as_str(), colour, key),
            ("nv-hevc420", ColourFormat::Standard, true)
        );
        encoder.close();

        // The 4:4:4 backend opens and then fails: it is left for the rest of the encoder's
        // life and the frame is encoded, as a key frame, by the next one.
        fn kinds2() -> Vec<BackendKind> {
            vec![NV_H264, VA_ENCODE_FAILS, VA_HEVC420]
        }
        fn capable2() -> Vec<&'static str> {
            probe_chroma444(kinds2())
        }
        assert_eq!(capable2(), ["va-encode-fails"]);
        let sink = recorder();
        let encoder = VideoEncoder::with_backends(Some(sink.clone()), kinds2, capable2);
        let (name, colour, key) = encode_on(&encoder, &sink, true, ColourFormat::Chroma444);
        assert_eq!(
            (name.as_str(), colour, key),
            ("va-hevc420", ColourFormat::Standard, true)
        );
        assert_eq!(*lock(&encoder.shared().excluded), ["va-encode-fails"]);
        assert_eq!(lock(&sink.frames).len(), 1);
        encoder.close();
    }

    /// The real NVENC and VA-API backends against their stand-in drivers, side by side: the
    /// libraries and devices each kind uses while the test runs.
    mod stand_ins {
        use super::super::super::backend::BackendKind;
        use super::super::super::nvenc::{probe_with, NvEncoder, NvLibNames};
        use super::super::super::vaapi::{probe_system, VaEncoder, VaSystem};
        use super::*;

        pub(super) static NV: Mutex<Option<NvLibNames>> = Mutex::new(None);
        pub(super) static VA: Mutex<Option<VaSystem>> = Mutex::new(None);

        fn nv() -> NvLibNames {
            lock(&NV).clone().expect("stand-in NVENC")
        }

        fn va() -> VaSystem {
            lock(&VA).clone().expect("stand-in VA-API")
        }

        pub(super) fn kinds() -> Vec<BackendKind> {
            vec![
                BackendKind {
                    name: "NVENC",
                    probe: || probe_with(&nv()),
                    open: |p| {
                        let encoder = NvEncoder::open(&nv(), p)?;
                        Ok(Box::new(encoder) as Box<dyn EncoderBackend>)
                    },
                },
                BackendKind {
                    name: "VA-API",
                    probe: || probe_system(&va()),
                    open: |p| {
                        let encoder = VaEncoder::open(&va(), p)?;
                        Ok(Box::new(encoder) as Box<dyn EncoderBackend>)
                    },
                },
            ]
        }

        pub(super) fn capable() -> Vec<&'static str> {
            probe_chroma444(kinds())
        }
    }

    #[test]
    fn stand_in_gpus_pick_the_one_that_encodes_hevc_4_4_4() {
        use super::super::nvenc_fake::FakeNv;
        use super::super::vaapi_fake::FakeVa;
        let (_nv_guard, nv) = FakeNv::get();
        let (_va_guard, va) = FakeVa::get();
        *lock(&stand_ins::NV) = Some(nv.names());
        *lock(&stand_ins::VA) = Some(va.system(1));
        // Sessions close on the encoder thread after `close`: wait for them before the stand-ins
        // are reset.
        let closed = |encoder: VideoEncoder| {
            encoder.close();
            let deadline = Instant::now() + Duration::from_secs(5);
            while (nv.live(), va.live()) != (0, 0) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            assert_eq!((nv.live(), va.live()), (0, 0));
        };
        // VA-API lists H.264, HEVC Main and HEVC Main 4:4:4 10.
        va.reset("profiles=7,17,27");
        // An NVIDIA GPU without HEVC: HEVC of any kind goes to VA-API.
        nv.reset("hevc=0");
        assert_eq!(stand_ins::capable(), ["VA-API"]);
        let sink = recorder();
        let encoder =
            VideoEncoder::with_backends(Some(sink.clone()), stand_ins::kinds, stand_ins::capable);
        let (name, colour, key) = encode_on(&encoder, &sink, true, ColourFormat::Chroma444);
        assert!(name.starts_with("VA-API") && key, "{name}");
        assert_eq!(colour, ColourFormat::Chroma444);
        let (name, _, _) = encode_on(&encoder, &sink, false, ColourFormat::Standard);
        assert!(name.starts_with("NVENC"), "{name}");
        closed(encoder);
        // An NVIDIA GPU with HEVC 4:2:0 only: 4:4:4 goes to VA-API, the rest stays on NVENC.
        nv.reset("yuv444=0");
        assert_eq!(stand_ins::capable(), ["VA-API"]);
        let sink = recorder();
        let encoder =
            VideoEncoder::with_backends(Some(sink.clone()), stand_ins::kinds, stand_ins::capable);
        let (name, colour, _) = encode_on(&encoder, &sink, true, ColourFormat::Chroma444);
        assert!(name.starts_with("VA-API"), "{name}");
        assert_eq!(colour, ColourFormat::Chroma444);
        let (name, colour, _) = encode_on(&encoder, &sink, true, ColourFormat::Standard);
        assert!(name.starts_with("NVENC"), "{name}");
        assert_eq!(colour, ColourFormat::Standard);
        closed(encoder);
        // Neither encodes 4:4:4: NVENC, first in order, encodes 4:2:0.
        va.reset("profiles=7,17");
        assert!(stand_ins::capable().is_empty());
        let sink = recorder();
        let encoder =
            VideoEncoder::with_backends(Some(sink.clone()), stand_ins::kinds, stand_ins::capable);
        let (name, colour, _) = encode_on(&encoder, &sink, true, ColourFormat::Chroma444);
        assert!(name.starts_with("NVENC"), "{name}");
        assert_eq!(colour, ColourFormat::Standard);
        closed(encoder);
        assert_eq!(nv.errors(), "");
        assert_eq!(va.errors(), "");
    }

    #[test]
    fn tuning_priority_qp_and_colour_reach_the_backend() {
        let _serial = lock(&rec::SERIAL);
        lock(&rec::CALLS).clear();
        let sink = recorder();
        let encoder = VideoEncoder::with_backends(Some(sink.clone()), rec::backends, Vec::new);
        encoder.configure_bitrate(25_000_000, None, 4_000_000);
        encoder.configure_codec(
            false,
            30,
            ProfileLevel::H264(H264Profile::High, H264Level::L4_0),
        );
        encoder.configure_colour(ColourFormat::FullRange);
        let frame = desktop(64, 48, 0, 0);
        let mut ts = 0;
        let mut push = |key: bool| {
            encoder.push_video_frame(&frame, ts, key);
            encoder.wait_idle();
            ts += 33_333_333;
            std::mem::take(&mut *lock(&rec::CALLS))
        };
        // Opened with 90% of the target for live frames and the text QP cap. The key frame is
        // paced: a low expected rate and the full target.
        assert_eq!(
            push(true),
            [
                "open bps=3600000 fps=30 max_qp=Some(44) full=true",
                "fps 12",
                "bitrate 4000000",
                "encode idr=true",
            ]
        );
        // Live frames: back to the full rate and 90% of the target.
        assert_eq!(
            push(false),
            ["fps 30", "bitrate 3600000", "encode idr=false"]
        );
        assert_eq!(push(false), ["encode idr=false"]);
        let stats = encoder.stats();
        assert_eq!(stats.last_qp, Some(26));
        assert_eq!(stats.qp_mean_256, Some(26 * 256));
        assert_eq!(stats.colour, ColourFormat::FullRange);
        assert_eq!(
            stats.stream_format,
            Some(ColourFormat::FullRange.stream_format())
        );
        // Motion lifts the cap, text puts it back; neither costs a key frame.
        encoder.set_content_priority(ContentPriority::Motion);
        assert_eq!(push(false), ["max_qp None", "encode idr=false"]);
        assert_eq!(push(false), ["encode idr=false"]);
        encoder.set_content_priority(ContentPriority::Text);
        assert_eq!(push(false), ["max_qp Some(44)", "encode idr=false"]);
        // A key frame sent again after the encoder dropped one is never capped.
        encoder.shared().intra_after_skip();
        let retry = push(false);
        assert_eq!(&retry[..2], ["max_qp None", "fps 12"], "{retry:?}");
        assert_eq!(retry.last().unwrap(), "encode idr=true");
        // The standard format reopens the backend.
        encoder.configure_colour(ColourFormat::Standard);
        let reopened = push(false);
        assert!(
            reopened[0].starts_with("open") && reopened[0].ends_with("full=false"),
            "{reopened:?}"
        );
        assert_eq!(encoder.stats().colour, ColourFormat::Standard);
        assert_eq!(lock(&sink.frames).len(), 8);
        encoder.close();
    }

    #[test]
    fn gpu_pictures_reach_a_memory_backend_read_back_or_not_at_all() {
        use super::super::dmabuf::{DmaBufFrame, Plane, Route, DRM_FORMAT_XRGB8888};
        use std::os::fd::{FromRawFd, OwnedFd};
        let gpu = |modifier: u64, route: &Arc<Route>| {
            // SAFETY: memfd_create with a valid name; checked below.
            let fd = unsafe { libc::memfd_create(c"gpu-picture".as_ptr(), libc::MFD_CLOEXEC) };
            assert!(fd >= 0);
            // SAFETY: a new descriptor owned by nothing else.
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            // SAFETY: sizes our own memfd.
            assert_eq!(unsafe { libc::ftruncate(fd.as_raw_fd(), 128 * 96 * 4) }, 0);
            PixelBuffer::from_dmabuf(Arc::new(DmaBufFrame {
                width: 128,
                height: 96,
                fourcc: DRM_FORMAT_XRGB8888,
                modifier,
                planes: vec![Plane {
                    fd,
                    offset: 0,
                    pitch: 128 * 4,
                }],
                device: None,
                route: Arc::clone(route),
                hold: None,
            }))
            .sized(64, 48)
        };
        use std::os::fd::AsRawFd;
        let _serial = lock(&rec::SERIAL);
        lock(&rec::CALLS).clear();
        let encoder = VideoEncoder::with_backends(Some(recorder()), rec::backends, Vec::new);
        encoder.configure_bitrate(25_000_000, None, 4_000_000);
        encoder.configure_codec(
            false,
            30,
            ProfileLevel::H264(H264Profile::High, H264Level::L4_0),
        );
        let mut push = |frame: &PixelBuffer, key: bool| {
            encoder.push_video_frame(frame, 0, key);
            encoder.wait_idle();
            std::mem::take(&mut *lock(&rec::CALLS))
                .into_iter()
                .filter(|c| !c.starts_with("fps") && !c.starts_with("bitrate"))
                .collect::<Vec<_>>()
        };
        // A linear buffer is read back and scaled to the size asked; its stream goes back to
        // memory.
        let route = Route::new();
        let calls = push(&gpu(0, &route), true);
        assert_eq!(calls.last().map(String::as_str), Some("encode idr=true"));
        assert!(!calls.iter().any(|c| c.contains("picture")), "{calls:?}");
        assert!(route.refused());
        // A tiled buffer cannot be read: nothing is encoded, and the next picture is a key
        // frame.
        let route = Route::new();
        assert_eq!(
            push(&gpu(0x0100_0000_0000_0002, &route), false),
            Vec::<String>::new()
        );
        assert!(route.refused());
        assert_eq!(push(&desktop(64, 48, 0, 0), false), ["encode idr=true"]);
        encoder.close();
    }

    #[test]
    fn frame_qp_reads_parameter_sets_once_and_every_slice() {
        use super::super::gpu::AvcProfile;
        use super::super::vaapi_headers::{avc_parameter_sets, avc_slice_header, AvcStream};
        let stream = AvcStream {
            profile: AvcProfile::Main,
            level_idc: 31,
            width: 1280,
            height: 720,
            coded_width: 1280,
            coded_height: 720,
            fps: 30,
            full_range: false,
        };
        let mut reader = SliceQpReader::new();
        let p_slice = avc_slice_header(&stream, false, 1, 0, 2).0;
        // No parameter sets yet: nothing to read against.
        assert_eq!(frame_qp(&mut reader, false, &p_slice), None);
        let mut key = avc_parameter_sets(&stream);
        key.extend(avc_slice_header(&stream, true, 0, 0, 0).0);
        assert_eq!(frame_qp(&mut reader, false, &key), Some(26));
        assert_eq!(frame_qp(&mut reader, false, &p_slice), Some(26));
        assert_eq!(frame_qp(&mut reader, false, &[0, 0, 1, 0x09, 0xf0]), None);
    }

    #[test]
    fn qp_caps_and_live_shares() {
        assert_eq!(max_qp(UNCAPPED_QP), None);
        assert_eq!(max_qp(44), Some(44));
        assert_eq!(max_qp(0), Some(1));
        let tuning = EncoderTuning::default();
        assert_eq!(tuning.live_share_percent, 90);
        let share = tuning.live_share_percent;
        assert_eq!(
            live_bps(4_000_000, false, false, false, 0, 0, share),
            3_600_000
        );
        // Pinned rates and key frames while settling pass through; the floor holds.
        assert_eq!(
            live_bps(4_000_000, true, false, false, 0, 0, share),
            4_000_000
        );
        assert_eq!(
            live_bps(4_000_000, false, true, true, 0, 0, share),
            4_000_000
        );
        assert_eq!(
            live_bps(100_000, false, false, false, 0, 0, share),
            policy::MIN_BITRATE_BPS as u32
        );
    }

    #[test]
    fn a_hung_backend_is_left_for_the_next_with_a_key_frame() {
        use std::sync::atomic::Ordering;
        let sink = recorder();
        let encoder = VideoEncoder::with_backends(Some(sink.clone()), hang::backends, Vec::new);
        let frame = desktop(64, 48, 0, 0);
        encoder.push_video_frame(&frame, 0, false);
        // The first frame is stuck in the blocking backend.
        thread::sleep(HUNG_AFTER + Duration::from_millis(300));
        assert!(lock(&sink.frames).is_empty());
        assert_eq!(encoder.stats().encoder_label, "blocking");
        // The next frame finds the worker hung: a new worker opens the next backend and
        // starts with a key frame, without waiting for the stuck call.
        encoder.push_video_frame(&frame, 33_000_000, false);
        encoder.wait_idle();
        encoder.push_video_frame(&frame, 66_000_000, false);
        encoder.wait_idle();
        {
            let frames = lock(&sink.frames);
            assert_eq!(frames.len(), 2, "{frames:?}");
            assert!(
                frames[0].1,
                "the first frame after the switch is a key frame"
            );
            assert!(!frames[1].1);
        }
        assert_eq!(hang::STEADY_KEYS.load(Ordering::SeqCst), 1);
        assert_eq!(encoder.stats().encoder_label, "steady");
        // The stuck call returns at last: its output is thrown away.
        hang::RELEASE.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !hang::BLOCKED_RETURNED.load(Ordering::SeqCst) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(hang::BLOCKED_RETURNED.load(Ordering::SeqCst));
        thread::sleep(Duration::from_millis(100));
        let frames = lock(&sink.frames);
        assert_eq!(frames.len(), 2);
        assert!(frames.iter().all(|f| !f.0.contains(&0xbb)));
        drop(frames);
        encoder.close();
    }

    #[test]
    fn annexb_split_moves_parameter_sets_out() {
        let au = [
            0, 0, 0, 1, 0x09, 0xf0, // AUD
            0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, // SPS
            0, 0, 1, 0x68, 0xee, 0x3c, 0x80, // PPS
            0, 0, 0, 1, 0x65, 0x88, 0x84, 0x00, 0x00, // IDR with trailing zeros
            0, 0, 0, 1, 0x65, 0x11,
        ];
        let mut out = Packetized::default();
        split_access_unit(&au, false, &mut out);
        assert_eq!(out.sps, [0x67, 0x64, 0x00, 0x28]);
        assert_eq!(out.pps, [0x68, 0xee, 0x3c, 0x80]);
        assert!(out.has_idr);
        assert_eq!(
            out.avcc,
            [0, 0, 0, 3, 0x65, 0x88, 0x84, 0, 0, 0, 2, 0x65, 0x11]
        );
        let p_frame = [0, 0, 0, 1, 0x41, 0x9a, 0x01];
        split_access_unit(&p_frame, false, &mut out);
        assert!(!out.has_idr && out.sps.is_empty());
        assert_eq!(out.avcc, [0, 0, 0, 3, 0x41, 0x9a, 0x01]);
        let hevc = [
            0, 0, 1, 0x40, 0x01, 0xaa, 0, 0, 1, 0x42, 0x01, 0xbb, 0, 0, 1, 0x44, 0x01, 0xcc, 0, 0,
            1, 0x26, 0x01, 0xdd,
        ];
        split_access_unit(&hevc, true, &mut out);
        assert_eq!((out.vps.len(), out.sps.len(), out.pps.len()), (3, 3, 3));
        assert!(out.has_idr);
        assert_eq!(out.avcc, [0, 0, 0, 3, 0x26, 0x01, 0xdd]);
    }

    #[test]
    fn conversion_is_bt709_limited_range() {
        let mut px = Vec::new();
        for (b, g, r) in [(255u8, 255u8, 255u8), (0, 0, 0), (0, 0, 255), (0, 255, 0)] {
            px.extend_from_slice(&[b, g, r, 0, b, g, r, 0]);
        }
        // 2x4 picture: white, black, red, green rows.
        let frame = PixelBuffer::from_bgrx(2, 4, 8, Arc::new(px));
        let mut pic = I420::default();
        pic.convert_from(&frame, false);
        assert_eq!(pic.y, [235, 235, 16, 16, 63, 63, 173, 173]);
        // White/black block: neutral chroma. Red/green block: average of the two.
        assert_eq!((pic.u[0], pic.v[0]), (128, 128));
        let red = (102i32, 240i32);
        let green = (42i32, 26i32);
        assert!((i32::from(pic.u[1]) - (red.0 + green.0) / 2).abs() <= 2);
        assert!((i32::from(pic.v[1]) - (red.1 + green.1) / 2).abs() <= 2);
    }

    #[test]
    fn conversion_is_bt709_full_range() {
        let mut px = Vec::new();
        for (b, g, r) in [(255u8, 255u8, 255u8), (0, 0, 0), (0, 0, 255), (0, 255, 0)] {
            px.extend_from_slice(&[b, g, r, 0, b, g, r, 0]);
        }
        // 2x4 picture: white, black, red, green rows.
        let frame = PixelBuffer::from_bgrx(2, 4, 8, Arc::new(px));
        let mut pic = I420::default();
        pic.convert_from(&frame, true);
        assert_eq!(pic.y, [255, 255, 0, 0, 54, 54, 182, 182]);
        assert_eq!((pic.u[0], pic.v[0]), (128, 128));
        let red = (99i32, 255i32);
        let green = (30i32, 12i32);
        assert!((i32::from(pic.u[1]) - (red.0 + green.0) / 2).abs() <= 2);
        assert!((i32::from(pic.v[1]) - (red.1 + green.1) / 2).abs() <= 2);
        // The threaded path matches the per-pixel formula.
        let big = desktop(1921, 1081, 3, 1);
        let mut threaded = I420::default();
        threaded.convert_from(&big, true);
        for (i, y) in threaded.y.iter().enumerate().step_by(97) {
            let (x, row) = ((i % 1922).min(1920), (i / 1922).min(1080));
            let o = row * big.stride() + x * 4;
            let p = &big.bytes()[o..o + 3];
            assert_eq!(*y, super::super::backend::luma_full(p[0], p[1], p[2]));
        }
    }

    #[test]
    fn odd_sizes_repeat_the_last_column_and_row() {
        let frame = desktop(7, 5, 0, 0);
        let mut pic = I420::default();
        pic.convert_from(&frame, false);
        assert_eq!((pic.width, pic.height), (8, 6));
        for y in 0..6 {
            assert_eq!(pic.y[y * 8 + 7], pic.y[y * 8 + 6]);
        }
        assert_eq!(pic.y[5 * 8..6 * 8], pic.y[4 * 8..5 * 8]);
        // The threaded path (large pictures) matches the per-pixel formula everywhere.
        let big = desktop(1921, 1081, 3, 1);
        let mut threaded = I420::default();
        threaded.convert_from(&big, false);
        for (i, y) in threaded.y.iter().enumerate().step_by(97) {
            let (x, row) = ((i % 1922).min(1920), (i / 1922).min(1080));
            let o = row * big.stride() + x * 4;
            let p = &big.bytes()[o..o + 3];
            assert_eq!(
                *y,
                super::super::backend::luma(p[0], p[1], p[2]),
                "at {x},{row}"
            );
        }
        assert_eq!((threaded.width, threaded.height), (1922, 1082));
    }

    #[test]
    fn missing_library_reason_names_packages() {
        let text = super::super::openh264::MISSING;
        for needle in ["libopenh264-7", "Fedora", "Arch"] {
            assert!(text.contains(needle), "{needle}");
        }
    }

    #[test]
    fn codecs_follow_the_backends() {
        let codecs = supported_codecs();
        match super::super::openh264::version() {
            Ok(_) => {
                assert!(codecs.contains(&"H264".to_string()));
                assert!(encoder_unavailable_reason().is_none());
            }
            Err(_) => {
                assert!(codecs.is_empty());
                assert!(encoder_unavailable_reason().is_some());
            }
        }
        // No GPU backend is wired in yet: HEVC is never offered.
        assert!(!codecs.contains(&"H265".to_string()));
        assert!(!hardware_hevc_supported());
    }

    #[test]
    fn hevc_without_gpu_reports_a_failure() {
        let sink = recorder();
        let encoder = VideoEncoder::new(Some(sink.clone()), true);
        let failed = Arc::new(Mutex::new(0));
        let f = failed.clone();
        encoder.set_on_encoder_failure(Some(Arc::new(move || *lock(&f) += 1)));
        encoder.configure_codec(true, 30, ProfileLevel::HevcMainAuto);
        encoder.push_video_frame(&desktop(64, 64, 0, 0), 1, true);
        encoder.wait_idle();
        assert_eq!(*lock(&failed), 1);
        let reason = encoder.failure().expect("failure");
        assert!(
            reason.contains("HEVC") && reason.contains("H.264"),
            "{reason}"
        );
        assert!(lock(&sink.frames).is_empty());
    }

    #[test]
    #[ignore]
    fn encodes_requested_key_frames_and_follows_size_changes() {
        let sink = recorder();
        let encoder = VideoEncoder::new(Some(sink.clone()), true);
        encoder.configure_bitrate(25_000_000, None, 6_000_000);
        encoder.configure_codec(
            false,
            30,
            ProfileLevel::H264(H264Profile::Baseline, H264Level::L4_0),
        );
        let mut ts = 1_000_000_000i64;
        for i in 0..90 {
            // Size change at 60: 1280x720 to an odd 1365x767.
            let (w, h) = if i < 60 { (1280, 720) } else { (1365, 767) };
            if i == 30 {
                encoder.arm_key_frame();
            }
            encoder.push_video_frame(&desktop(w, h, i * 2, i), ts, i == 45);
            encoder.wait_idle();
            ts += 33_333_333;
        }
        let frames = lock(&sink.frames).clone();
        assert_eq!(frames.len(), 90, "every frame encoded");
        let keys: Vec<usize> = frames
            .iter()
            .enumerate()
            .filter(|(_, f)| f.1)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(keys, [0, 30, 45, 60], "key frames only where asked");
        // Timestamps are the 90 kHz form of the pushed presentation times.
        assert_eq!(frames[0].2, rtp_timestamp_90khz(1_000_000_000));
        // 33_333_333 ns is 2999.99 ticks: the 90 kHz clock is truncated, as on macOS.
        assert!((2_999..=3_000).contains(&frames[1].2.wrapping_sub(frames[0].2)));
        let stats = encoder.encoder_snapshot();
        assert_eq!((stats.width, stats.height), (1365, 767));
        assert!(stats.name.starts_with("openh264"), "{}", stats.name);
        if let Some(dir) = out_dir() {
            let stream: Vec<u8> = frames.iter().flat_map(|f| f.0.clone()).collect();
            std::fs::write(dir.join("keys_and_resize.h264"), stream).expect("write");
        }
    }

    #[test]
    #[ignore]
    fn exports_quality_stream() {
        let Some(dir) = out_dir() else {
            return;
        };
        let (w, h) = (1920, 1080);
        let sink = recorder();
        let encoder = VideoEncoder::new(Some(sink.clone()), true);
        encoder.configure_bitrate(25_000_000, None, 8_000_000);
        encoder.configure_codec(
            false,
            30,
            ProfileLevel::H264(H264Profile::High, H264Level::L4_2),
        );
        let source = desktop(w, h, 0, 0);
        let mut ts = 0i64;
        for i in 0..30 {
            encoder.push_video_frame(&source, ts, i == 0);
            encoder.wait_idle();
            ts += 33_333_333;
        }
        let stream: Vec<u8> = lock(&sink.frames)
            .iter()
            .flat_map(|f| f.0.clone())
            .collect();
        std::fs::write(dir.join("quality_1080p.h264"), stream).expect("write");
        let mut raw = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            raw.extend_from_slice(
                &source.bytes()[y * source.stride()..y * source.stride() + w * 4],
            );
        }
        std::fs::write(dir.join("quality_1080p.bgr0"), raw).expect("write");
    }

    #[test]
    #[ignore]
    fn bitrate_follows_a_live_change() {
        let (w, h) = (1920, 1080);
        let sink = recorder();
        let encoder = VideoEncoder::new(Some(sink.clone()), true);
        encoder.configure_bitrate(25_000_000, None, 5_000_000);
        encoder.configure_codec(
            false,
            30,
            ProfileLevel::H264(H264Profile::High, H264Level::L4_2),
        );
        let fps = 30;
        let seconds = 6;
        let mut ts = 0i64;
        for i in 0..fps * seconds * 2 {
            if i == fps * seconds {
                encoder.enqueue_target_bitrate(2_000_000);
            }
            // Odd scroll: scrolling text plus a playing video, enough to use the whole budget.
            encoder.push_video_frame(&desktop(w, h, i * 2 + 1, i), ts, i == 0);
            encoder.wait_idle();
            ts += 1_000_000_000 / fps as i64;
        }
        let frames = lock(&sink.frames).clone();
        let bits = |range: std::ops::Range<usize>| -> f64 {
            let n = range.len() as f64;
            frames[range]
                .iter()
                .map(|f| f.0.len() as f64 * 8.0)
                .sum::<f64>()
                * fps as f64
                / n
        };
        let n = frames.len();
        let per_second: Vec<String> = (0..n / fps)
            .map(|s| format!("{:.2}", bits(s * fps..(s + 1) * fps) / 1e6))
            .collect();
        eprintln!("Mbit/s per second: {}", per_second.join(" "));
        // Skip the opening key frame and the first second after the change (rate control
        // settles); the encoder is asked for 90% of the target, as on macOS.
        let before = bits(fps..n / 2);
        let after = bits(n / 2 + fps..n);
        let keys = frames.iter().filter(|f| f.1).count();
        eprintln!(
            "frames {n}, before {:.2} Mbit/s (target 5, encoder 4.5), after {:.2} Mbit/s (target 2, encoder 1.8), key frames {keys}",
            before / 1e6,
            after / 1e6
        );
        assert_eq!(keys, 1, "no IDR at the bitrate change");
        assert!((3.0e6..=5.5e6).contains(&before), "{before}");
        assert!((1.2e6..=2.4e6).contains(&after), "{after}");
        if let Some(dir) = out_dir() {
            let stream: Vec<u8> = frames.iter().flat_map(|f| f.0.clone()).collect();
            std::fs::write(dir.join("bitrate_change.h264"), stream).expect("write");
        }
    }

    #[test]
    #[ignore]
    fn measures_convert_and_encode_time() {
        use super::super::backend::OpenParams;
        for (w, h) in [(1920u32, 1080u32), (2560, 1440)] {
            for scrolling in [false, true] {
                let params = OpenParams {
                    width: w,
                    height: h,
                    codec: Codec::H264,
                    fps: 60,
                    bitrate_bps: 8_000_000,
                    profile: ProfileLevel::H264(H264Profile::High, H264Level::L5_1),
                    full_range: false,
                    chroma444: false,
                    max_qp: None,
                };
                let mut backend = (super::super::openh264::KIND.open)(&params).expect("open");
                let frames: Vec<PixelBuffer> = (0..8)
                    .map(|i| desktop(w as usize, h as usize, if scrolling { i * 6 } else { 0 }, i))
                    .collect();
                let mut out = EncodedUnit::default();
                let mut pic = I420::default();
                let n = 120;
                let mut convert = Duration::ZERO;
                let start = Instant::now();
                for i in 0..n {
                    let frame = &frames[i % frames.len()];
                    let c = Instant::now();
                    pic.convert_from(frame, false);
                    convert += c.elapsed();
                    out.data.clear();
                    backend.encode(frame, i == 0, &mut out).expect("encode");
                }
                let total = start.elapsed();
                // `encode` converts too; the separate conversion above is only for its share.
                let per_frame = (total - convert).as_secs_f64() * 1000.0 / n as f64;
                let conv = convert.as_secs_f64() * 1000.0 / n as f64;
                eprintln!(
                    "{w}x{h} {}: convert+encode {per_frame:.2} ms/frame (of which convert {conv:.2} ms)",
                    if scrolling { "scrolling text" } else { "static desktop" }
                );
            }
        }
    }
}
