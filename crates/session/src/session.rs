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
    hardware_hevc_supported, resolve_h264_profile_and_limits, resolve_hevc_limits, Callback,
    CaptureLimits, DataCallback, LabelCallback, MediaError, MediaTransportAnswerResult,
    MediaTransportOfferOptions, MediaTransportSession, MediaTransportSessionSnapshot, PixelBuffer,
    ProfileLevel, StatsMap, Value, VideoEncoder,
};
use polter_rtc::{Session, SessionCallbacks, SessionConfig, VideoCodec};

use crate::events::EventThread;
use crate::sinks::{RtcAudioSink, RtcVideoSink};

/// Most bytes of data-channel events waiting for delivery; later ones are dropped.
pub const MAX_PENDING_INBOUND_DC_BYTES: usize = 4 * 1024 * 1024;
/// Most data-channel events waiting for delivery; later ones are dropped.
pub const MAX_PENDING_INBOUND_DC_ITEMS: usize = 256;
/// Period of the liveness watchdog.
pub const LIVENESS_POLL_INTERVAL_NS: u64 = 1_000_000_000;
/// Silence after which a connected peer that sent RTCP counts as gone.
pub const CONNECTED_INACTIVITY_TIMEOUT_NS: u64 = 7_500_000_000;
/// Time the peer has to connect after negotiation.
pub const HANDSHAKE_TIMEOUT_NS: u64 = 15_000_000_000;
/// Capacity of the SDP answer buffer (the answer must be shorter).
pub const ANSWER_CAP: usize = 16_384;
/// Suffix of the event thread's name (after the CLI name).
pub const EVENT_THREAD_NAME_SUFFIX: &str = ".session-events";

const MIN_BITRATE_BPS: u32 = 300_000;
const MAX_BITRATE_BPS: u32 = 25_000_000;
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
struct CallbackBox {
    session: Mutex<Weak<SessionInner>>,
}

impl CallbackBox {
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
struct RtcEvents(Arc<CallbackBox>);

impl SessionCallbacks for RtcEvents {
    fn on_connected(&self) {
        let Some(session) = self.0.session() else {
            return;
        };
        session
            .events
            .post(Box::new(|s: &SessionInner| s.handle_connected()));
    }

    fn on_disconnected(&self) {
        let Some(session) = self.0.session() else {
            return;
        };
        session
            .events
            .post(Box::new(|s: &SessionInner| s.handle_disconnected()));
    }

    fn on_request_keyframe(&self) {
        let Some(session) = self.0.session() else {
            return;
        };
        session.handle_keyframe_request();
    }

    fn on_target_bitrate(&self, bitrate_bps: u32) {
        let Some(session) = self.0.session() else {
            return;
        };
        session.refresh_cached_rtt_from_io_thread();
        session.enqueue_target_bitrate(i64::from(bitrate_bps));
    }

    fn on_datachannel_open(&self, label: &str) {
        let Some(session) = self.0.session() else {
            return;
        };
        let label_bytes = label.len();
        if !session.reserve_inbound_dc_budget(label_bytes) {
            eprintln!(
                "Dropping inbound DataChannel open ({label_bytes} bytes): pending delivery ceiling reached"
            );
            return;
        }
        let label = label.to_owned();
        let posted = session.events.post(Box::new(move |s: &SessionInner| {
            s.handle_data_channel_open(&label);
            s.release_inbound_dc_budget(label_bytes);
        }));
        if !posted {
            session.release_inbound_dc_budget(label_bytes);
        }
    }

    fn on_datachannel_message(&self, data: &[u8]) {
        let Some(session) = self.0.session() else {
            return;
        };
        let len = data.len();
        if !session.reserve_inbound_dc_budget(len) {
            eprintln!(
                "Dropping inbound DataChannel message ({len} bytes): pending delivery ceiling reached"
            );
            return;
        }
        let payload = data.to_vec();
        let posted = session.events.post(Box::new(move |s: &SessionInner| {
            s.handle_data_channel_message(&payload);
            s.release_inbound_dc_budget(len);
        }));
        if !posted {
            session.release_inbound_dc_budget(len);
        }
    }
}

/// Liveness watchdog state (one per negotiation).
struct Watchdog {
    started_ns: u64,
    next_tick_ns: u64,
    last_rtcp_rr: u64,
    last_feedback: u64,
    saw_peer_rtcp: bool,
}

/// Connection state, changed only under its lock.
struct ControlState {
    closed: bool,
    negotiation_complete: bool,
    pending_connected_callback: bool,
    connected: bool,
    negotiated_host_ips: Vec<String>,
    watchdog: Option<Watchdog>,
}

#[derive(Default)]
struct EngineCallbacks {
    on_connected: Option<Callback>,
    on_disconnected: Option<Callback>,
    on_data_channel_open: Option<LabelCallback>,
    on_data_channel_message: Option<DataCallback>,
}

struct KeyFrameState {
    on_keyframe_request: Option<Callback>,
    last_keyframe_request_callback_ns: u64,
    cached_rtt_ms: f64,
}

#[derive(Default)]
struct InboundBudget {
    pending_bytes: usize,
    pending_items: usize,
}

/// Shared state of a session; engine callbacks reach it through a weak link.
pub(crate) struct SessionInner {
    rtc: Mutex<Option<Arc<Session>>>,
    callback_box: Arc<CallbackBox>,
    encoder: VideoEncoder,
    audio: Arc<AudioPipeline>,
    control: Mutex<ControlState>,
    callbacks: Mutex<EngineCallbacks>,
    key_frame: Mutex<KeyFrameState>,
    inbound_dc: Mutex<InboundBudget>,
    last_activity_ns: AtomicU64,
    pacer_active: AtomicBool,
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
    pub fn new(
        use_system_audio_capture: bool,
        allow_software_encoder: bool,
    ) -> Result<RtcSession, MediaError> {
        let callback_box = Arc::new(CallbackBox {
            session: Mutex::new(Weak::new()),
        });
        let config = SessionConfig {
            callbacks: Box::new(RtcEvents(Arc::clone(&callback_box))),
            max_bitrate_bps: MAX_BITRATE_BPS,
            min_bitrate_bps: MIN_BITRATE_BPS,
            mtu: MTU,
            tailscale_only: false,
            dtls_server_only: true,
        };
        let rtc = match Session::create(config) {
            Ok(rtc) => Arc::new(rtc),
            Err(_) => return Err(engine_init_error()),
        };
        let encoder = VideoEncoder::new(
            Some(Arc::new(RtcVideoSink(Arc::clone(&rtc)))),
            allow_software_encoder,
        );
        let audio = AudioPipeline::new(
            use_system_audio_capture,
            Some(Box::new(RtcAudioSink(Arc::clone(&rtc)))),
        );
        let inner = Arc::new(SessionInner {
            rtc: Mutex::new(Some(rtc)),
            callback_box: Arc::clone(&callback_box),
            encoder,
            audio,
            control: Mutex::new(ControlState {
                closed: false,
                negotiation_complete: false,
                pending_connected_callback: false,
                connected: false,
                negotiated_host_ips: Vec::new(),
                watchdog: None,
            }),
            callbacks: Mutex::new(EngineCallbacks::default()),
            key_frame: Mutex::new(KeyFrameState {
                on_keyframe_request: None,
                last_keyframe_request_callback_ns: 0,
                cached_rtt_ms: 0.0,
            }),
            inbound_dc: Mutex::new(InboundBudget::default()),
            last_activity_ns: AtomicU64::new(0),
            pacer_active: AtomicBool::new(false),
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
        callback_box.attach(Arc::downgrade(&inner));
        inner.pacer_active.store(true, Ordering::SeqCst);
        TransferPacer::shared().session_started();
        Ok(RtcSession { inner })
    }

    /// Bound local UDP port of the engine session (0 once closed).
    pub fn local_port(&self) -> u16 {
        self.inner.rtc_handle().map_or(0, |rtc| rtc.local_port())
    }
}

fn engine_init_error() -> MediaError {
    MediaError::Message("Failed to initialize RTC engine.".to_string())
}

impl SessionInner {
    fn rtc_handle(&self) -> Option<Arc<Session>> {
        lock(&self.rtc).clone()
    }

    fn end_pacer_session_if_needed(&self) {
        if self.pacer_active.swap(false, Ordering::SeqCst) {
            TransferPacer::shared().session_ended();
        }
    }

    fn update_cached_rtt_ms(&self, rtt_ms: f64) {
        if rtt_ms <= 0.0 || rtt_ms.is_nan() {
            return;
        }
        lock(&self.key_frame).cached_rtt_ms = rtt_ms;
    }

    /// RTT refresh from `on_target_bitrate` on the engine's I/O thread.
    fn refresh_cached_rtt_from_io_thread(&self) {
        let rtt_ms = match lock(&self.rtc).as_ref() {
            Some(rtc) => rtc.get_stats().rtt_ms,
            None => 0.0,
        };
        self.update_cached_rtt_ms(rtt_ms);
    }

    fn enqueue_target_bitrate(&self, bps: i64) {
        if self.encoder.enqueue_target_bitrate(bps) {
            TransferPacer::shared().note_congestion();
        }
    }

    fn note_inbound_activity(&self) {
        self.last_activity_ns
            .fetch_max(uptime_ns(), Ordering::SeqCst);
    }

    /// Key-frame request from the engine, throttled to one per 150..400 ms (1.5 x RTT).
    fn handle_keyframe_request(&self) {
        let now_ns = uptime_ns();
        let callback = {
            let mut k = lock(&self.key_frame);
            let min_interval_ns = keyframe_min_interval_ns(k.cached_rtt_ms);
            let last = k.last_keyframe_request_callback_ns;
            if !(last == 0 || now_ns.wrapping_sub(last) >= min_interval_ns) {
                return;
            }
            self.encoder.arm_key_frame();
            k.last_keyframe_request_callback_ns = now_ns;
            k.on_keyframe_request.clone()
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
            self.note_inbound_activity();
            self.encoder.arm_key_frame();
            if c.negotiation_complete {
                true
            } else {
                c.pending_connected_callback = true;
                false
            }
        };
        if fire {
            self.fire_connected();
        }
    }

    fn fire_connected(&self) {
        let callback = lock(&self.callbacks).on_connected.clone();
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
            c.pending_connected_callback = false;
        }
        let callback = lock(&self.callbacks).on_disconnected.clone();
        if let Some(callback) = callback {
            callback();
        }
    }

    fn handle_data_channel_open(&self, label: &str) {
        if lock(&self.control).closed {
            return;
        }
        self.note_inbound_activity();
        let callback = lock(&self.callbacks).on_data_channel_open.clone();
        if let Some(callback) = callback {
            callback(label);
        }
    }

    fn handle_data_channel_message(&self, data: &[u8]) {
        if lock(&self.control).closed {
            return;
        }
        self.note_inbound_activity();
        let callback = lock(&self.callbacks).on_data_channel_message.clone();
        if let Some(callback) = callback {
            callback(data);
        }
    }

    /// Starts (or restarts) the watchdog; the caller holds the control lock.
    fn start_liveness_watchdog(&self, c: &mut ControlState) {
        let started_ns = uptime_ns();
        self.note_inbound_activity();
        c.watchdog = Some(Watchdog {
            started_ns,
            next_tick_ns: started_ns.saturating_add(LIVENESS_POLL_INTERVAL_NS),
            last_rtcp_rr: 0,
            last_feedback: 0,
            saw_peer_rtcp: false,
        });
        self.events.wake();
    }

    /// Time until the next watchdog check, `None` without a watchdog.
    pub(crate) fn liveness_wait(&self) -> Option<Duration> {
        let c = lock(&self.control);
        let w = c.watchdog.as_ref()?;
        Some(Duration::from_nanos(
            w.next_tick_ns.saturating_sub(uptime_ns()),
        ))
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
            if uptime_ns() < w.next_tick_ns {
                return;
            }
            let rtc = if closed { None } else { self.rtc_handle() };
            let Some(rtc) = rtc else {
                c.watchdog = None;
                return;
            };
            let st = rtc.get_stats();
            let now_ns = uptime_ns();
            w.next_tick_ns = now_ns.saturating_add(LIVENESS_POLL_INTERVAL_NS);
            let disconnect = if !st.connected {
                !session_connected
                    && now_ns >= w.started_ns
                    && now_ns - w.started_ns >= HANDSHAKE_TIMEOUT_NS
            } else {
                let feedback = st
                    .pli_count
                    .wrapping_add(st.fir_count)
                    .wrapping_add(st.nack_count);
                if st.rtcp_rr_received != w.last_rtcp_rr || feedback != w.last_feedback {
                    if st.rtcp_rr_received > 0 {
                        w.saw_peer_rtcp = true;
                    }
                    w.last_rtcp_rr = st.rtcp_rr_received;
                    w.last_feedback = feedback;
                    self.note_inbound_activity();
                    false
                } else {
                    let last_activity_ns = self.last_activity_ns.load(Ordering::SeqCst);
                    now_ns >= last_activity_ns
                        && w.saw_peer_rtcp
                        && now_ns - last_activity_ns >= CONNECTED_INACTIVITY_TIMEOUT_NS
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

    fn reserve_inbound_dc_budget(&self, bytes: usize) -> bool {
        let mut b = lock(&self.inbound_dc);
        let cost = bytes.max(1);
        if b.pending_items + 1 > MAX_PENDING_INBOUND_DC_ITEMS
            || b.pending_bytes + cost > MAX_PENDING_INBOUND_DC_BYTES
        {
            return false;
        }
        b.pending_items += 1;
        b.pending_bytes += cost;
        true
    }

    fn release_inbound_dc_budget(&self, bytes: usize) {
        let mut b = lock(&self.inbound_dc);
        let cost = bytes.max(1);
        b.pending_items = b.pending_items.saturating_sub(1);
        b.pending_bytes = b.pending_bytes.saturating_sub(cost);
    }

    fn negotiate_offer(
        &self,
        options: &MediaTransportOfferOptions,
        on_negotiated: &mut dyn FnMut(CaptureLimits) -> Result<(), MediaError>,
    ) -> Result<MediaTransportAnswerResult, MediaError> {
        let (answer_sdp, limits, audio_enabled) = {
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

            let cap_mbps = options.max_bitrate_mbps.unwrap_or(25).clamp(1, 50);
            let cap_bps = cap_mbps * 1_000_000;
            let fixed_bps = options.fixed_benchmark_bitrate_bps;
            let initial_bitrate_bps = fixed_bps.unwrap_or(cap_bps.min(4_000_000));

            let requested_raw = options
                .codec
                .as_deref()
                .unwrap_or("auto")
                .trim()
                .to_uppercase();
            let preferred_raw = options
                .preferred_codec
                .as_deref()
                .unwrap_or("H264")
                .trim()
                .to_uppercase();
            let want_hevc = want_hevc(&requested_raw, &preferred_raw, hardware_hevc_supported);

            rtc.set_preferred_codec(Some(if want_hevc { "H265" } else { "H264" }));
            rtc.set_tailscale_only(!options.direct);
            match fixed_bps {
                Some(fixed) => rtc.set_bitrate_limits(bps_u32(fixed), bps_u32(fixed)),
                None => rtc.set_bitrate_limits(MIN_BITRATE_BPS, bps_u32(cap_bps)),
            }

            let host_ips: Vec<&str> = options.host_ips.iter().map(String::as_str).collect();
            let answer = rtc
                .handle_offer(options.sdp.as_bytes(), &host_ips, ANSWER_CAP)
                .map_err(|e| {
                    MediaError::Message(format!(
                        "RTC engine failed to negotiate SDP offer (rc={}).",
                        e.code()
                    ))
                })?;
            let answer_sdp = String::from_utf8_lossy(&answer).into_owned();

            let stats = rtc.get_stats();
            let negotiated_hevc = stats.negotiated_codec == VideoCodec::H265;
            let (profile, limits, encoder_name) = if negotiated_hevc {
                (
                    ProfileLevel::HevcMainAuto,
                    resolve_hevc_limits(&stats.negotiated_fmtp, options.hevc_level),
                    "VideoToolbox HEVC",
                )
            } else {
                let profile_id = stats.negotiated_profile_level_id.to_lowercase();
                let (profile, limits) = resolve_h264_profile_and_limits(&profile_id);
                (profile, limits, "VideoToolbox Low Latency")
            };

            self.encoder
                .configure_bitrate(cap_bps, fixed_bps, initial_bitrate_bps);
            self.encoder
                .configure_codec(negotiated_hevc, options.fps, profile);
            self.encoder.set_encoder_display_name(encoder_name);
            self.encoder.arm_key_frame();
            (answer_sdp, limits, stats.audio_enabled)
        };

        on_negotiated(limits)?;

        let fire_connected = {
            let mut c = lock(&self.control);
            if c.closed {
                return Err(MediaError::SessionClosed);
            }
            c.negotiated_host_ips = options.host_ips.clone();
            if audio_enabled {
                self.audio.enable_audio_pipeline();
            }
            c.negotiation_complete = true;
            self.start_liveness_watchdog(&mut c);
            let fire = c.pending_connected_callback && c.connected;
            c.pending_connected_callback = false;
            fire
        };
        if fire_connected {
            self.fire_connected();
        }

        Ok(MediaTransportAnswerResult {
            sdp: answer_sdp,
            capture_limits: limits,
        })
    }

    fn renegotiate_audio(&self, offer_sdp: &str) -> Result<Option<String>, MediaError> {
        let c = lock(&self.control);
        if c.closed || !c.negotiation_complete || c.negotiated_host_ips.is_empty() {
            return Ok(None);
        }
        let Some(rtc) = self.rtc_handle() else {
            return Ok(None);
        };
        let host_ips: Vec<&str> = c.negotiated_host_ips.iter().map(String::as_str).collect();
        let answer = rtc
            .renegotiate_offer(offer_sdp.as_bytes(), &host_ips, ANSWER_CAP)
            .map_err(|e| {
                MediaError::Message(format!(
                    "RTC engine failed to renegotiate audio offer (rc={}).",
                    e.code()
                ))
            })?;
        if rtc.get_stats().audio_enabled {
            self.audio.enable_audio_pipeline();
        } else {
            self.audio.disable_audio_pipeline();
        }
        Ok(Some(String::from_utf8_lossy(&answer).into_owned()))
    }

    fn update_stream(
        &self,
        max_bitrate_mbps: Option<i64>,
        update_bitrate: bool,
        fps: Option<i64>,
    ) -> bool {
        let c = lock(&self.control);
        if c.closed || !c.negotiation_complete {
            return false;
        }
        let rtc = self.rtc_handle();
        if let Some(fps) = fps {
            self.encoder.set_target_fps(fps);
        }
        if update_bitrate {
            if let Some(new_cap_bps) = self.encoder.update_bitrate_cap(max_bitrate_mbps) {
                if let Some(rtc) = rtc {
                    rtc.set_bitrate_limits(MIN_BITRATE_BPS, bps_u32(new_cap_bps));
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
        self.update_cached_rtt_ms(st.rtt_ms);
        let enc = self.encoder.encoder_snapshot();
        MediaTransportSessionSnapshot {
            connection_state: if st.connected {
                "connected"
            } else {
                "connecting"
            }
            .to_string(),
            ice_state: if st.ice_connected {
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
        self.update_cached_rtt_ms(st.rtt_ms);
        let enc = self.encoder.encoder_snapshot();
        let current_target_bps = self.encoder.target_bitrate_bps();

        let mut result = StatsMap::new();
        let mut put = |key: &str, value: Value| {
            result.insert(key.to_string(), value);
        };
        put("encoderImplementation", Value::Str(enc.name));
        put("powerEfficientEncoder", Value::Bool(true));
        put("framesPerSecond", Value::Double(enc.fps));
        put("frameWidth", Value::Int(enc.width));
        put("frameHeight", Value::Int(enc.height));
        put("framesEncoded", Value::Int(enc.frames));
        put("totalEncodeTime", Value::Double(enc.total_encode_sec));
        put("avgEncodeMs", Value::Double(enc.avg_encode_ms));
        put("qualityLimitationReason", Value::Str("none".to_string()));
        if include_extended {
            let int = |v: u64| Value::Int(i64::try_from(v).unwrap_or(i64::MAX));
            put("framesSent", int(st.frames_sent));
            put("keyFramesEncoded", int(st.keyframes_sent));
            put("packetsSent", int(st.packets_sent));
            put("bytesSent", int(st.bytes_sent));
            put("pliCount", int(st.pli_count));
            put("nackCount", int(st.nack_count));
            put(
                "retransmittedPacketsSent",
                int(st.retransmitted_packets_sent),
            );
            put("retransmittedBytesSent", int(st.retransmitted_bytes_sent));
            put("currentRoundTripTime", Value::Double(st.rtt_ms / 1000.0));
            put(
                "availableOutgoingBitrate",
                Value::Double(f64::from(st.available_outgoing_bitrate_bps)),
            );
            let target = if st.target_bitrate_bps > 0 {
                st.target_bitrate_bps
            } else {
                bps_u32(current_target_bps)
            };
            put("targetBitrate", Value::Int(i64::from(target)));
            if st.audio_enabled || st.audio_packets_sent > 0 {
                put("audioPacketsSent", int(st.audio_packets_sent));
                put("audioBytesSent", int(st.audio_bytes_sent));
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
            self.end_pacer_session_if_needed();
            c.connected = false;
            c.pending_connected_callback = false;
        }
        self.audio.disable_audio_pipeline();
        self.audio.set_sink(None);
        self.encoder.close();
        let rtc = lock(&self.rtc).take();
        self.callback_box.detach();
        lock(&self.key_frame).on_keyframe_request = None;
        self.encoder.set_on_frame_dropped(None);
        destroy_rtc(rtc);
        self.events.shutdown();
    }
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
        self.end_pacer_session_if_needed();
        self.callback_box.detach();
        lock(&self.key_frame).on_keyframe_request = None;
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
fn want_hevc(requested: &str, preferred: &str, hevc_supported: fn() -> bool) -> bool {
    let is_hevc = |s: &str| s == "H265" || s == "HEVC";
    if is_hevc(requested) || (requested == "AUTO" && is_hevc(preferred)) {
        hevc_supported()
    } else {
        false
    }
}

/// Minimum spacing of forwarded key-frame requests: 1.5 x RTT clamped to 150..400 ms.
fn keyframe_min_interval_ns(cached_rtt_ms: f64) -> u64 {
    let rtt_part = ((cached_rtt_ms.max(0.0) * 1.5) as u64).saturating_mul(1_000_000);
    rtt_part.clamp(150_000_000, 400_000_000)
}

impl MediaTransportSession for RtcSession {
    fn has_audio(&self) -> bool {
        self.inner.audio.has_audio()
    }

    fn set_on_connected(&self, callback: Option<Callback>) {
        lock(&self.inner.callbacks).on_connected = callback;
    }

    fn set_on_disconnected(&self, callback: Option<Callback>) {
        lock(&self.inner.callbacks).on_disconnected = callback;
    }

    fn set_on_data_channel_open(&self, callback: Option<LabelCallback>) {
        lock(&self.inner.callbacks).on_data_channel_open = callback;
    }

    fn set_on_data_channel_message(&self, callback: Option<DataCallback>) {
        lock(&self.inner.callbacks).on_data_channel_message = callback;
    }

    fn set_on_frame_dropped(&self, callback: Option<Callback>) {
        self.inner.encoder.set_on_frame_dropped(callback);
    }

    fn set_on_keyframe_request(&self, callback: Option<Callback>) {
        lock(&self.inner.key_frame).on_keyframe_request = callback;
    }

    fn negotiate_offer(
        &self,
        options: &MediaTransportOfferOptions,
        on_negotiated: &mut dyn FnMut(CaptureLimits) -> Result<(), MediaError>,
    ) -> Result<MediaTransportAnswerResult, MediaError> {
        self.inner.negotiate_offer(options, on_negotiated)
    }

    fn renegotiate_audio(&self, offer_sdp: &str) -> Result<Option<String>, MediaError> {
        self.inner.renegotiate_audio(offer_sdp)
    }

    fn update_stream(
        &self,
        max_bitrate_mbps: Option<i64>,
        update_bitrate: bool,
        fps: Option<i64>,
    ) -> bool {
        self.inner
            .update_stream(max_bitrate_mbps, update_bitrate, fps)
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

    fn push_video_frame(
        &self,
        pixel_buffer: &PixelBuffer,
        timestamp_ns: i64,
        force_key_frame: bool,
    ) {
        self.inner
            .encoder
            .push_video_frame(pixel_buffer, timestamp_ns, force_key_frame);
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
        assert!(want_hevc("H265", "H264", yes));
        assert!(want_hevc("HEVC", "H264", yes));
        assert!(!want_hevc("H265", "H264", no));
        assert!(want_hevc("AUTO", "HEVC", yes));
        assert!(want_hevc("AUTO", "H265", yes));
        assert!(!want_hevc("AUTO", "H264", yes));
        assert!(!want_hevc("H264", "H265", yes));
        assert!(!want_hevc("VP8", "H265", yes));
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
}
