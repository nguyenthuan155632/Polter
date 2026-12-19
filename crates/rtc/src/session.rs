//! Public API of the engine: configuration and callbacks, session creation and teardown,
//! offer handling and renegotiation, bitrate limits and statistics.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use polter_bwe::Bwe;
use polter_dtls::Dtls;
use polter_rtp::{OutboundStream, Slab};
use polter_sctp::{Sctp, SctpConfig, SctpError};
use polter_sdp::{
    parse_offer_preferring, write_answer, CodecChoice, SdpAnswerParams, SdpDirection, SdpOffer,
    SetupRole,
};
use polter_srtp::{random_bytes, srtp_global_init};

use crate::internal::{
    lock, AudioSlot, FecIo, FecProducer, Inner, Io, StatsState, AUDIO_RING_SLOTS,
};
use crate::platform::{create_udp_socket, WakeSignal};
use crate::transport::{candidate_sockaddr, normalize_peer_addr, transport_start_io};
use crate::SCTP_MAX_MSG_SIZE;

/// Event sink of a session. Methods run on the I/O thread (`on_intra_wanted` also on the
/// thread calling `send_video_frame_ex`); none of them is called once teardown started.
pub trait SessionCallbacks: Send + Sync {
    /// ICE and DTLS completed; media can flow.
    fn on_link_up(&self) {}
    /// The peer went away (DTLS close or failure, consent expiry, STUN 403); fires once.
    fn on_link_down(&self) {}
    /// The encoder should produce a keyframe (rate-limited to one per 300 ms).
    fn on_intra_wanted(&self) {}
    /// New target bitrate from the bandwidth estimator.
    fn on_rate_target(&self, _bitrate_bps: u32) {}
    /// The viewer opened a data channel with this label.
    fn on_channel_opened(&self, _label: &str) {}
    /// A data-channel message arrived.
    fn on_channel_data(&self, _data: &[u8]) {}
}

/// Callbacks that ignore every event.
struct NoCallbacks;

impl SessionCallbacks for NoCallbacks {}

/// Session configuration; zero values select the defaults.
pub struct SessionConfig {
    /// Event sink.
    pub callbacks: Box<dyn SessionCallbacks>,
    /// Highest target bitrate (0 = 25 Mbps).
    pub highest_bps: u32,
    /// Lowest target bitrate (0 = 300 kbps).
    pub lowest_bps: u32,
    /// Path MTU used to size RTP payloads (0 = 1200).
    pub mtu: u16,
    /// Accept only Tailscale peers (100.64.0.0/10, fd7a:115c:a1e0::/48).
    pub tailnet_only: bool,
    /// Refuse offers with `a=setup:passive` (the size-optimized server-only DTLS build).
    pub server_role_only: bool,
}

impl Default for SessionConfig {
    fn default() -> Self {
        SessionConfig {
            callbacks: Box::new(NoCallbacks),
            highest_bps: 0,
            lowest_bps: 0,
            mtu: 0,
            tailnet_only: false,
            server_role_only: false,
        }
    }
}

impl fmt::Debug for SessionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionConfig")
            .field("highest_bps", &self.highest_bps)
            .field("lowest_bps", &self.lowest_bps)
            .field("mtu", &self.mtu)
            .field("tailnet_only", &self.tailnet_only)
            .field("server_role_only", &self.server_role_only)
            .finish_non_exhaustive()
    }
}

/// One encoded video frame.
#[derive(Debug, Clone, Copy)]
pub struct VideoFrame<'a> {
    /// H.264 or H.265.
    pub codec: CodecChoice,
    /// Access unit bytes.
    pub data: &'a [u8],
    /// True for 4-byte big-endian length prefixes (AVCC/HVCC), false for Annex B.
    pub length_prefixed: bool,
    /// RTP timestamp (90 kHz).
    pub rtp_ticks: u32,
    /// Keyframe: parameter sets are sent first when given.
    pub is_intra: bool,
    /// HEVC VPS (empty for none).
    pub vps: &'a [u8],
    /// SPS (empty for none).
    pub sps: &'a [u8],
    /// PPS (empty for none).
    pub pps: &'a [u8],
}

/// Transport statistics snapshot.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    /// DTLS completed and not disconnected.
    pub connected: bool,
    /// ICE has a selected peer address.
    pub ice_ready: bool,
    /// DTLS handshake completed and not failed.
    pub dtls_ready: bool,
    /// RTP packets sent (video and RTX).
    pub packet_count: u64,
    /// Bytes sent (video and RTX, SRTP size).
    pub wire_bytes: u64,
    /// Video frames packetized.
    pub frames_packed: u64,
    /// Keyframes packetized.
    pub intra_packed: u64,
    /// PLIs received.
    pub pli_seen: u64,
    /// FIRs received.
    pub fir_seen: u64,
    /// NACK packets received.
    pub nack_seen: u64,
    /// RTX packets sent.
    pub repair_count: u64,
    /// RTX bytes sent.
    pub repair_bytes: u64,
    /// Forward error correction (ULPFEC in RED) packets sent, counted in `packet_count`.
    pub fec_count: u64,
    /// Forward error correction bytes sent (SRTP size), counted in `wire_bytes`.
    pub fec_bytes: u64,
    /// Share of the video bytes that is forward error correction (0 without FEC).
    pub fec_share: f64,
    /// RTCP sender reports sent.
    pub sr_count: u64,
    /// RTCP receiver reports received.
    pub rr_count: u64,
    /// Packets dropped from the TX slab.
    pub outbox_drops: u64,
    /// Audio packets sent.
    pub opus_count: u64,
    /// Audio bytes sent (SRTP size).
    pub opus_bytes: u64,
    /// Round-trip time (ms), 0 until measured.
    pub round_trip_millis: f64,
    /// Bandwidth estimate (bps).
    pub estimate_bps: u32,
    /// Encoder target (bps).
    pub encoder_bps: u32,
    /// Negotiated video codec.
    pub chosen_codec: CodecChoice,
    /// H.264 payload type (0 for H.265).
    pub h264_payload_type: u8,
    /// Video payload type.
    pub video_payload_type: u8,
    /// RTX payload type (0 without RTX).
    pub repair_payload_type: u8,
    /// RED payload type video goes out in (0 without forward error correction).
    pub red_payload_type: u8,
    /// ULPFEC payload type (0 without forward error correction).
    pub ulpfec_payload_type: u8,
    /// Transport-wide-cc header extension id (0 without).
    pub transport_cc_ext: u8,
    /// Opus payload type (0 without audio).
    pub audio_payload_type: u8,
    /// Audio is negotiated.
    pub sends_audio: bool,
    /// Stereo Opus was offered.
    pub stereo_audio: bool,
    /// The SCTP association is established.
    pub association_up: bool,
    /// A data channel is open.
    pub channel_open: bool,
    /// Negotiated H.264 profile-level-id.
    pub h264_profile_level: String,
    /// Raw fmtp of the negotiated video payload type.
    pub video_format_params: String,
}

/// Failure of a session call; `code()` gives its negative numeric code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtcError {
    /// Socket, pipe, certificate or random source could not be set up (creation failed).
    CreateFailed,
    /// Bad argument, or no data channel negotiated (-1).
    InvalidArgument,
    /// `handle_offer` was already called (-2).
    AlreadyNegotiated,
    /// No offer handled yet, or the session is being destroyed (-2).
    NotNegotiated,
    /// The offer could not be parsed or is not acceptable (-3).
    BadOffer,
    /// DTLS or SCTP could not be started (-4).
    StartFailed,
    /// The renegotiated offer changes the live video stream (-4).
    IncompatibleOffer,
    /// The answer does not fit `answer_limit` (-5).
    AnswerFailed,
    /// The I/O thread could not be started (-6).
    ThreadSpawn,
    /// Data-channel message larger than the peer's maximum (-1).
    MessageTooLarge,
    /// Not connected yet (-2).
    NotConnected,
    /// The data channel refused the message (its own code).
    DataChannel(SctpError),
    /// 64 audio packets are already queued (-2).
    AudioRingFull,
    /// The frame could not be packetized (-1).
    Packetize,
}

impl RtcError {
    /// Numeric code of this failure.
    pub fn code(self) -> i32 {
        match self {
            RtcError::CreateFailed
            | RtcError::InvalidArgument
            | RtcError::MessageTooLarge
            | RtcError::Packetize => -1,
            RtcError::AlreadyNegotiated
            | RtcError::NotNegotiated
            | RtcError::NotConnected
            | RtcError::AudioRingFull => -2,
            RtcError::BadOffer => -3,
            RtcError::StartFailed | RtcError::IncompatibleOffer => -4,
            RtcError::AnswerFailed => -5,
            RtcError::ThreadSpawn => -6,
            RtcError::DataChannel(e) => e.code(),
        }
    }
}

impl fmt::Display for RtcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            RtcError::CreateFailed => "session creation failed",
            RtcError::InvalidArgument => "invalid argument",
            RtcError::AlreadyNegotiated => "offer already handled",
            RtcError::NotNegotiated => "no offer handled",
            RtcError::BadOffer => "unusable SDP offer",
            RtcError::StartFailed => "DTLS or SCTP start failed",
            RtcError::IncompatibleOffer => "offer changes the live video stream",
            RtcError::AnswerFailed => "SDP answer does not fit",
            RtcError::ThreadSpawn => "I/O thread start failed",
            RtcError::MessageTooLarge => "message larger than the peer accepts",
            RtcError::NotConnected => "not connected",
            RtcError::DataChannel(_) => "data channel refused the message",
            RtcError::AudioRingFull => "audio ring full",
            RtcError::Packetize => "frame packetization failed",
        };
        f.write_str(s)
    }
}

impl std::error::Error for RtcError {}

/// Signalling-side state, used only by the calling threads.
struct ApiState {
    mtu: u16,
    server_role_only: bool,
    codec_pref: Vec<u8>,
    answer_version: u32,
    offer: SdpOffer,
    negotiated: bool,
    near_is_dtls_server: bool,
    has_sctp: bool,
    dtls: Option<Dtls>,
    /// Forward error correction is switched on for the next offer.
    video_fec: bool,
    /// Forward error correction was negotiated.
    fec_negotiated: bool,
}

/// A WebRTC host session: one UDP socket, one viewer, one I/O thread.
pub struct Session {
    pub(crate) inner: Arc<Inner>,
    api: Mutex<ApiState>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("near_port", &self.inner.near_port)
            .finish_non_exhaustive()
    }
}

fn random_word(count: usize) -> Option<String> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let n = count.min(64);
    let mut raw = [0u8; 64];
    random_bytes(&mut raw[..n]).ok()?;
    Some(
        raw[..n]
            .iter()
            .map(|&b| char::from(ALPHABET[usize::from(b) % ALPHABET.len()]))
            .collect(),
    )
}

fn random_u32() -> Option<u32> {
    let mut b = [0u8; 4];
    random_bytes(&mut b).ok()?;
    Some(u32::from_ne_bytes(b))
}

fn wants_our_video(offer: &SdpOffer) -> bool {
    if !offer.offers_video {
        return false;
    }
    match offer
        .video_section_index
        .and_then(|i| offer.msections.get(i))
    {
        Some(m) => matches!(m.direction, SdpDirection::Recvonly | SdpDirection::Sendrecv),
        None => false,
    }
}

fn far_limit(offer: &SdpOffer) -> u32 {
    let limit = if offer.message_size_limit != 0 {
        offer.message_size_limit
    } else {
        65536
    };
    limit.min(SCTP_MAX_MSG_SIZE)
}

impl Session {
    /// Creates a session: binds a non-blocking ephemeral dual-stack UDP socket, generates an
    /// ephemeral self-signed ECDSA P-256 DTLS certificate and the ICE credentials and SSRCs,
    /// and allocates the packet slabs. The I/O thread starts with `handle_offer`.
    pub fn create(config: SessionConfig) -> Result<Session, RtcError> {
        srtp_global_init().map_err(|_| RtcError::CreateFailed)?;

        let mtu = if config.mtu == 0 { 1200 } else { config.mtu };
        let highest_bps = if config.highest_bps == 0 {
            25_000_000
        } else {
            config.highest_bps
        };
        let lowest_bps = if config.lowest_bps == 0 {
            300_000
        } else {
            config.lowest_bps
        };

        let dtls = Dtls::create().map_err(|_| RtcError::CreateFailed)?;
        let bound = create_udp_socket().ok_or(RtcError::CreateFailed)?;
        let wake = WakeSignal::new().ok_or(RtcError::CreateFailed)?;

        let near_user = random_word(8).ok_or(RtcError::CreateFailed)?;
        let near_secret = random_word(24).ok_or(RtcError::CreateFailed)?;
        let mut tb = [0u8; 8];
        random_bytes(&mut tb).map_err(|_| RtcError::CreateFailed)?;
        let tie_break = u64::from_ne_bytes(tb);
        let mut video_source_id = random_u32().ok_or(RtcError::CreateFailed)?;
        let mut repair_source_id = random_u32().ok_or(RtcError::CreateFailed)?;
        let mut audio_source_id = random_u32().ok_or(RtcError::CreateFailed)?;
        if video_source_id == 0 {
            video_source_id = 0x5441_494C;
        }
        if repair_source_id == 0 || repair_source_id == video_source_id {
            repair_source_id = video_source_id ^ 0xA5A5_5A5A;
            if repair_source_id == 0 {
                repair_source_id = 0x5254_5801;
            }
        }
        if audio_source_id == 0
            || audio_source_id == video_source_id
            || audio_source_id == repair_source_id
        {
            audio_source_id = video_source_id ^ 0x4155_4449;
            if audio_source_id == 0
                || audio_source_id == video_source_id
                || audio_source_id == repair_source_id
            {
                audio_source_id = 0x4155_4401;
            }
        }

        let opus_ring: Vec<Mutex<AudioSlot>> = (0..AUDIO_RING_SLOTS)
            .map(|_| Mutex::new(AudioSlot::default()))
            .collect();

        let inner = Inner {
            callbacks: config.callbacks,
            sock: bound.sock,
            raw_fd: bound.fd,
            v4_mapped: bound.v4_mapped,
            near_port: bound.near_port,
            wake,
            tailnet_only: AtomicBool::new(config.tailnet_only),
            near_user,
            near_secret,
            near_cert_digest: dtls.fingerprint().to_owned(),
            tie_break,
            video_source_id,
            repair_source_id,
            audio_source_id,
            sctp_shared: Mutex::new(None),
            far_message_limit: AtomicU32::new(65536),
            srtp: Mutex::new(None),
            video_out: Mutex::new(OutboundStream::default()),
            outbox: Slab::new(),
            opus_writer: Mutex::new(()),
            opus_ring: opus_ring.into_boxed_slice(),
            opus_head: AtomicU32::new(0),
            opus_tail: AtomicU32::new(0),
            sends_video: AtomicBool::new(false),
            sends_audio: AtomicBool::new(false),
            audio_payload_type: AtomicU8::new(0),
            stereo_audio: AtomicBool::new(false),
            lowest_bps: AtomicU32::new(lowest_bps),
            highest_bps: AtomicU32::new(highest_bps),
            limits_changed: AtomicBool::new(false),
            fec_out: Mutex::new(FecProducer::default()),
            fec_rates: AtomicU32::new(0),
            fec_share_ppm: AtomicU32::new(0),
            stop_requested: AtomicBool::new(false),
            teardown_detached: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            ice_ready: AtomicBool::new(false),
            dtls_ready: AtomicBool::new(false),
            dtls_broken: AtomicBool::new(false),
            gone_reported: AtomicBool::new(false),
            intra_asked_millis: AtomicU64::new(0),
            counters: Mutex::new(StatsState::default()),
        };

        Ok(Session {
            inner: Arc::new(inner),
            api: Mutex::new(ApiState {
                mtu,
                server_role_only: config.server_role_only,
                codec_pref: Vec::new(),
                answer_version: 2,
                offer: SdpOffer::default(),
                negotiated: false,
                near_is_dtls_server: false,
                has_sctp: false,
                dtls: Some(dtls),
                video_fec: false,
                fec_negotiated: false,
            }),
            worker: Mutex::new(None),
        })
    }

    /// Stops the I/O thread, closes the socket and frees everything (same as dropping).
    /// Called from a callback on the I/O thread, the thread finishes the teardown itself.
    pub fn destroy(self) {
        drop(self);
    }

    /// Sets the preferred video codec ("H265", "HEVC", "H264", or `None` for H.264) used by
    /// `handle_offer`; at most 15 bytes are kept.
    pub fn set_preferred_codec(&self, codec: Option<&str>) {
        let mut api = lock(&self.api);
        api.codec_pref.clear();
        if let Some(c) = codec {
            let b = c.as_bytes();
            api.codec_pref.extend_from_slice(&b[..b.len().min(15)]);
        }
    }

    /// Switches forward error correction for video on or off; set before `handle_offer`.
    /// When on and the offer carries `red`, `ulpfec` and an RTX type for RED (with generic
    /// NACK), every video packet goes out wrapped in RED and ULPFEC packets follow the frames
    /// whenever the measured loss calls for them. Off (the default), nothing changes.
    pub fn set_video_fec(&self, enabled: bool) {
        lock(&self.api).video_fec = enabled;
    }

    /// Share (0..1) of the video bytes currently spent on forward error correction; the
    /// caller lowers the encoder target by it so media plus FEC fit the estimate. 0 without
    /// FEC. `on_rate_target` fires again when it changes noticeably.
    pub fn video_fec_overhead(&self) -> f64 {
        f64::from(self.inner.fec_share_ppm.load(Ordering::Acquire)) / 1e6
    }

    /// Enables or disables strict Tailscale-only ICE/UDP enforcement (100.64.0.0/10 and
    /// fd7a:115c:a1e0::/48); set before `handle_offer`.
    pub fn set_tailscale_only(&self, enabled: bool) {
        self.inner.tailnet_only.store(enabled, Ordering::Release);
    }

    /// Updates the bandwidth estimator bounds (thread-safe); 0 keeps a bound.
    pub fn set_bitrate_limits(&self, min_bps: u32, max_bps: u32) {
        let inner = &self.inner;
        if min_bps > 0 {
            inner.lowest_bps.store(min_bps, Ordering::Release);
        }
        if max_bps > 0 {
            inner.highest_bps.store(max_bps, Ordering::Release);
        }
        inner.limits_changed.store(true, Ordering::Release);
        inner.wake_io_thread();
    }

    /// Parses an SDP offer, starts the ICE/DTLS/SRTP/RTCP I/O thread and returns the SDP
    /// answer, which must be shorter than `answer_limit` bytes (at least 256).
    pub fn handle_offer(
        &self,
        sdp: &[u8],
        host_addresses: &[&str],
        answer_limit: usize,
    ) -> Result<Vec<u8>, RtcError> {
        if host_addresses.is_empty() || answer_limit < 256 {
            return Err(RtcError::InvalidArgument);
        }
        let inner = &self.inner;
        let mut guard = lock(&self.api);
        let api = &mut *guard;
        if api.negotiated {
            return Err(RtcError::AlreadyNegotiated);
        }

        let pref = String::from_utf8_lossy(&api.codec_pref).into_owned();
        let pref = (!pref.is_empty()).then_some(pref.as_str());
        api.offer = parse_offer_preferring(sdp, pref).map_err(|_| RtcError::BadOffer)?;
        let offer = &api.offer;

        if api.server_role_only {
            if offer.far_setup == SetupRole::Passive {
                return Err(RtcError::BadOffer);
            }
            api.near_is_dtls_server = true;
        } else {
            api.near_is_dtls_server = offer.far_setup != SetupRole::Passive;
        }

        let tailnet_only = inner.tailnet_only.load(Ordering::Acquire);
        let mut far_candidates = Vec::new();
        for c in &offer.candidates {
            if far_candidates.len() >= polter_sdp::MAX_CANDIDATES {
                break;
            }
            let Some(raw) = candidate_sockaddr(&c.ip, c.port) else {
                continue;
            };
            if tailnet_only && !crate::is_tailscale_addr(&raw) {
                continue;
            }
            if let Some(norm) = normalize_peer_addr(inner.v4_mapped, &raw) {
                far_candidates.push(norm);
            }
        }

        let mut payload_budget: u16 = if api.mtu > 40 { api.mtu - 20 } else { 1180 };
        if payload_budget > 1180 {
            payload_budget = 1180;
        }
        {
            let mut sender = lock(&inner.video_out);
            sender.init(
                inner.video_source_id,
                offer.video_payload_type,
                payload_budget,
            );
            sender.set_playout_delay(offer.playout_ext);
            sender.set_twcc(offer.transport_cc_ext);
        }
        let audio_out = OutboundStream::new(inner.audio_source_id, offer.audio_payload_type, 1200);

        inner
            .sends_video
            .store(wants_our_video(offer), Ordering::Release);

        if offer.offers_audio && offer.audio_payload_type > 0 {
            inner
                .audio_payload_type
                .store(offer.audio_payload_type, Ordering::Release);
            inner
                .stereo_audio
                .store(offer.stereo_audio, Ordering::Release);
            inner.sends_audio.store(true, Ordering::Release);
        }

        let mut sctp = None;
        if offer.offers_data_channel {
            inner
                .far_message_limit
                .store(far_limit(offer), Ordering::Release);

            let port = if offer.association_port != 0 {
                offer.association_port
            } else {
                5000
            };
            let scfg = SctpConfig {
                near_port: port,
                far_port: port,
                is_initiator: !api.near_is_dtls_server,
            };
            let s = Sctp::create(&scfg, &mut |b: &mut [u8]| random_bytes(b).is_ok())
                .map_err(|_| RtcError::StartFailed)?;
            *lock(&inner.sctp_shared) = Some(s.shared());
            api.has_sctp = true;
            sctp = Some(s);
        }

        // Pre-negotiation bitrate limits apply before the I/O thread starts.
        let floor = inner.lowest_bps.load(Ordering::Acquire);
        let ceiling = inner.highest_bps.load(Ordering::Acquire);
        let mut bwe = Bwe::new(floor, ceiling);
        // Probe padding goes out as RTX with a transport-wide sequence number; without both
        // negotiated there is nothing the viewer would count, so nothing is probed.
        if offer.repair_payload_type == 0
            || inner.repair_source_id == 0
            || !(1..=14).contains(&offer.transport_cc_ext)
        {
            bwe.set_probing(false);
        }
        inner.limits_changed.store(false, Ordering::Release);

        let remote_fp = String::from_utf8_lossy(&offer.far_cert_digest).into_owned();
        let Some(dtls) = api.dtls.as_mut() else {
            return Err(RtcError::StartFailed);
        };
        dtls.start(api.near_is_dtls_server, &remote_fp)
            .map_err(|_| RtcError::StartFailed)?;

        let ap = SdpAnswerParams {
            offer,
            near_user: &inner.near_user,
            near_secret: &inner.near_secret,
            near_cert_digest: &inner.near_cert_digest,
            near_is_dtls_server: api.near_is_dtls_server,
            video_source_id: inner.video_source_id,
            repair_source_id: inner.repair_source_id,
            audio_source_id: inner.audio_source_id,
            with_audio: offer.offers_audio,
            accept_data_channel: offer.offers_data_channel,
            answer_version: api.answer_version,
            near_port: inner.near_port,
            host_addresses,
            with_fec: api.video_fec,
        };
        let answer = write_answer(&ap, answer_limit).map_err(|_| RtcError::AnswerFailed)?;
        let fec_on = ap.negotiates_fec();
        api.fec_negotiated = fec_on;
        if fec_on {
            lock(&inner.video_out).set_red(offer.red_payload_type);
            lock(&inner.fec_out).ulpfec_pt = offer.ulpfec_payload_type;
        }

        {
            let mut st = lock(&inner.counters);
            if fec_on {
                st.red_payload_type = offer.red_payload_type;
                st.ulpfec_payload_type = offer.ulpfec_payload_type;
            }
            st.chosen_codec = offer.chosen_codec;
            st.video_payload_type = offer.video_payload_type;
            st.h264_payload_type = offer.h264_payload_type;
            st.repair_payload_type = offer.repair_payload_type;
            st.transport_cc_ext = offer.transport_cc_ext;
            st.estimate_bps = bwe.allowed_bps;
            st.encoder_bps = bwe.allowed_bps;
            st.h264_profile_level = offer.h264_profile_level.clone();
            st.video_format_params = offer.video_format_params.clone();
        }

        api.negotiated = true;

        let Some(dtls) = api.dtls.take() else {
            return Err(RtcError::StartFailed);
        };
        let mut io = Box::new(Io::new(
            api.offer.clone(),
            dtls,
            sctp,
            far_candidates,
            audio_out,
            bwe,
        ));
        if fec_on {
            io.fec = Some(FecIo::new(
                api.offer.red_payload_type,
                api.offer.ulpfec_payload_type,
                api.offer.red_repair_payload_type,
            ));
        }
        let handle = transport_start_io(inner, io)?;
        *lock(&self.worker) = Some(handle);
        Ok(answer)
    }

    /// Answers an updated offer on the live session (e.g. audio enabled late) without
    /// touching ICE, DTLS, SRTP, SCTP or video state.
    pub fn renegotiate_offer(
        &self,
        sdp: &[u8],
        host_addresses: &[&str],
        answer_limit: usize,
    ) -> Result<Vec<u8>, RtcError> {
        if host_addresses.is_empty() || answer_limit < 256 {
            return Err(RtcError::InvalidArgument);
        }
        let inner = &self.inner;
        let mut guard = lock(&self.api);
        let api = &mut *guard;
        if !api.negotiated || inner.stopping() {
            return Err(RtcError::NotNegotiated);
        }

        let pref_owned;
        let pref: Option<&str> = if api.offer.offers_video {
            Some(if api.offer.chosen_codec == CodecChoice::H265 {
                "H265"
            } else {
                "H264"
            })
        } else if !api.codec_pref.is_empty() {
            pref_owned = String::from_utf8_lossy(&api.codec_pref).into_owned();
            Some(pref_owned.as_str())
        } else {
            None
        };
        let mut update = parse_offer_preferring(sdp, pref).map_err(|_| RtcError::BadOffer)?;

        let cur = &api.offer;
        if update.offers_video
            && cur.offers_video
            && (update.video_media_id != cur.video_media_id
                || update.chosen_codec != cur.chosen_codec
                || update.video_payload_type != cur.video_payload_type
                || (cur.repair_payload_type != 0
                    && update.repair_payload_type != cur.repair_payload_type))
        {
            return Err(RtcError::IncompatibleOffer);
        }

        // Video goes out RED-wrapped once FEC was negotiated: the payload types must stay.
        if api.fec_negotiated
            && update.offers_video
            && (update.red_payload_type != cur.red_payload_type
                || update.ulpfec_payload_type != cur.ulpfec_payload_type
                || update.red_repair_payload_type != cur.red_repair_payload_type)
        {
            return Err(RtcError::IncompatibleOffer);
        }

        // Keep the live video sender's header extensions and feedback.
        update.h264_payload_type = cur.h264_payload_type;
        update.h264_profile_level = cur.h264_profile_level.clone();
        update.video_format_params = cur.video_format_params.clone();
        update.playout_ext = cur.playout_ext;
        update.transport_cc_ext = cur.transport_cc_ext;
        update.feedback_nack = cur.feedback_nack;
        update.feedback_nack_pli = cur.feedback_nack_pli;
        update.feedback_ccm_fir = cur.feedback_ccm_fir;
        update.feedback_transport_cc = cur.feedback_transport_cc;

        api.answer_version = api.answer_version.wrapping_add(1);

        let ap = SdpAnswerParams {
            offer: &update,
            near_user: &inner.near_user,
            near_secret: &inner.near_secret,
            near_cert_digest: &inner.near_cert_digest,
            near_is_dtls_server: api.near_is_dtls_server,
            video_source_id: inner.video_source_id,
            repair_source_id: inner.repair_source_id,
            audio_source_id: inner.audio_source_id,
            with_audio: update.offers_audio,
            accept_data_channel: update.offers_data_channel && api.has_sctp,
            answer_version: api.answer_version,
            near_port: inner.near_port,
            host_addresses,
            with_fec: api.fec_negotiated,
        };
        let answer = write_answer(&ap, answer_limit).map_err(|_| RtcError::AnswerFailed)?;

        if update.offers_data_channel {
            inner
                .far_message_limit
                .store(far_limit(&update), Ordering::Release);
        }

        inner
            .sends_video
            .store(wants_our_video(&update), Ordering::Release);

        if update.offers_audio && update.audio_payload_type > 0 {
            inner
                .audio_payload_type
                .store(update.audio_payload_type, Ordering::Release);
            inner
                .stereo_audio
                .store(update.stereo_audio, Ordering::Release);
            inner.sends_audio.store(true, Ordering::Release);
        } else {
            inner.sends_audio.store(false, Ordering::Release);
            inner.audio_payload_type.store(0, Ordering::Release);
            inner.stereo_audio.store(false, Ordering::Release);
        }

        Ok(answer)
    }

    /// Snapshot of the transport statistics. Thread-safe.
    pub fn get_stats(&self) -> Stats {
        let inner = &self.inner;
        let shared = lock(&inner.sctp_shared).clone();
        let mut out = Stats {
            connected: inner.connected.load(Ordering::Acquire),
            ice_ready: inner.ice_ready.load(Ordering::Acquire),
            dtls_ready: inner.dtls_ready.load(Ordering::Acquire),
            outbox_drops: inner.outbox.drops(),
            audio_payload_type: inner.audio_payload_type.load(Ordering::Acquire),
            sends_audio: inner.sends_audio.load(Ordering::Acquire),
            stereo_audio: inner.stereo_audio.load(Ordering::Acquire),
            association_up: shared.as_ref().is_some_and(|s| s.is_established()),
            channel_open: shared.as_ref().is_some_and(|s| s.is_dc_open()),
            ..Stats::default()
        };

        let st = lock(&inner.counters);
        out.packet_count = st.packet_count;
        out.wire_bytes = st.wire_bytes;
        out.frames_packed = st.frames_packed;
        out.intra_packed = st.intra_packed;
        out.pli_seen = st.pli_seen;
        out.fir_seen = st.fir_seen;
        out.nack_seen = st.nack_seen;
        out.repair_count = st.repair_count;
        out.repair_bytes = st.repair_bytes;
        out.fec_count = st.fec_count;
        out.fec_bytes = st.fec_bytes;
        out.fec_share = f64::from(inner.fec_share_ppm.load(Ordering::Acquire)) / 1e6;
        out.sr_count = st.sr_count;
        out.rr_count = st.rr_count;
        out.opus_count = st.opus_count;
        out.opus_bytes = st.opus_bytes;
        out.round_trip_millis = st.round_trip_millis;
        out.estimate_bps = st.estimate_bps;
        out.encoder_bps = st.encoder_bps;
        out.chosen_codec = st.chosen_codec;
        out.h264_payload_type = st.h264_payload_type;
        out.video_payload_type = st.video_payload_type;
        out.repair_payload_type = st.repair_payload_type;
        out.red_payload_type = st.red_payload_type;
        out.ulpfec_payload_type = st.ulpfec_payload_type;
        out.transport_cc_ext = st.transport_cc_ext;
        out.h264_profile_level = String::from_utf8_lossy(&st.h264_profile_level).into_owned();
        out.video_format_params = String::from_utf8_lossy(&st.video_format_params).into_owned();
        out
    }

    /// Bound local UDP port.
    pub fn near_port(&self) -> u16 {
        self.inner.near_port
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.inner.stop_requested.store(true, Ordering::Release);
        self.inner.wake_io_thread();

        let handle = lock(&self.worker).take();
        if let Some(h) = handle {
            if h.thread().id() == std::thread::current().id() {
                // Destroyed from a callback on the I/O thread: detach; the thread drops the
                // last reference to the shared state when its loop ends.
                self.inner.teardown_detached.store(true, Ordering::Release);
                return;
            }
            let _ = h.join();
        }
    }
}
