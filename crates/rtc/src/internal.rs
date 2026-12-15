//! Session state shared between the API threads and the I/O thread, the I/O-thread-only
//! state, and the engine's sizes.

use std::net::{SocketAddr, UdpSocket};
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use polter_bwe::Bwe;
use polter_dtls::Dtls;
use polter_rtp::{RtcpFirState, RtpSender, Slab, SLAB_SLOT_SIZE};
use polter_sctp::{Sctp, SctpShared};
use polter_sdp::{SdpOffer, VideoCodec};
use polter_srtp::Srtp;
use polter_stun::StunTx;

use crate::platform::WakePipe;
use crate::SessionCallbacks;

/// Outstanding outbound STUN transactions remembered for response matching.
pub(crate) const STUN_TX_RING: usize = 32;
/// Sent-packet history slots kept for NACK / RTX.
pub(crate) const HISTORY_SLOTS: usize = 2048;
/// Mask mapping an RTP sequence number to a history slot.
pub(crate) const HISTORY_MASK: usize = HISTORY_SLOTS - 1;
/// Slots of the priority audio ring.
pub(crate) const AUDIO_RING_SLOTS: u32 = 64;
/// Mask mapping a free-running audio index to a slot.
pub(crate) const AUDIO_RING_MASK: u32 = AUDIO_RING_SLOTS - 1;
/// Bytes of storage per audio slot.
pub(crate) const AUDIO_SLOT_MAX: usize = 1400;

/// Locks `m`, ignoring poisoning (a panicking callback must not wedge the engine).
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One queued Opus packet.
#[repr(C, align(4))]
pub(crate) struct AudioSlot {
    /// Opus payload.
    pub(crate) data: [u8; AUDIO_SLOT_MAX],
    /// Payload length.
    pub(crate) len: u16,
    /// RTP timestamp (48 kHz).
    pub(crate) rtp_ts: u32,
}

impl Default for AudioSlot {
    fn default() -> Self {
        AudioSlot {
            data: [0; AUDIO_SLOT_MAX],
            len: 0,
            rtp_ts: 0,
        }
    }
}

/// An unencrypted sent RTP packet kept for retransmission.
pub(crate) struct RtpHistEntry {
    /// RTP sequence number.
    pub(crate) seq: u16,
    /// Header length including extensions.
    pub(crate) hdr_len: u16,
    /// Payload length.
    pub(crate) payload_len: u16,
    /// Slot holds a packet.
    pub(crate) valid: bool,
    /// Offset of the TWCC sequence number, 0 if none.
    pub(crate) twcc_offset: u8,
    /// Monotonic ms when the packet was first sent.
    pub(crate) send_ms: u64,
    /// Monotonic ms of the last retransmission, 0 if none.
    pub(crate) last_rtx_ms: u64,
    /// Packet bytes.
    pub(crate) data: [u8; SLAB_SLOT_SIZE],
}

impl Default for RtpHistEntry {
    fn default() -> Self {
        RtpHistEntry {
            seq: 0,
            hdr_len: 0,
            payload_len: 0,
            valid: false,
            twcc_offset: 0,
            send_ms: 0,
            last_rtx_ms: 0,
            data: [0; SLAB_SLOT_SIZE],
        }
    }
}

/// Counters and negotiated values guarded by the stats lock.
#[derive(Debug, Default)]
pub(crate) struct StatsState {
    pub(crate) packets_sent: u64,
    pub(crate) bytes_sent: u64,
    pub(crate) frames_sent: u64,
    pub(crate) keyframes_sent: u64,
    pub(crate) pli_count: u64,
    pub(crate) fir_count: u64,
    pub(crate) nack_count: u64,
    pub(crate) retransmitted_packets_sent: u64,
    pub(crate) retransmitted_bytes_sent: u64,
    pub(crate) rtcp_sr_sent: u64,
    pub(crate) rtcp_rr_received: u64,
    pub(crate) audio_packets_sent: u64,
    pub(crate) audio_bytes_sent: u64,
    pub(crate) rtt_ms: f64,
    pub(crate) available_outgoing_bitrate_bps: u32,
    pub(crate) target_bitrate_bps: u32,
    pub(crate) negotiated_codec: VideoCodec,
    pub(crate) negotiated_h264_pt: u8,
    pub(crate) negotiated_video_pt: u8,
    pub(crate) negotiated_rtx_pt: u8,
    pub(crate) negotiated_twcc_ext_id: u8,
    pub(crate) negotiated_profile_level_id: Vec<u8>,
    pub(crate) negotiated_fmtp: Vec<u8>,
}

/// State reachable from every thread: immutable identity, the socket, atomics, and the
/// locked parts (send lock, audio lock, stats lock).
pub(crate) struct Inner {
    pub(crate) callbacks: Box<dyn SessionCallbacks>,

    pub(crate) sock: UdpSocket,
    pub(crate) sock_fd: RawFd,
    pub(crate) is_dual_stack: bool,
    pub(crate) local_port: u16,
    pub(crate) wake: WakePipe,
    pub(crate) tailscale_only: AtomicBool,

    pub(crate) local_ufrag: String,
    pub(crate) local_pwd: String,
    pub(crate) local_fingerprint: String,
    pub(crate) ice_tie_breaker: u64,
    pub(crate) video_ssrc: u32,
    pub(crate) rtx_ssrc: u32,
    pub(crate) audio_ssrc: u32,

    pub(crate) sctp_shared: Mutex<Option<Arc<SctpShared>>>,
    pub(crate) peer_max_dc_msg_size: AtomicU32,
    pub(crate) srtp: Mutex<Option<Arc<Srtp>>>,

    /// The video RTP sender; the send lock of the engine.
    pub(crate) send_lock: Mutex<RtpSender>,
    pub(crate) tx_slab: Slab,

    pub(crate) audio_lock: Mutex<()>,
    pub(crate) audio_ring: Box<[Mutex<AudioSlot>]>,
    pub(crate) audio_head: AtomicU32,
    pub(crate) audio_tail: AtomicU32,
    pub(crate) video_enabled: AtomicBool,
    pub(crate) audio_enabled: AtomicBool,
    pub(crate) audio_pt: AtomicU8,
    pub(crate) audio_stereo: AtomicBool,

    pub(crate) desired_min_bps: AtomicU32,
    pub(crate) desired_max_bps: AtomicU32,
    pub(crate) limits_dirty: AtomicBool,

    pub(crate) stop_flag: AtomicBool,
    pub(crate) destroy_deferred: AtomicBool,

    pub(crate) connected: AtomicBool,
    pub(crate) ice_connected: AtomicBool,
    pub(crate) dtls_connected: AtomicBool,
    pub(crate) dtls_failed: AtomicBool,
    pub(crate) disconnected_notified: AtomicBool,
    pub(crate) last_kf_req_ms: AtomicU64,

    pub(crate) stats_lock: Mutex<StatsState>,
}

impl Inner {
    /// The SRTP context once DTLS completed.
    pub(crate) fn load_srtp(&self) -> Option<Arc<Srtp>> {
        lock(&self.srtp).clone()
    }

    /// True once `destroy` asked the I/O thread to stop.
    pub(crate) fn stopping(&self) -> bool {
        self.stop_flag.load(Ordering::Acquire)
    }
}

/// State only the I/O thread touches once it runs (built by `handle_offer`).
pub(crate) struct Io {
    pub(crate) offer: SdpOffer,
    pub(crate) remote_ufrag: String,
    pub(crate) remote_pwd: String,

    pub(crate) stun_txs: [StunTx; STUN_TX_RING],
    pub(crate) stun_tx_count: usize,
    pub(crate) stun_tx_next: usize,

    pub(crate) remote_candidates: Vec<SocketAddr>,
    pub(crate) remote_addr: Option<SocketAddr>,
    pub(crate) remote_nominated: bool,
    pub(crate) pending_remote_addr: Option<SocketAddr>,
    pub(crate) last_consent_ms: u64,

    pub(crate) dtls: Dtls,
    pub(crate) sctp: Option<Sctp>,

    pub(crate) audio_rtp_sender: RtpSender,
    pub(crate) fir_state: RtcpFirState,

    pub(crate) rtx_seq: u16,
    pub(crate) twcc_seq: u16,
    pub(crate) has_protected_slot: bool,
    pub(crate) protected_slot_idx: u32,
    pub(crate) protected_slot_twcc_seq: u16,
    pub(crate) protected_slot_has_twcc: bool,
    pub(crate) pacer_tokens_bytes: f64,
    pub(crate) pacer_last_us: u64,
    pub(crate) pacer_next_wait_us: u64,
    pub(crate) io_rtt_ms: f64,
    pub(crate) tx_mid_frame: bool,
    pub(crate) tx_mid_frame_ts: u32,
    pub(crate) socket_stall_since_ms: u64,
    pub(crate) bwe: Bwe,
    pub(crate) rtp_history: Box<[RtpHistEntry]>,
}

impl Io {
    /// I/O state for a negotiated offer, with sequence counters at their initial values.
    pub(crate) fn new(
        offer: SdpOffer,
        dtls: Dtls,
        sctp: Option<Sctp>,
        remote_candidates: Vec<SocketAddr>,
        audio_rtp_sender: RtpSender,
        bwe: Bwe,
    ) -> Io {
        let remote_ufrag = String::from_utf8_lossy(&offer.remote_ufrag).into_owned();
        let remote_pwd = String::from_utf8_lossy(&offer.remote_pwd).into_owned();
        let rtp_history: Vec<RtpHistEntry> = (0..HISTORY_SLOTS)
            .map(|_| RtpHistEntry::default())
            .collect();
        Io {
            offer,
            remote_ufrag,
            remote_pwd,
            stun_txs: [StunTx::default(); STUN_TX_RING],
            stun_tx_count: 0,
            stun_tx_next: 0,
            remote_candidates,
            remote_addr: None,
            remote_nominated: false,
            pending_remote_addr: None,
            last_consent_ms: 0,
            dtls,
            sctp,
            audio_rtp_sender,
            fir_state: RtcpFirState::default(),
            rtx_seq: 1,
            twcc_seq: 1,
            has_protected_slot: false,
            protected_slot_idx: 0,
            protected_slot_twcc_seq: 0,
            protected_slot_has_twcc: false,
            pacer_tokens_bytes: 0.0,
            pacer_last_us: 0,
            pacer_next_wait_us: 0,
            io_rtt_ms: 0.0,
            tx_mid_frame: false,
            tx_mid_frame_ts: 0,
            socket_stall_since_ms: 0,
            bwe,
            rtp_history: rtp_history.into_boxed_slice(),
        }
    }
}
