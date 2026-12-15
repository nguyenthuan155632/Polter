//! Public API of the engine: configuration and callbacks, session creation and teardown,
//! offer handling and renegotiation, bitrate limits and statistics.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use polter_bwe::Bwe;
use polter_dtls::Dtls;
use polter_rtp::{RtpSender, Slab};
use polter_sctp::{Sctp, SctpConfig, SctpError};
use polter_sdp::{
    sdp_generate_answer, sdp_parse_offer_ex, SdpAnswerParams, SdpDirection, SdpOffer, SetupRole,
    VideoCodec,
};
use polter_srtp::{random_bytes, srtp_global_init};

use crate::internal::{lock, AudioSlot, Inner, Io, StatsState, AUDIO_RING_SLOTS};
use crate::platform::{create_udp_socket, WakePipe};
use crate::transport::{candidate_sockaddr, normalize_peer_addr, transport_start_io};
use crate::SCTP_MAX_MSG_SIZE;

/// Event sink of a session. Methods run on the I/O thread (`on_request_keyframe` also on the
/// thread calling `send_video_frame_ex`); none of them is called once teardown started.
pub trait SessionCallbacks: Send + Sync {
    /// ICE and DTLS completed; media can flow.
    fn on_connected(&self) {}
    /// The peer went away (DTLS close or failure, consent expiry, STUN 403); fires once.
    fn on_disconnected(&self) {}
    /// The encoder should produce a keyframe (rate-limited to one per 300 ms).
    fn on_request_keyframe(&self) {}
    /// New target bitrate from the bandwidth estimator.
    fn on_target_bitrate(&self, _bitrate_bps: u32) {}
    /// The viewer opened a data channel with this label.
    fn on_datachannel_open(&self, _label: &str) {}
    /// A data-channel message arrived.
    fn on_datachannel_message(&self, _data: &[u8]) {}
}

/// Callbacks that ignore every event.
struct NoCallbacks;

impl SessionCallbacks for NoCallbacks {}

/// Session configuration; zero values select the defaults.
pub struct SessionConfig {
    /// Event sink.
    pub callbacks: Box<dyn SessionCallbacks>,
    /// Highest target bitrate (0 = 25 Mbps).
    pub max_bitrate_bps: u32,
    /// Lowest target bitrate (0 = 300 kbps).
    pub min_bitrate_bps: u32,
    /// Path MTU used to size RTP payloads (0 = 1200).
    pub mtu: u16,
    /// Accept only Tailscale peers (100.64.0.0/10, fd7a:115c:a1e0::/48).
    pub tailscale_only: bool,
    /// Refuse offers with `a=setup:passive` (the size-optimized server-only DTLS build).
    pub dtls_server_only: bool,
}

impl Default for SessionConfig {
    fn default() -> Self {
        SessionConfig {
            callbacks: Box::new(NoCallbacks),
            max_bitrate_bps: 0,
            min_bitrate_bps: 0,
            mtu: 0,
            tailscale_only: false,
            dtls_server_only: false,
        }
    }
}

impl fmt::Debug for SessionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionConfig")
            .field("max_bitrate_bps", &self.max_bitrate_bps)
            .field("min_bitrate_bps", &self.min_bitrate_bps)
            .field("mtu", &self.mtu)
            .field("tailscale_only", &self.tailscale_only)
            .field("dtls_server_only", &self.dtls_server_only)
            .finish_non_exhaustive()
    }
}

/// One encoded video frame.
#[derive(Debug, Clone, Copy)]
pub struct VideoFrame<'a> {
    /// H.264 or H.265.
    pub codec: VideoCodec,
    /// Access unit bytes.
    pub data: &'a [u8],
    /// True for 4-byte big-endian length prefixes (AVCC/HVCC), false for Annex B.
    pub is_avcc: bool,
    /// RTP timestamp (90 kHz).
    pub rtp_timestamp_90khz: u32,
    /// Keyframe: parameter sets are sent first when given.
    pub is_keyframe: bool,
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
    pub ice_connected: bool,
    /// DTLS handshake completed and not failed.
    pub dtls_connected: bool,
    /// RTP packets sent (video and RTX).
    pub packets_sent: u64,
    /// Bytes sent (video and RTX, SRTP size).
    pub bytes_sent: u64,
    /// Video frames packetized.
    pub frames_sent: u64,
    /// Keyframes packetized.
    pub keyframes_sent: u64,
    /// PLIs received.
    pub pli_count: u64,
    /// FIRs received.
    pub fir_count: u64,
    /// NACK packets received.
    pub nack_count: u64,
    /// RTX packets sent.
    pub retransmitted_packets_sent: u64,
    /// RTX bytes sent.
    pub retransmitted_bytes_sent: u64,
    /// RTCP sender reports sent.
    pub rtcp_sr_sent: u64,
    /// RTCP receiver reports received.
    pub rtcp_rr_received: u64,
    /// Packets dropped from the TX slab.
    pub slab_drops: u64,
    /// Audio packets sent.
    pub audio_packets_sent: u64,
    /// Audio bytes sent (SRTP size).
    pub audio_bytes_sent: u64,
    /// Round-trip time (ms), 0 until measured.
    pub rtt_ms: f64,
    /// Bandwidth estimate (bps).
    pub available_outgoing_bitrate_bps: u32,
    /// Encoder target (bps).
    pub target_bitrate_bps: u32,
    /// Negotiated video codec.
    pub negotiated_codec: VideoCodec,
    /// H.264 payload type (0 for H.265).
    pub negotiated_h264_pt: u8,
    /// Video payload type.
    pub negotiated_video_pt: u8,
    /// RTX payload type (0 without RTX).
    pub negotiated_rtx_pt: u8,
    /// Transport-wide-cc header extension id (0 without).
    pub negotiated_twcc_ext_id: u8,
    /// Opus payload type (0 without audio).
    pub negotiated_audio_pt: u8,
    /// Audio is negotiated.
    pub audio_enabled: bool,
    /// Stereo Opus was offered.
    pub audio_stereo: bool,
    /// The SCTP association is established.
    pub sctp_connected: bool,
    /// A data channel is open.
    pub datachannel_open: bool,
    /// Negotiated H.264 profile-level-id.
    pub negotiated_profile_level_id: String,
    /// Raw fmtp of the negotiated video payload type.
    pub negotiated_fmtp: String,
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
    /// The answer does not fit `answer_cap` (-5).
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
    dtls_server_only: bool,
    preferred_codec: Vec<u8>,
    sdp_version: u32,
    offer: SdpOffer,
    has_offer: bool,
    local_is_dtls_server: bool,
    has_sctp: bool,
    dtls: Option<Dtls>,
}

/// A WebRTC host session: one UDP socket, one viewer, one I/O thread.
pub struct Session {
    pub(crate) inner: Arc<Inner>,
    api: Mutex<ApiState>,
    io_thread: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("local_port", &self.inner.local_port)
            .finish_non_exhaustive()
    }
}

fn random_alnum(count: usize) -> Option<String> {
    const K_CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let n = count.min(64);
    let mut raw = [0u8; 64];
    random_bytes(&mut raw[..n]).ok()?;
    Some(
        raw[..n]
            .iter()
            .map(|&b| char::from(K_CHARS[usize::from(b) % K_CHARS.len()]))
            .collect(),
    )
}

fn random_u32() -> Option<u32> {
    let mut b = [0u8; 4];
    random_bytes(&mut b).ok()?;
    Some(u32::from_ne_bytes(b))
}

fn offer_video_send_enabled(offer: &SdpOffer) -> bool {
    if !offer.has_video {
        return false;
    }
    match offer.video_mline_idx.and_then(|i| offer.msections.get(i)) {
        Some(m) => matches!(m.direction, SdpDirection::Recvonly | SdpDirection::Sendrecv),
        None => false,
    }
}

fn peer_max_dc(offer: &SdpOffer) -> u32 {
    let max_dc = if offer.max_message_size != 0 {
        offer.max_message_size
    } else {
        65536
    };
    max_dc.min(SCTP_MAX_MSG_SIZE)
}

impl Session {
    /// Creates a session: binds a non-blocking ephemeral dual-stack UDP socket, generates an
    /// ephemeral self-signed ECDSA P-256 DTLS certificate and the ICE credentials and SSRCs,
    /// and allocates the packet slabs. The I/O thread starts with `handle_offer`.
    pub fn create(config: SessionConfig) -> Result<Session, RtcError> {
        srtp_global_init().map_err(|_| RtcError::CreateFailed)?;

        let mtu = if config.mtu == 0 { 1200 } else { config.mtu };
        let max_bitrate_bps = if config.max_bitrate_bps == 0 {
            25_000_000
        } else {
            config.max_bitrate_bps
        };
        let min_bitrate_bps = if config.min_bitrate_bps == 0 {
            300_000
        } else {
            config.min_bitrate_bps
        };

        let dtls = Dtls::create().map_err(|_| RtcError::CreateFailed)?;
        let bound = create_udp_socket().ok_or(RtcError::CreateFailed)?;
        let wake = WakePipe::new().ok_or(RtcError::CreateFailed)?;

        let local_ufrag = random_alnum(8).ok_or(RtcError::CreateFailed)?;
        let local_pwd = random_alnum(24).ok_or(RtcError::CreateFailed)?;
        let mut tb = [0u8; 8];
        random_bytes(&mut tb).map_err(|_| RtcError::CreateFailed)?;
        let ice_tie_breaker = u64::from_ne_bytes(tb);
        let mut video_ssrc = random_u32().ok_or(RtcError::CreateFailed)?;
        let mut rtx_ssrc = random_u32().ok_or(RtcError::CreateFailed)?;
        let mut audio_ssrc = random_u32().ok_or(RtcError::CreateFailed)?;
        if video_ssrc == 0 {
            video_ssrc = 0x5441_494C;
        }
        if rtx_ssrc == 0 || rtx_ssrc == video_ssrc {
            rtx_ssrc = video_ssrc ^ 0xA5A5_5A5A;
            if rtx_ssrc == 0 {
                rtx_ssrc = 0x5254_5801;
            }
        }
        if audio_ssrc == 0 || audio_ssrc == video_ssrc || audio_ssrc == rtx_ssrc {
            audio_ssrc = video_ssrc ^ 0x4155_4449;
            if audio_ssrc == 0 || audio_ssrc == video_ssrc || audio_ssrc == rtx_ssrc {
                audio_ssrc = 0x4155_4401;
            }
        }

        let audio_ring: Vec<Mutex<AudioSlot>> = (0..AUDIO_RING_SLOTS)
            .map(|_| Mutex::new(AudioSlot::default()))
            .collect();

        let inner = Inner {
            callbacks: config.callbacks,
            sock: bound.sock,
            sock_fd: bound.fd,
            is_dual_stack: bound.is_dual_stack,
            local_port: bound.local_port,
            wake,
            tailscale_only: AtomicBool::new(config.tailscale_only),
            local_ufrag,
            local_pwd,
            local_fingerprint: dtls.fingerprint().to_owned(),
            ice_tie_breaker,
            video_ssrc,
            rtx_ssrc,
            audio_ssrc,
            sctp_shared: Mutex::new(None),
            peer_max_dc_msg_size: AtomicU32::new(65536),
            srtp: Mutex::new(None),
            send_lock: Mutex::new(RtpSender::default()),
            tx_slab: Slab::new(),
            audio_lock: Mutex::new(()),
            audio_ring: audio_ring.into_boxed_slice(),
            audio_head: AtomicU32::new(0),
            audio_tail: AtomicU32::new(0),
            video_enabled: AtomicBool::new(false),
            audio_enabled: AtomicBool::new(false),
            audio_pt: AtomicU8::new(0),
            audio_stereo: AtomicBool::new(false),
            desired_min_bps: AtomicU32::new(min_bitrate_bps),
            desired_max_bps: AtomicU32::new(max_bitrate_bps),
            limits_dirty: AtomicBool::new(false),
            stop_flag: AtomicBool::new(false),
            destroy_deferred: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            ice_connected: AtomicBool::new(false),
            dtls_connected: AtomicBool::new(false),
            dtls_failed: AtomicBool::new(false),
            disconnected_notified: AtomicBool::new(false),
            last_kf_req_ms: AtomicU64::new(0),
            stats_lock: Mutex::new(StatsState::default()),
        };

        Ok(Session {
            inner: Arc::new(inner),
            api: Mutex::new(ApiState {
                mtu,
                dtls_server_only: config.dtls_server_only,
                preferred_codec: Vec::new(),
                sdp_version: 2,
                offer: SdpOffer::default(),
                has_offer: false,
                local_is_dtls_server: false,
                has_sctp: false,
                dtls: Some(dtls),
            }),
            io_thread: Mutex::new(None),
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
        api.preferred_codec.clear();
        if let Some(c) = codec {
            let b = c.as_bytes();
            api.preferred_codec.extend_from_slice(&b[..b.len().min(15)]);
        }
    }

    /// Enables or disables strict Tailscale-only ICE/UDP enforcement (100.64.0.0/10 and
    /// fd7a:115c:a1e0::/48); set before `handle_offer`.
    pub fn set_tailscale_only(&self, enabled: bool) {
        self.inner.tailscale_only.store(enabled, Ordering::Release);
    }

    /// Updates the bandwidth estimator bounds (thread-safe); 0 keeps a bound.
    pub fn set_bitrate_limits(&self, min_bps: u32, max_bps: u32) {
        let inner = &self.inner;
        if min_bps > 0 {
            inner.desired_min_bps.store(min_bps, Ordering::Release);
        }
        if max_bps > 0 {
            inner.desired_max_bps.store(max_bps, Ordering::Release);
        }
        inner.limits_dirty.store(true, Ordering::Release);
        inner.wake_io_thread();
    }

    /// Parses an SDP offer, starts the ICE/DTLS/SRTP/RTCP I/O thread and returns the SDP
    /// answer, which must be shorter than `answer_cap` bytes (at least 256).
    pub fn handle_offer(
        &self,
        offer_sdp: &[u8],
        host_ips: &[&str],
        answer_cap: usize,
    ) -> Result<Vec<u8>, RtcError> {
        if host_ips.is_empty() || answer_cap < 256 {
            return Err(RtcError::InvalidArgument);
        }
        let inner = &self.inner;
        let mut guard = lock(&self.api);
        let api = &mut *guard;
        if api.has_offer {
            return Err(RtcError::AlreadyNegotiated);
        }

        let pref = String::from_utf8_lossy(&api.preferred_codec).into_owned();
        let pref = (!pref.is_empty()).then_some(pref.as_str());
        api.offer = sdp_parse_offer_ex(offer_sdp, pref).map_err(|_| RtcError::BadOffer)?;
        let offer = &api.offer;

        if api.dtls_server_only {
            if offer.remote_setup == SetupRole::Passive {
                return Err(RtcError::BadOffer);
            }
            api.local_is_dtls_server = true;
        } else {
            api.local_is_dtls_server = offer.remote_setup != SetupRole::Passive;
        }

        let tailscale_only = inner.tailscale_only.load(Ordering::Acquire);
        let mut remote_candidates = Vec::new();
        for c in &offer.candidates {
            if remote_candidates.len() >= polter_sdp::MAX_CANDIDATES {
                break;
            }
            let Some(raw) = candidate_sockaddr(&c.ip, c.port) else {
                continue;
            };
            if tailscale_only && !crate::is_tailscale_addr(&raw) {
                continue;
            }
            if let Some(norm) = normalize_peer_addr(inner.is_dual_stack, &raw) {
                remote_candidates.push(norm);
            }
        }

        let mut max_payload: u16 = if api.mtu > 40 { api.mtu - 20 } else { 1180 };
        if max_payload > 1180 {
            max_payload = 1180;
        }
        {
            let mut sender = lock(&inner.send_lock);
            sender.init(inner.video_ssrc, offer.video_pt, max_payload);
            sender.set_playout_delay(offer.playout_delay_ext_id);
            sender.set_twcc(offer.twcc_ext_id);
        }
        let audio_rtp_sender = RtpSender::new(inner.audio_ssrc, offer.audio_pt, 1200);

        inner
            .video_enabled
            .store(offer_video_send_enabled(offer), Ordering::Release);

        if offer.has_audio && offer.audio_pt > 0 {
            inner.audio_pt.store(offer.audio_pt, Ordering::Release);
            inner
                .audio_stereo
                .store(offer.audio_stereo, Ordering::Release);
            inner.audio_enabled.store(true, Ordering::Release);
        }

        let mut sctp = None;
        if offer.has_application {
            inner
                .peer_max_dc_msg_size
                .store(peer_max_dc(offer), Ordering::Release);

            let port = if offer.sctp_port != 0 {
                offer.sctp_port
            } else {
                5000
            };
            let scfg = SctpConfig {
                local_port: port,
                remote_port: port,
                is_client: !api.local_is_dtls_server,
            };
            let s = Sctp::create(&scfg, &mut |b: &mut [u8]| random_bytes(b).is_ok())
                .map_err(|_| RtcError::StartFailed)?;
            *lock(&inner.sctp_shared) = Some(s.shared());
            api.has_sctp = true;
            sctp = Some(s);
        }

        // Pre-negotiation bitrate limits apply before the I/O thread starts.
        let init_min = inner.desired_min_bps.load(Ordering::Acquire);
        let init_max = inner.desired_max_bps.load(Ordering::Acquire);
        let bwe = Bwe::new(init_min, init_max);
        inner.limits_dirty.store(false, Ordering::Release);

        let remote_fp = String::from_utf8_lossy(&offer.remote_fingerprint).into_owned();
        let Some(dtls) = api.dtls.as_mut() else {
            return Err(RtcError::StartFailed);
        };
        dtls.start(api.local_is_dtls_server, &remote_fp)
            .map_err(|_| RtcError::StartFailed)?;

        let ap = SdpAnswerParams {
            offer,
            local_ufrag: &inner.local_ufrag,
            local_pwd: &inner.local_pwd,
            local_fingerprint: &inner.local_fingerprint,
            local_is_dtls_server: api.local_is_dtls_server,
            video_ssrc: inner.video_ssrc,
            rtx_ssrc: inner.rtx_ssrc,
            audio_ssrc: inner.audio_ssrc,
            accept_audio: offer.has_audio,
            accept_application: offer.has_application,
            sdp_version: api.sdp_version,
            local_port: inner.local_port,
            host_ips,
        };
        let answer = sdp_generate_answer(&ap, answer_cap).map_err(|_| RtcError::AnswerFailed)?;

        {
            let mut st = lock(&inner.stats_lock);
            st.negotiated_codec = offer.video_codec;
            st.negotiated_video_pt = offer.video_pt;
            st.negotiated_h264_pt = offer.h264_pt;
            st.negotiated_rtx_pt = offer.rtx_pt;
            st.negotiated_twcc_ext_id = offer.twcc_ext_id;
            st.available_outgoing_bitrate_bps = bwe.target_bps;
            st.target_bitrate_bps = bwe.target_bps;
            st.negotiated_profile_level_id = offer.h264_profile_level_id.clone();
            st.negotiated_fmtp = offer.video_fmtp.clone();
        }

        api.has_offer = true;

        let Some(dtls) = api.dtls.take() else {
            return Err(RtcError::StartFailed);
        };
        let io = Box::new(Io::new(
            api.offer.clone(),
            dtls,
            sctp,
            remote_candidates,
            audio_rtp_sender,
            bwe,
        ));
        let handle = transport_start_io(inner, io)?;
        *lock(&self.io_thread) = Some(handle);
        Ok(answer)
    }

    /// Answers an updated offer on the live session (e.g. audio enabled late) without
    /// touching ICE, DTLS, SRTP, SCTP or video state.
    pub fn renegotiate_offer(
        &self,
        offer_sdp: &[u8],
        host_ips: &[&str],
        answer_cap: usize,
    ) -> Result<Vec<u8>, RtcError> {
        if host_ips.is_empty() || answer_cap < 256 {
            return Err(RtcError::InvalidArgument);
        }
        let inner = &self.inner;
        let mut guard = lock(&self.api);
        let api = &mut *guard;
        if !api.has_offer || inner.stopping() {
            return Err(RtcError::NotNegotiated);
        }

        let pref_owned;
        let pref: Option<&str> = if api.offer.has_video {
            Some(if api.offer.video_codec == VideoCodec::H265 {
                "H265"
            } else {
                "H264"
            })
        } else if !api.preferred_codec.is_empty() {
            pref_owned = String::from_utf8_lossy(&api.preferred_codec).into_owned();
            Some(pref_owned.as_str())
        } else {
            None
        };
        let mut new_offer = sdp_parse_offer_ex(offer_sdp, pref).map_err(|_| RtcError::BadOffer)?;

        let cur = &api.offer;
        if new_offer.has_video
            && cur.has_video
            && (new_offer.video_mid != cur.video_mid
                || new_offer.video_codec != cur.video_codec
                || new_offer.video_pt != cur.video_pt
                || (cur.rtx_pt != 0 && new_offer.rtx_pt != cur.rtx_pt))
        {
            return Err(RtcError::IncompatibleOffer);
        }

        // Keep the live video sender's header extensions and feedback.
        new_offer.h264_pt = cur.h264_pt;
        new_offer.h264_profile_level_id = cur.h264_profile_level_id.clone();
        new_offer.video_fmtp = cur.video_fmtp.clone();
        new_offer.playout_delay_ext_id = cur.playout_delay_ext_id;
        new_offer.twcc_ext_id = cur.twcc_ext_id;
        new_offer.fb_nack = cur.fb_nack;
        new_offer.fb_nack_pli = cur.fb_nack_pli;
        new_offer.fb_ccm_fir = cur.fb_ccm_fir;
        new_offer.fb_transport_cc = cur.fb_transport_cc;

        api.sdp_version = api.sdp_version.wrapping_add(1);

        let ap = SdpAnswerParams {
            offer: &new_offer,
            local_ufrag: &inner.local_ufrag,
            local_pwd: &inner.local_pwd,
            local_fingerprint: &inner.local_fingerprint,
            local_is_dtls_server: api.local_is_dtls_server,
            video_ssrc: inner.video_ssrc,
            rtx_ssrc: inner.rtx_ssrc,
            audio_ssrc: inner.audio_ssrc,
            accept_audio: new_offer.has_audio,
            accept_application: new_offer.has_application && api.has_sctp,
            sdp_version: api.sdp_version,
            local_port: inner.local_port,
            host_ips,
        };
        let answer = sdp_generate_answer(&ap, answer_cap).map_err(|_| RtcError::AnswerFailed)?;

        if new_offer.has_application {
            inner
                .peer_max_dc_msg_size
                .store(peer_max_dc(&new_offer), Ordering::Release);
        }

        inner
            .video_enabled
            .store(offer_video_send_enabled(&new_offer), Ordering::Release);

        if new_offer.has_audio && new_offer.audio_pt > 0 {
            inner.audio_pt.store(new_offer.audio_pt, Ordering::Release);
            inner
                .audio_stereo
                .store(new_offer.audio_stereo, Ordering::Release);
            inner.audio_enabled.store(true, Ordering::Release);
        } else {
            inner.audio_enabled.store(false, Ordering::Release);
            inner.audio_pt.store(0, Ordering::Release);
            inner.audio_stereo.store(false, Ordering::Release);
        }

        Ok(answer)
    }

    /// Snapshot of the transport statistics. Thread-safe.
    pub fn get_stats(&self) -> Stats {
        let inner = &self.inner;
        let shared = lock(&inner.sctp_shared).clone();
        let mut out = Stats {
            connected: inner.connected.load(Ordering::Acquire),
            ice_connected: inner.ice_connected.load(Ordering::Acquire),
            dtls_connected: inner.dtls_connected.load(Ordering::Acquire),
            slab_drops: inner.tx_slab.drops(),
            negotiated_audio_pt: inner.audio_pt.load(Ordering::Acquire),
            audio_enabled: inner.audio_enabled.load(Ordering::Acquire),
            audio_stereo: inner.audio_stereo.load(Ordering::Acquire),
            sctp_connected: shared.as_ref().is_some_and(|s| s.is_established()),
            datachannel_open: shared.as_ref().is_some_and(|s| s.is_dc_open()),
            ..Stats::default()
        };

        let st = lock(&inner.stats_lock);
        out.packets_sent = st.packets_sent;
        out.bytes_sent = st.bytes_sent;
        out.frames_sent = st.frames_sent;
        out.keyframes_sent = st.keyframes_sent;
        out.pli_count = st.pli_count;
        out.fir_count = st.fir_count;
        out.nack_count = st.nack_count;
        out.retransmitted_packets_sent = st.retransmitted_packets_sent;
        out.retransmitted_bytes_sent = st.retransmitted_bytes_sent;
        out.rtcp_sr_sent = st.rtcp_sr_sent;
        out.rtcp_rr_received = st.rtcp_rr_received;
        out.audio_packets_sent = st.audio_packets_sent;
        out.audio_bytes_sent = st.audio_bytes_sent;
        out.rtt_ms = st.rtt_ms;
        out.available_outgoing_bitrate_bps = st.available_outgoing_bitrate_bps;
        out.target_bitrate_bps = st.target_bitrate_bps;
        out.negotiated_codec = st.negotiated_codec;
        out.negotiated_h264_pt = st.negotiated_h264_pt;
        out.negotiated_video_pt = st.negotiated_video_pt;
        out.negotiated_rtx_pt = st.negotiated_rtx_pt;
        out.negotiated_twcc_ext_id = st.negotiated_twcc_ext_id;
        out.negotiated_profile_level_id =
            String::from_utf8_lossy(&st.negotiated_profile_level_id).into_owned();
        out.negotiated_fmtp = String::from_utf8_lossy(&st.negotiated_fmtp).into_owned();
        out
    }

    /// Bound local UDP port.
    pub fn local_port(&self) -> u16 {
        self.inner.local_port
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.inner.stop_flag.store(true, Ordering::Release);
        self.inner.wake_io_thread();

        let handle = lock(&self.io_thread).take();
        if let Some(h) = handle {
            if h.thread().id() == std::thread::current().id() {
                // Destroyed from a callback on the I/O thread: detach; the thread drops the
                // last reference to the shared state when its loop ends.
                self.inner.destroy_deferred.store(true, Ordering::Release);
                return;
            }
            let _ = h.join();
        }
    }
}
