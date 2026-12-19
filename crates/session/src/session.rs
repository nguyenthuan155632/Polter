//! One WebRTC viewer session: offer negotiation and audio renegotiation, engine callbacks,
//! data-channel routing, key-frame request throttling, the RTT cache, connected/disconnected
//! tracking with a liveness watchdog, stats, stream updates and close.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use polter_audio::AudioPipeline;
use polter_http::TransferPacer;
use polter_media::clock::uptime_ns;
use polter_media::{
    grant_colour, hardware_hevc_supported, resolve_h264_profile_and_limits, resolve_hevc_limits,
    Callback, CaptureLimits, ColourFormat, ContentPriority, DataCallback, LabelCallback,
    MediaError, MediaTransportAnswerResult, MediaTransportOfferOptions, MediaTransportSession,
    MediaTransportSessionSnapshot, PixelBuffer, ProfileLevel, StatsMap, Value, VideoEncoder,
};
use polter_rtc::{CodecChoice, Session, SessionCallbacks, SessionConfig};

use crate::events::EventThread;
use crate::sinks::{RtcAudioSink, RtcVideoSink};

/// Most bytes of data-channel events waiting for delivery; later ones are dropped.
pub const INBOX_BYTE_LIMIT: usize = 4 * 1024 * 1024;
/// Most data-channel events waiting for delivery; later ones are dropped.
pub const INBOX_ITEM_LIMIT: usize = 256;
/// Period of the liveness watchdog.
pub const WATCHDOG_PERIOD_NS: u64 = 1_000_000_000;
/// Silence after which a connected peer that sent RTCP counts as gone.
pub const SILENCE_LIMIT_NS: u64 = 7_500_000_000;
/// Time the peer has to connect after negotiation.
pub const CONNECT_DEADLINE_NS: u64 = 15_000_000_000;
/// Capacity of the SDP answer buffer (the answer must be shorter).
pub const ANSWER_LIMIT: usize = 16_384;
/// Suffix of the event thread's name (after the CLI name).
pub const EVENT_THREAD_NAME_SUFFIX: &str = ".session-events";

const LOWEST_BPS: u32 = 300_000;
const HIGHEST_BPS: u32 = 25_000_000;
const MTU: u16 = 1200;

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Bitrate in the engine's unsigned 32-bit field.
fn bps_u32(bps: i64) -> u32 {
    u32::try_from(bps.max(0)).unwrap_or(u32::MAX)
}

/// Weak, detachable link from the engine's callbacks back to the session.
struct EventLink {
    session: Mutex<Weak<SessionInner>>,
}

impl EventLink {
    fn session(&self) -> Option<Arc<SessionInner>> {
        lock(&self.session).upgrade()
    }

    fn attach(&self, session: Weak<SessionInner>) {
        *lock(&self.session) = session;
    }

    fn detach(&self) {
        *lock(&self.session) = Weak::new();
    }
}

/// Engine event sink installed in the RTC session.
struct RtcEvents(Arc<EventLink>);

impl SessionCallbacks for RtcEvents {
    fn on_link_up(&self) {
        let Some(session) = self.0.session() else {
            return;
        };
        session
            .events
            .post(Box::new(|s: &SessionInner| s.handle_connected()));
    }

    fn on_link_down(&self) {
        let Some(session) = self.0.session() else {
            return;
        };
        session
            .events
            .post(Box::new(|s: &SessionInner| s.handle_disconnected()));
    }

    fn on_intra_wanted(&self) {
        let Some(session) = self.0.session() else {
            return;
        };
        session.handle_keyframe_request();
    }

    fn on_rate_target(&self, bitrate_bps: u32) {
        let Some(session) = self.0.session() else {
            return;
        };
        session.refresh_rtt_hint();
        session.forward_rate_target(i64::from(bitrate_bps));
    }

    fn on_channel_opened(&self, label: &str) {
        let Some(session) = self.0.session() else {
            return;
        };
        let label_size = label.len();
        if !session.inbox_reserve(label_size) {
            eprintln!(
                "Dropping inbound DataChannel open ({label_size} bytes): pending delivery ceiling reached"
            );
            return;
        }
        let label = label.to_owned();
        let posted = session.events.post(Box::new(move |s: &SessionInner| {
            s.handle_data_channel_open(&label);
            s.inbox_release(label_size);
        }));
        if !posted {
            session.inbox_release(label_size);
        }
    }

    fn on_channel_data(&self, data: &[u8]) {
        let Some(session) = self.0.session() else {
            return;
        };
        let len = data.len();
        if !session.inbox_reserve(len) {
            eprintln!(
                "Dropping inbound DataChannel message ({len} bytes): pending delivery ceiling reached"
            );
            return;
        }
        let payload = data.to_vec();
        let posted = session.events.post(Box::new(move |s: &SessionInner| {
            s.handle_data_channel_message(&payload);
            s.inbox_release(len);
        }));
        if !posted {
            session.inbox_release(len);
        }
    }
}

/// Liveness watchdog state (one per negotiation).
struct Watchdog {
    armed_ns: u64,
    due_ns: u64,
    rr_seen: u64,
    feedback_seen: u64,
    peer_reported: bool,
}

/// Connection state, changed only under its lock.
struct ControlState {
    closed: bool,
    negotiated: bool,
    link_up_deferred: bool,
    connected: bool,
    answered_hosts: Vec<String>,
    watchdog: Option<Watchdog>,
    /// Colour format granted by the negotiation.
    colour: ColourFormat,
}

#[derive(Default)]
struct EngineCallbacks {
    link_up: Option<Callback>,
    link_down: Option<Callback>,
    channel_opened: Option<LabelCallback>,
    channel_data: Option<DataCallback>,
}

struct IntraGate {
    intra_wanted: Option<Callback>,
    forwarded_at_ns: u64,
    rtt_hint_millis: f64,
}

#[derive(Default)]
struct InboxBudget {
    queued_bytes: usize,
    queued_items: usize,
}

/// Shared state of a session; engine callbacks reach it through a weak link.
pub(crate) struct SessionInner {
    rtc: Mutex<Option<Arc<Session>>>,
    link: Arc<EventLink>,
    encoder: VideoEncoder,
    audio: Arc<AudioPipeline>,
    control: Mutex<ControlState>,
    callbacks: Mutex<EngineCallbacks>,
    intra_gate: Mutex<IntraGate>,
    inbox: Mutex<InboxBudget>,
    heard_at_ns: AtomicU64,
    in_transfer_pacer: AtomicBool,
    pub(crate) events: EventThread,
}

/// A viewer session on the RTC engine; implements the media engine's transport session.
pub struct RtcSession {
    inner: Arc<SessionInner>,
}

impl std::fmt::Debug for RtcSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RtcSession").finish_non_exhaustive()
    }
}

impl RtcSession {
    /// Creates the engine session (server-only DTLS, 300 kbps..25 Mbps, MTU 1200), the video
    /// encoder and the audio pipeline, and starts a transfer-pacer session.
    pub fn new(system_audio: bool, allow_software_encoder: bool) -> Result<RtcSession, MediaError> {
        let link = Arc::new(EventLink {
            session: Mutex::new(Weak::new()),
        });
        let config = SessionConfig {
            callbacks: Box::new(RtcEvents(Arc::clone(&link))),
            highest_bps: HIGHEST_BPS,
            lowest_bps: LOWEST_BPS,
            mtu: MTU,
            tailnet_only: false,
            server_role_only: true,
        };
        let rtc = match Session::create(config) {
            Ok(rtc) => Arc::new(rtc),
            Err(_) => return Err(engine_init_error()),
        };
        let encoder = VideoEncoder::new(
            Some(Arc::new(RtcVideoSink(Arc::clone(&rtc)))),
            allow_software_encoder,
        );
        let audio =
            AudioPipeline::new(system_audio, Some(Box::new(RtcAudioSink(Arc::clone(&rtc)))));
        let inner = Arc::new(SessionInner {
            rtc: Mutex::new(Some(rtc)),
            link: Arc::clone(&link),
            encoder,
            audio,
            control: Mutex::new(ControlState {
                closed: false,
                negotiated: false,
                link_up_deferred: false,
                connected: false,
                answered_hosts: Vec::new(),
                watchdog: None,
                colour: ColourFormat::Standard,
            }),
            callbacks: Mutex::new(EngineCallbacks::default()),
            intra_gate: Mutex::new(IntraGate {
                intra_wanted: None,
                forwarded_at_ns: 0,
                rtt_hint_millis: 0.0,
            }),
            inbox: Mutex::new(InboxBudget::default()),
            heard_at_ns: AtomicU64::new(0),
            in_transfer_pacer: AtomicBool::new(false),
            events: EventThread::new(),
        });
        let thread_name = format!("{}{}", polter_brand::CLI_NAME, EVENT_THREAD_NAME_SUFFIX);
        if inner
            .events
            .start(thread_name, Arc::downgrade(&inner))
            .is_err()
        {
            return Err(engine_init_error());
        }
        link.attach(Arc::downgrade(&inner));
        #[cfg(not(target_os = "macos"))]
        inner.watch_encoder_failure();
        inner.in_transfer_pacer.store(true, Ordering::SeqCst);
        TransferPacer::shared().session_started();
        Ok(RtcSession { inner })
    }

    /// Offers forward error correction for video to the next viewer whose offer carries it;
    /// call before the offer is handled.
    pub fn set_video_fec(&self, enabled: bool) {
        if let Some(rtc) = self.inner.rtc_handle() {
            rtc.set_video_fec(enabled);
        }
    }

    /// Bound local UDP port of the engine session (0 once closed).
    pub fn local_port(&self) -> u16 {
        self.inner.rtc_handle().map_or(0, |rtc| rtc.near_port())
    }
}

fn engine_init_error() -> MediaError {
    MediaError::Message("Failed to initialize RTC engine.".to_string())
}

impl SessionInner {
    /// When no backend can encode the negotiated codec any more (an HEVC GPU encoder failed),
    /// tells the viewer to connect again with H.264.
    #[cfg(not(target_os = "macos"))]
    fn watch_encoder_failure(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        self.encoder.set_on_encoder_failure(Some(Arc::new(move || {
            if let Some(session) = weak.upgrade() {
                let reason = session.encoder.failure().unwrap_or_default();
                eprintln!("Video encoder failed: {reason}");
                session.send_data_channel_text(&encoder_failed_message(&reason));
            }
        })));
    }

    fn rtc_handle(&self) -> Option<Arc<Session>> {
        lock(&self.rtc).clone()
    }

    fn leave_transfer_pacer(&self) {
        if self.in_transfer_pacer.swap(false, Ordering::SeqCst) {
            TransferPacer::shared().session_ended();
        }
    }

    fn note_rtt(&self, round_trip_millis: f64) {
        if round_trip_millis <= 0.0 || round_trip_millis.is_nan() {
            return;
        }
        lock(&self.intra_gate).rtt_hint_millis = round_trip_millis;
    }

    /// RTT refresh from `on_rate_target` on the engine's I/O thread.
    fn refresh_rtt_hint(&self) {
        let round_trip_millis = match lock(&self.rtc).as_ref() {
            Some(rtc) => rtc.get_stats().round_trip_millis,
            None => 0.0,
        };
        self.note_rtt(round_trip_millis);
    }

    fn forward_rate_target(&self, bps: i64) {
        let bps = self.encoder_share(bps);
        if self.encoder.enqueue_target_bitrate(bps) {
            TransferPacer::shared().note_congestion();
        }
    }

    /// The part of the estimate left for the encoder once forward error correction took its
    /// share of the video bytes (all of it without FEC).
    fn encoder_share(&self, bps: i64) -> i64 {
        let share = self
            .rtc_handle()
            .map_or(0.0, |rtc| rtc.video_fec_overhead());
        if share > 0.0 {
            (bps as f64 * (1.0 - share.min(0.5))) as i64
        } else {
            bps
        }
    }

    fn mark_heard(&self) {
        self.heard_at_ns.fetch_max(uptime_ns(), Ordering::SeqCst);
    }

    /// Key-frame request from the engine, throttled to one per 150..400 ms (1.5 x RTT).
    fn handle_keyframe_request(&self) {
        let now = uptime_ns();
        let callback = {
            let mut k = lock(&self.intra_gate);
            let spacing_ns = keyframe_min_interval_ns(k.rtt_hint_millis);
            let last = k.forwarded_at_ns;
            if !(last == 0 || now.wrapping_sub(last) >= spacing_ns) {
                return;
            }
            self.encoder.arm_key_frame();
            k.forwarded_at_ns = now;
            k.intra_wanted.clone()
        };
        if let Some(callback) = callback {
            callback();
        }
    }

    fn handle_connected(&self) {
        let fire = {
            let mut c = lock(&self.control);
            if c.closed {
                return;
            }
            c.connected = true;
            self.mark_heard();
            self.encoder.arm_key_frame();
            if c.negotiated {
                true
            } else {
                c.link_up_deferred = true;
                false
            }
        };
        if fire {
            self.announce_link_up();
        }
    }

    fn announce_link_up(&self) {
        let callback = lock(&self.callbacks).link_up.clone();
        if let Some(callback) = callback {
            callback();
        }
    }

    pub(crate) fn handle_disconnected(&self) {
        {
            let mut c = lock(&self.control);
            if c.closed {
                return;
            }
            c.watchdog = None;
            c.connected = false;
            c.link_up_deferred = false;
        }
        let callback = lock(&self.callbacks).link_down.clone();
        if let Some(callback) = callback {
            callback();
        }
    }

    fn handle_data_channel_open(&self, label: &str) {
        if lock(&self.control).closed {
            return;
        }
        self.mark_heard();
        let callback = lock(&self.callbacks).channel_opened.clone();
        if let Some(callback) = callback {
            callback(label);
        }
    }

    fn handle_data_channel_message(&self, data: &[u8]) {
        if lock(&self.control).closed {
            return;
        }
        self.mark_heard();
        let callback = lock(&self.callbacks).channel_data.clone();
        if let Some(callback) = callback {
            callback(data);
        }
    }

    /// Starts (or restarts) the watchdog; the caller holds the control lock.
    fn arm_watchdog(&self, c: &mut ControlState) {
        let armed_ns = uptime_ns();
        self.mark_heard();
        c.watchdog = Some(Watchdog {
            armed_ns,
            due_ns: armed_ns.saturating_add(WATCHDOG_PERIOD_NS),
            rr_seen: 0,
            feedback_seen: 0,
            peer_reported: false,
        });
        self.events.wake();
    }

    /// Time until the next watchdog check, `None` without a watchdog.
    pub(crate) fn liveness_wait(&self) -> Option<Duration> {
        let c = lock(&self.control);
        let w = c.watchdog.as_ref()?;
        Some(Duration::from_nanos(w.due_ns.saturating_sub(uptime_ns())))
    }

    /// One watchdog check: a handshake that never completes within 15 s, or a peer that sent
    /// RTCP and then stayed silent for 7.5 s, counts as a disconnect.
    pub(crate) fn liveness_tick(&self) {
        let disconnect = {
            let mut guard = lock(&self.control);
            let c = &mut *guard;
            let session_connected = c.connected;
            let closed = c.closed;
            let Some(w) = c.watchdog.as_mut() else {
                return;
            };
            if uptime_ns() < w.due_ns {
                return;
            }
            let rtc = if closed { None } else { self.rtc_handle() };
            let Some(rtc) = rtc else {
                c.watchdog = None;
                return;
            };
            let st = rtc.get_stats();
            let now = uptime_ns();
            w.due_ns = now.saturating_add(WATCHDOG_PERIOD_NS);
            let disconnect = if !st.connected {
                !session_connected && now >= w.armed_ns && now - w.armed_ns >= CONNECT_DEADLINE_NS
            } else {
                let feedback = st
                    .pli_seen
                    .wrapping_add(st.fir_seen)
                    .wrapping_add(st.nack_seen);
                if st.rr_count != w.rr_seen || feedback != w.feedback_seen {
                    if st.rr_count > 0 {
                        w.peer_reported = true;
                    }
                    w.rr_seen = st.rr_count;
                    w.feedback_seen = feedback;
                    self.mark_heard();
                    false
                } else {
                    let heard_at_ns = self.heard_at_ns.load(Ordering::SeqCst);
                    now >= heard_at_ns && w.peer_reported && now - heard_at_ns >= SILENCE_LIMIT_NS
                }
            };
            if disconnect {
                c.watchdog = None;
            }
            disconnect
        };
        if disconnect {
            self.handle_disconnected();
        }
    }

    fn inbox_reserve(&self, bytes: usize) -> bool {
        let mut b = lock(&self.inbox);
        let cost = bytes.max(1);
        if b.queued_items + 1 > INBOX_ITEM_LIMIT || b.queued_bytes + cost > INBOX_BYTE_LIMIT {
            return false;
        }
        b.queued_items += 1;
        b.queued_bytes += cost;
        true
    }

    fn inbox_release(&self, bytes: usize) {
        let mut b = lock(&self.inbox);
        let cost = bytes.max(1);
        b.queued_items = b.queued_items.saturating_sub(1);
        b.queued_bytes = b.queued_bytes.saturating_sub(cost);
    }

    fn negotiate_offer(
        &self,
        options: &MediaTransportOfferOptions,
        apply_limits: &mut dyn FnMut(CaptureLimits) -> Result<(), MediaError>,
    ) -> Result<MediaTransportAnswerResult, MediaError> {
        let (answer_text, limits, sends_audio, colour) = {
            let c = lock(&self.control);
            let rtc = if c.closed { None } else { self.rtc_handle() };
            let Some(rtc) = rtc else {
                return Err(MediaError::SessionClosed);
            };
            if options.host_ips.is_empty() {
                return Err(MediaError::Message(
                    "No host IP available for RTC negotiation.".to_string(),
                ));
            }

            let ceiling_mbps = options.max_bitrate_mbps.unwrap_or(25).clamp(1, 50);
            let ceiling_bps = ceiling_mbps * 1_000_000;
            let pinned_bps = options.fixed_benchmark_bitrate_bps;
            let opening_bps = pinned_bps.unwrap_or(ceiling_bps.min(4_000_000));

            let requested = options
                .codec
                .as_deref()
                .unwrap_or("auto")
                .trim()
                .to_uppercase();
            let preferred = options
                .preferred_codec
                .as_deref()
                .unwrap_or("H264")
                .trim()
                .to_uppercase();
            let hevc = choose_hevc(&requested, &preferred, hardware_hevc_supported);

            rtc.set_preferred_codec(Some(if hevc { "H265" } else { "H264" }));
            rtc.set_tailscale_only(!options.direct);
            match pinned_bps {
                Some(fixed) => rtc.set_bitrate_limits(bps_u32(fixed), bps_u32(fixed)),
                None => rtc.set_bitrate_limits(LOWEST_BPS, bps_u32(ceiling_bps)),
            }

            let hosts: Vec<&str> = options.host_ips.iter().map(String::as_str).collect();
            let answer = rtc
                .handle_offer(options.sdp.as_bytes(), &hosts, ANSWER_LIMIT)
                .map_err(|e| {
                    MediaError::Message(format!(
                        "RTC engine failed to negotiate SDP offer (rc={}).",
                        e.code()
                    ))
                })?;
            let answer_text = String::from_utf8_lossy(&answer).into_owned();

            let stats = rtc.get_stats();
            let hevc_chosen = stats.chosen_codec == CodecChoice::H265;
            let (profile, limits, encoder_name) = if hevc_chosen {
                (
                    ProfileLevel::HevcMainAuto,
                    resolve_hevc_limits(&stats.video_format_params, options.hevc_level),
                    HEVC_ENCODER_NAME,
                )
            } else {
                let profile_text = stats.h264_profile_level.to_lowercase();
                let (profile, limits) = resolve_h264_profile_and_limits(&profile_text);
                (profile, limits, H264_ENCODER_NAME)
            };

            self.encoder
                .configure_bitrate(ceiling_bps, pinned_bps, opening_bps);
            self.encoder
                .configure_codec(hevc_chosen, options.fps, profile);
            let colour = session_colour(
                options.colour,
                hevc_chosen,
                &stats.video_format_params,
                host_colour_formats,
            );
            #[cfg(target_os = "macos")]
            self.encoder.configure_colour(colour);
            self.encoder.set_encoder_display_name(encoder_name);
            self.encoder.arm_key_frame();
            (answer_text, limits, stats.sends_audio, colour)
        };
        // The capture is prepared in the granted format from `apply_limits`.
        lock(&self.control).colour = colour;

        apply_limits(limits)?;

        let announce_link_up = {
            let mut c = lock(&self.control);
            if c.closed {
                return Err(MediaError::SessionClosed);
            }
            c.answered_hosts = options.host_ips.clone();
            if sends_audio {
                self.audio.enable_audio_pipeline();
            }
            c.negotiated = true;
            self.arm_watchdog(&mut c);
            let fire = c.link_up_deferred && c.connected;
            c.link_up_deferred = false;
            fire
        };
        if announce_link_up {
            self.announce_link_up();
        }

        Ok(MediaTransportAnswerResult {
            sdp: answer_text,
            capture_limits: limits,
        })
    }

    fn renegotiate_audio(&self, offer_sdp: &str) -> Result<Option<String>, MediaError> {
        let c = lock(&self.control);
        if c.closed || !c.negotiated || c.answered_hosts.is_empty() {
            return Ok(None);
        }
        let Some(rtc) = self.rtc_handle() else {
            return Ok(None);
        };
        let hosts: Vec<&str> = c.answered_hosts.iter().map(String::as_str).collect();
        let answer = rtc
            .renegotiate_offer(offer_sdp.as_bytes(), &hosts, ANSWER_LIMIT)
            .map_err(|e| {
                MediaError::Message(format!(
                    "RTC engine failed to renegotiate audio offer (rc={}).",
                    e.code()
                ))
            })?;
        if rtc.get_stats().sends_audio {
            self.audio.enable_audio_pipeline();
        } else {
            self.audio.disable_audio_pipeline();
        }
        Ok(Some(String::from_utf8_lossy(&answer).into_owned()))
    }

    fn update_stream(&self, ceiling_mbps: Option<i64>, retarget: bool, fps: Option<i64>) -> bool {
        let c = lock(&self.control);
        if c.closed || !c.negotiated {
            return false;
        }
        let rtc = self.rtc_handle();
        if let Some(fps) = fps {
            self.encoder.set_target_fps(fps);
        }
        if retarget {
            if let Some(new_cap_bps) = self.encoder.update_bitrate_cap(ceiling_mbps) {
                if let Some(rtc) = rtc {
                    rtc.set_bitrate_limits(LOWEST_BPS, bps_u32(new_cap_bps));
                }
            }
        }
        true
    }

    fn send_data_channel_text(&self, text: &str) -> bool {
        let rtc = {
            let c = lock(&self.control);
            if c.closed {
                None
            } else {
                self.rtc_handle()
            }
        };
        match rtc {
            Some(rtc) => rtc.send_datachannel(text.as_bytes()).is_ok(),
            None => false,
        }
    }

    fn open_rtc(&self) -> Option<Arc<Session>> {
        let c = lock(&self.control);
        if c.closed {
            None
        } else {
            self.rtc_handle()
        }
    }

    fn snapshot(&self) -> MediaTransportSessionSnapshot {
        let Some(rtc) = self.open_rtc() else {
            return MediaTransportSessionSnapshot {
                connection_state: "closed".to_string(),
                ice_state: "closed".to_string(),
                encoder: None,
                width: None,
                height: None,
                frames_encoded: None,
                fps: None,
            };
        };
        let st = rtc.get_stats();
        self.note_rtt(st.round_trip_millis);
        let enc = self.encoder.encoder_snapshot();
        MediaTransportSessionSnapshot {
            connection_state: if st.connected {
                "connected"
            } else {
                "connecting"
            }
            .to_string(),
            ice_state: if st.ice_ready {
                "connected"
            } else {
                "checking"
            }
            .to_string(),
            encoder: Some(enc.name),
            width: (enc.width > 0).then_some(enc.width),
            height: (enc.height > 0).then_some(enc.height),
            frames_encoded: Some(enc.frames),
            fps: Some(enc.fps),
        }
    }

    fn stats(&self, include_extended: bool) -> StatsMap {
        let Some(rtc) = self.open_rtc() else {
            return StatsMap::new();
        };
        let st = rtc.get_stats();
        self.note_rtt(st.round_trip_millis);
        let enc = self.encoder.encoder_snapshot();
        let encoder_target_bps = self.encoder.target_bitrate_bps();

        let mut result = StatsMap::new();
        let mut put = |key: &str, value: Value| {
            result.insert(key.to_string(), value);
        };
        put("encoderImplementation", Value::Str(enc.name));
        if let Some(format) = enc.colour_format {
            put("colour", Value::Str(enc.colour.to_string()));
            put("colourFormat", Value::Str(format));
        }
        put("powerEfficientEncoder", Value::Bool(true));
        put("framesPerSecond", Value::Double(enc.fps));
        put("frameWidth", Value::Int(enc.width));
        put("frameHeight", Value::Int(enc.height));
        put("framesEncoded", Value::Int(enc.frames));
        put("totalEncodeTime", Value::Double(enc.total_encode_sec));
        put("avgEncodeMs", Value::Double(enc.avg_encode_ms));
        // The QP read from the encoded bitstream: browsers that report no QP of their own
        // (Safari, Firefox, the Android app's native video, most H.265 decoders) show this one.
        if let Some(qp) = enc.last_qp {
            put("encodeQp", Value::Int(i64::from(qp)));
        }
        if let Some(mean) = enc.qp_mean {
            put("encodeQpMean", Value::Double(mean));
        }
        put("qualityLimitationReason", Value::Str("none".to_string()));
        if include_extended {
            let int = |v: u64| Value::Int(i64::try_from(v).unwrap_or(i64::MAX));
            put("framesSent", int(st.frames_packed));
            put("keyFramesEncoded", int(st.intra_packed));
            put("packetsSent", int(st.packet_count));
            put("bytesSent", int(st.wire_bytes));
            put("pliCount", int(st.pli_seen));
            put("nackCount", int(st.nack_seen));
            put("retransmittedPacketsSent", int(st.repair_count));
            put("retransmittedBytesSent", int(st.repair_bytes));
            put(
                "currentRoundTripTime",
                Value::Double(st.round_trip_millis / 1000.0),
            );
            put(
                "availableOutgoingBitrate",
                Value::Double(f64::from(st.estimate_bps)),
            );
            let target = if st.encoder_bps > 0 {
                st.encoder_bps
            } else {
                bps_u32(encoder_target_bps)
            };
            put("targetBitrate", Value::Int(i64::from(target)));
            if st.sends_audio || st.opus_count > 0 {
                put("audioPacketsSent", int(st.opus_count));
                put("audioBytesSent", int(st.opus_bytes));
            }
        }
        result
    }

    fn close(&self) {
        {
            let mut c = lock(&self.control);
            if c.closed {
                return;
            }
            c.closed = true;
            c.watchdog = None;
            self.leave_transfer_pacer();
            c.connected = false;
            c.link_up_deferred = false;
        }
        self.audio.disable_audio_pipeline();
        self.audio.set_sink(None);
        self.encoder.close();
        let rtc = lock(&self.rtc).take();
        self.link.detach();
        lock(&self.intra_gate).intra_wanted = None;
        self.encoder.set_on_frame_dropped(None);
        destroy_rtc(rtc);
        self.events.shutdown();
    }
}

/// Encoder names reported until an encoder opens. On Linux and Windows the running backend
/// then reports its own name (openh264, VA-API, NVENC, the Media Foundation encoder).
#[cfg(target_os = "macos")]
const HEVC_ENCODER_NAME: &str = "VideoToolbox HEVC";
#[cfg(target_os = "macos")]
const H264_ENCODER_NAME: &str = "VideoToolbox Low Latency";
#[cfg(not(target_os = "macos"))]
const HEVC_ENCODER_NAME: &str = "HEVC";
#[cfg(not(target_os = "macos"))]
const H264_ENCODER_NAME: &str = "H.264";

/// Control message telling the viewer that the host can no longer encode the negotiated codec
/// (an HEVC GPU encoder failed and the software encoder only does H.264), so it must connect
/// again with H.264.
pub fn encoder_failed_message(reason: &str) -> String {
    let mut escaped = String::with_capacity(reason.len());
    for c in reason.chars() {
        match c {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            c if (c as u32) < 0x20 => escaped.push_str(&format!("\\u{:04x}", c as u32)),
            c => escaped.push(c),
        }
    }
    format!("{{\"type\":\"encoder-failed\",\"fallback\":\"H264\",\"reason\":\"{escaped}\"}}")
}

/// Destroys the engine session when this is the last handle (joining its I/O thread);
/// otherwise the last holder's drop does.
fn destroy_rtc(rtc: Option<Arc<Session>>) {
    if let Some(rtc) = rtc {
        match Arc::try_unwrap(rtc) {
            Ok(session) => session.destroy(),
            Err(shared) => drop(shared),
        }
    }
}

impl Drop for SessionInner {
    fn drop(&mut self) {
        self.leave_transfer_pacer();
        self.link.detach();
        lock(&self.intra_gate).intra_wanted = None;
        self.encoder.set_on_frame_dropped(None);
        self.audio.set_sink(None);
        self.encoder.close();
        let rtc = lock(&self.rtc).take();
        destroy_rtc(rtc);
        self.events.shutdown();
    }
}

/// Whether HEVC is wanted: requested explicitly (`H265`/`HEVC`), or `AUTO` with HEVC preferred,
/// and only when the machine supports HEVC in hardware.
fn choose_hevc(requested: &str, preferred: &str, hevc_supported: fn() -> bool) -> bool {
    let names_hevc = |s: &str| s == "H265" || s == "HEVC";
    if names_hevc(requested) || (requested == "AUTO" && names_hevc(preferred)) {
        hevc_supported()
    } else {
        false
    }
}

/// The colour format of a negotiated session: the one the viewer asked for when this machine's
/// encoder produces it (`offered`, only asked when a format other than the standard one was
/// requested) and the negotiated codec and HEVC payload type (`fmtp`) carry it.
fn session_colour(
    requested: ColourFormat,
    hevc: bool,
    fmtp: &str,
    offered: fn() -> Vec<ColourFormat>,
) -> ColourFormat {
    if requested == ColourFormat::Standard {
        return ColourFormat::Standard;
    }
    grant_colour(requested, &offered(), hevc, fmtp)
}

/// Colour formats this machine's hardware encoder produces.
#[cfg(target_os = "macos")]
fn host_colour_formats() -> Vec<ColourFormat> {
    polter_media::supported_colour_formats()
}

/// Colour formats this machine's encoder produces: none beyond the standard one.
#[cfg(not(target_os = "macos"))]
fn host_colour_formats() -> Vec<ColourFormat> {
    Vec::new()
}

/// Minimum spacing of forwarded key-frame requests: 1.5 x RTT clamped to 150..400 ms.
fn keyframe_min_interval_ns(rtt_hint_millis: f64) -> u64 {
    let rtt_part = ((rtt_hint_millis.max(0.0) * 1.5) as u64).saturating_mul(1_000_000);
    rtt_part.clamp(150_000_000, 400_000_000)
}

impl MediaTransportSession for RtcSession {
    fn has_audio(&self) -> bool {
        self.inner.audio.has_audio()
    }

    fn set_on_connected(&self, callback: Option<Callback>) {
        lock(&self.inner.callbacks).link_up = callback;
    }

    fn set_on_disconnected(&self, callback: Option<Callback>) {
        lock(&self.inner.callbacks).link_down = callback;
    }

    fn set_on_data_channel_open(&self, callback: Option<LabelCallback>) {
        lock(&self.inner.callbacks).channel_opened = callback;
    }

    fn set_on_data_channel_message(&self, callback: Option<DataCallback>) {
        lock(&self.inner.callbacks).channel_data = callback;
    }

    fn set_on_frame_dropped(&self, callback: Option<Callback>) {
        self.inner.encoder.set_on_frame_dropped(callback);
    }

    fn set_on_keyframe_request(&self, callback: Option<Callback>) {
        lock(&self.inner.intra_gate).intra_wanted = callback;
    }

    fn negotiate_offer(
        &self,
        options: &MediaTransportOfferOptions,
        apply_limits: &mut dyn FnMut(CaptureLimits) -> Result<(), MediaError>,
    ) -> Result<MediaTransportAnswerResult, MediaError> {
        self.inner.negotiate_offer(options, apply_limits)
    }

    fn renegotiate_audio(&self, offer_sdp: &str) -> Result<Option<String>, MediaError> {
        self.inner.renegotiate_audio(offer_sdp)
    }

    fn update_stream(&self, ceiling_mbps: Option<i64>, retarget: bool, fps: Option<i64>) -> bool {
        self.inner.update_stream(ceiling_mbps, retarget, fps)
    }

    #[cfg(target_os = "macos")]
    fn set_content_priority(&self, priority: ContentPriority) {
        self.inner.encoder.set_content_priority(priority);
    }

    #[cfg(not(target_os = "macos"))]
    fn set_content_priority(&self, _priority: ContentPriority) {}

    fn colour_format(&self) -> ColourFormat {
        lock(&self.inner.control).colour
    }

    fn send_data_channel_text(&self, text: &str) -> bool {
        self.inner.send_data_channel_text(text)
    }

    fn snapshot(&self) -> MediaTransportSessionSnapshot {
        self.inner.snapshot()
    }

    fn stats(&self, include_extended: bool) -> StatsMap {
        self.inner.stats(include_extended)
    }

    fn close(&self) {
        self.inner.close();
    }

    fn push_video_frame(&self, pixels: &PixelBuffer, pts_ns: i64, intra: bool) {
        self.inner.encoder.push_video_frame(pixels, pts_ns, intra);
    }

    fn push_audio_pcm(&self, interleaved_i16: &[i16], host_time: u64) {
        self.inner.audio.push_audio_pcm(interleaved_i16, host_time);
    }

    fn set_post_stop_settle(&self, active: bool) {
        self.inner.encoder.set_post_stop_settle(active);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hevc_choice() {
        let yes = || true;
        let no = || false;
        assert!(choose_hevc("H265", "H264", yes));
        assert!(choose_hevc("HEVC", "H264", yes));
        assert!(!choose_hevc("H265", "H264", no));
        assert!(choose_hevc("AUTO", "HEVC", yes));
        assert!(choose_hevc("AUTO", "H265", yes));
        assert!(!choose_hevc("AUTO", "H264", yes));
        assert!(!choose_hevc("H264", "H265", yes));
        assert!(!choose_hevc("VP8", "H265", yes));
    }

    #[test]
    fn colour_is_granted_only_when_asked_for_and_negotiated() {
        fn none() -> Vec<ColourFormat> {
            panic!("the encoder is not probed for a standard session")
        }
        fn all() -> Vec<ColourFormat> {
            vec![
                ColourFormat::FullRange,
                ColourFormat::TenBit,
                ColourFormat::Chroma444,
            ]
        }
        fn nothing() -> Vec<ColourFormat> {
            Vec::new()
        }
        assert_eq!(
            session_colour(ColourFormat::Standard, true, "profile-id=2", none),
            ColourFormat::Standard
        );
        assert_eq!(
            session_colour(ColourFormat::TenBit, true, "profile-id=2", all),
            ColourFormat::TenBit
        );
        assert_eq!(
            session_colour(ColourFormat::TenBit, true, "profile-id=1", all),
            ColourFormat::Standard
        );
        assert_eq!(
            session_colour(ColourFormat::Chroma444, false, "", all),
            ColourFormat::Standard
        );
        assert_eq!(
            session_colour(ColourFormat::FullRange, false, "", all),
            ColourFormat::FullRange
        );
        assert_eq!(
            session_colour(ColourFormat::FullRange, false, "", nothing),
            ColourFormat::Standard
        );
    }

    #[test]
    fn keyframe_throttle_interval() {
        assert_eq!(keyframe_min_interval_ns(0.0), 150_000_000);
        assert_eq!(keyframe_min_interval_ns(-5.0), 150_000_000);
        assert_eq!(keyframe_min_interval_ns(100.0), 150_000_000);
        assert_eq!(keyframe_min_interval_ns(200.0), 300_000_000);
        assert_eq!(keyframe_min_interval_ns(200.9), 301_000_000);
        assert_eq!(keyframe_min_interval_ns(1000.0), 400_000_000);
        assert_eq!(keyframe_min_interval_ns(f64::MAX), 400_000_000);
    }

    #[test]
    fn bitrate_field_conversion() {
        assert_eq!(bps_u32(25_000_000), 25_000_000);
        assert_eq!(bps_u32(-1), 0);
        assert_eq!(bps_u32(i64::MAX), u32::MAX);
    }

    #[test]
    fn encoder_failure_message_is_valid_json_text() {
        assert_eq!(
            encoder_failed_message("GPU \"lost\"\n"),
            "{\"type\":\"encoder-failed\",\"fallback\":\"H264\",\"reason\":\"GPU \\\"lost\\\"\\u000a\"}"
        );
    }
}
