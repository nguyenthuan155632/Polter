//! Session state shared between the API threads and the I/O thread, the I/O-thread-only
//! state, and the engine's sizes.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use polter_bwe::Bwe;
use polter_dtls::Dtls;
use polter_rtp::{FirTracker, OutboundStream, Slab, SLAB_SLOT_SIZE, ULPFEC_MAX_MEDIA};
use polter_sctp::{Sctp, SctpShared};
use polter_sdp::{CodecChoice, SdpOffer};
use polter_srtp::Srtp;
use polter_stun::PendingCheck;

use crate::fec::{FecPlanner, FecWindow, OverheadMeter, ProtectionController};
use crate::platform::{RawSock, WakeSignal};
use crate::SessionCallbacks;

/// Outstanding outbound STUN transactions remembered for response matching.
pub(crate) const CHECK_SLOTS: usize = 32;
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
    pub(crate) rtp_ticks: u32,
}

impl Default for AudioSlot {
    fn default() -> Self {
        AudioSlot {
            data: [0; AUDIO_SLOT_MAX],
            len: 0,
            rtp_ticks: 0,
        }
    }
}

/// An unencrypted sent RTP packet kept for retransmission.
pub(crate) struct HistorySlot {
    /// RTP sequence number.
    pub(crate) seq: u16,
    /// Header length including extensions.
    pub(crate) preamble_len: u16,
    /// Payload length.
    pub(crate) content_len: u16,
    /// Slot holds a packet.
    pub(crate) valid: bool,
    /// Offset of the TWCC sequence number, 0 if none.
    pub(crate) transport_cc_at: u8,
    /// Monotonic ms when the packet was first sent.
    pub(crate) send_millis: u64,
    /// Monotonic ms of the last retransmission, 0 if none.
    pub(crate) repaired_millis: u64,
    /// Packet bytes.
    pub(crate) data: [u8; SLAB_SLOT_SIZE],
}

impl Default for HistorySlot {
    fn default() -> Self {
        HistorySlot {
            seq: 0,
            preamble_len: 0,
            content_len: 0,
            valid: false,
            transport_cc_at: 0,
            send_millis: 0,
            repaired_millis: 0,
            data: [0; SLAB_SLOT_SIZE],
        }
    }
}

/// Counters and negotiated values guarded by the stats lock.
#[derive(Debug, Default)]
pub(crate) struct StatsState {
    pub(crate) packet_count: u64,
    pub(crate) wire_bytes: u64,
    pub(crate) frames_packed: u64,
    pub(crate) intra_packed: u64,
    pub(crate) pli_seen: u64,
    pub(crate) fir_seen: u64,
    pub(crate) nack_seen: u64,
    pub(crate) repair_count: u64,
    pub(crate) repair_bytes: u64,
    pub(crate) fec_count: u64,
    pub(crate) fec_bytes: u64,
    pub(crate) sr_count: u64,
    pub(crate) rr_count: u64,
    pub(crate) opus_count: u64,
    pub(crate) opus_bytes: u64,
    pub(crate) round_trip_millis: f64,
    pub(crate) estimate_bps: u32,
    pub(crate) encoder_bps: u32,
    pub(crate) chosen_codec: CodecChoice,
    pub(crate) h264_payload_type: u8,
    pub(crate) video_payload_type: u8,
    pub(crate) repair_payload_type: u8,
    pub(crate) red_payload_type: u8,
    pub(crate) ulpfec_payload_type: u8,
    pub(crate) transport_cc_ext: u8,
    pub(crate) h264_profile_level: Vec<u8>,
    pub(crate) video_format_params: Vec<u8>,
}

/// State reachable from every thread: immutable identity, the socket, atomics, and the
/// locked parts (send lock, audio lock, stats lock).
pub(crate) struct Inner {
    pub(crate) callbacks: Box<dyn SessionCallbacks>,

    pub(crate) sock: UdpSocket,
    pub(crate) raw_fd: RawSock,
    pub(crate) v4_mapped: bool,
    pub(crate) near_port: u16,
    pub(crate) wake: WakeSignal,
    pub(crate) tailnet_only: AtomicBool,

    pub(crate) near_user: String,
    pub(crate) near_secret: String,
    pub(crate) near_cert_digest: String,
    pub(crate) tie_break: u64,
    pub(crate) video_source_id: u32,
    pub(crate) repair_source_id: u32,
    pub(crate) audio_source_id: u32,

    pub(crate) sctp_shared: Mutex<Option<Arc<SctpShared>>>,
    pub(crate) far_message_limit: AtomicU32,
    pub(crate) srtp: Mutex<Option<Arc<Srtp>>>,

    /// The video RTP sender; the send lock of the engine.
    pub(crate) video_out: Mutex<OutboundStream>,
    pub(crate) outbox: Slab,

    pub(crate) opus_writer: Mutex<()>,
    pub(crate) opus_ring: Box<[Mutex<AudioSlot>]>,
    pub(crate) opus_head: AtomicU32,
    pub(crate) opus_tail: AtomicU32,
    pub(crate) sends_video: AtomicBool,
    pub(crate) sends_audio: AtomicBool,
    pub(crate) audio_payload_type: AtomicU8,
    pub(crate) stereo_audio: AtomicBool,

    /// Producer side of forward error correction; locked only under `video_out`.
    pub(crate) fec_out: Mutex<FecProducer>,
    /// Protection the I/O thread chose (`Protection::pack`), 0 when off.
    pub(crate) fec_rates: AtomicU32,
    /// Share of the video bytes that is FEC, in millionths.
    pub(crate) fec_share_ppm: AtomicU32,

    pub(crate) lowest_bps: AtomicU32,
    pub(crate) highest_bps: AtomicU32,
    pub(crate) limits_changed: AtomicBool,

    pub(crate) stop_requested: AtomicBool,
    pub(crate) teardown_detached: AtomicBool,

    pub(crate) connected: AtomicBool,
    pub(crate) ice_ready: AtomicBool,
    pub(crate) dtls_ready: AtomicBool,
    pub(crate) dtls_broken: AtomicBool,
    pub(crate) gone_reported: AtomicBool,
    pub(crate) intra_asked_millis: AtomicU64,

    pub(crate) counters: Mutex<StatsState>,
}

impl Inner {
    /// The SRTP context once DTLS completed.
    pub(crate) fn load_srtp(&self) -> Option<Arc<Srtp>> {
        lock(&self.srtp).clone()
    }

    /// True once `destroy` asked the I/O thread to stop.
    pub(crate) fn stopping(&self) -> bool {
        self.stop_requested.load(Ordering::Acquire)
    }
}

/// A TX slab slot protected in place but not sent yet (the socket pushed back).
#[derive(Clone, Copy)]
pub(crate) struct SealedSlot {
    /// Slab index of the slot.
    pub(crate) index: u32,
    /// Transport-wide sequence number stamped into it, if it carries one.
    pub(crate) transport_seqno: Option<u16>,
    /// The slot holds an FEC packet.
    pub(crate) is_fec: bool,
}

/// Length of the plan a slot reserved for an FEC packet carries after its RED block header:
/// sequence number base (2), media packets (1), FEC index (1), FEC packets (1).
pub(crate) const FEC_PLAN_LEN: usize = 5;

/// Forward error correction state of the packetizing threads.
#[derive(Default)]
pub(crate) struct FecProducer {
    /// ULPFEC payload type, 0 while FEC is not negotiated.
    pub(crate) ulpfec_pt: u8,
    /// Groups frames into protected windows.
    pub(crate) planner: FecPlanner,
    /// Windows closed by the last frame (reused buffer).
    pub(crate) windows: Vec<FecWindow>,
}

/// Forward error correction state of the I/O thread, present when FEC is negotiated.
pub(crate) struct FecIo {
    /// RED payload type of every video packet.
    pub(crate) red_pt: u8,
    /// ULPFEC payload type inside RED.
    pub(crate) ulpfec_pt: u8,
    /// RTX payload type for RED packets.
    pub(crate) red_repair_pt: u8,
    /// Chooses the protection.
    pub(crate) controller: ProtectionController,
    /// Measures the FEC share of the video bytes.
    pub(crate) meter: OverheadMeter,
    /// FEC share last announced through `on_rate_target`.
    pub(crate) announced_share: f64,
    /// Plain (RED-stripped) copies of the protected packets while an FEC packet is built.
    pub(crate) scratch: Vec<[u8; SLAB_SLOT_SIZE]>,
}

impl FecIo {
    /// FEC state for the negotiated payload types.
    pub(crate) fn new(red_pt: u8, ulpfec_pt: u8, red_repair_pt: u8) -> FecIo {
        FecIo {
            red_pt,
            ulpfec_pt,
            red_repair_pt,
            controller: ProtectionController::default(),
            meter: OverheadMeter::default(),
            announced_share: 0.0,
            scratch: vec![[0u8; SLAB_SLOT_SIZE]; ULPFEC_MAX_MEDIA],
        }
    }
}

/// Token bucket of the video pacer.
#[derive(Default)]
pub(crate) struct Pacer {
    /// Bytes that may still be sent; negative while in debt.
    pub(crate) tokens: f64,
    /// Monotonic microseconds of the last refill, 0 before the first.
    pub(crate) refilled_micros: u64,
    /// Microseconds the I/O loop should wait for tokens, 0 when not throttled.
    pub(crate) wait_micros: u64,
}

impl Pacer {
    /// Adds the tokens earned at `pace_bps` since the last refill (at most 50 ms worth),
    /// capped at the bucket `depth`; the first refill fills the bucket.
    pub(crate) fn refill(&mut self, now_micros: u64, pace_bps: f64, depth: f64) {
        if self.refilled_micros == 0 {
            self.refilled_micros = now_micros;
            self.tokens = depth;
        }
        let elapsed = now_micros.saturating_sub(self.refilled_micros).min(50_000);
        self.refilled_micros = now_micros;
        self.tokens = (self.tokens + (pace_bps / 8.0) * (elapsed as f64 / 1e6)).min(depth);
    }
}

/// State only the I/O thread touches once it runs (built by `handle_offer`).
pub(crate) struct Io {
    pub(crate) offer: SdpOffer,
    pub(crate) far_user: String,
    pub(crate) far_secret: String,

    pub(crate) checks: [PendingCheck; CHECK_SLOTS],
    pub(crate) check_count: usize,
    pub(crate) check_cursor: usize,

    pub(crate) far_candidates: Vec<SocketAddr>,
    pub(crate) peer: Option<SocketAddr>,
    pub(crate) peer_nominated: bool,
    pub(crate) standby_peer: Option<SocketAddr>,
    pub(crate) consent_millis: u64,

    pub(crate) dtls: Dtls,
    pub(crate) sctp: Option<Sctp>,

    pub(crate) audio_out: OutboundStream,
    pub(crate) fir_tracker: FirTracker,

    pub(crate) repair_seqno: u16,
    pub(crate) transport_seqno: u16,
    /// The slab slot at the head that is already SRTP-protected, if any.
    pub(crate) sealed: Option<SealedSlot>,
    pub(crate) pacer: Pacer,
    pub(crate) path_rtt_millis: f64,
    pub(crate) in_frame: bool,
    pub(crate) frame_ticks: u32,
    /// RTP sequence number of the last video packet sent, valid once `sent_media` is set.
    pub(crate) last_media_seq: u16,
    pub(crate) sent_media: bool,
    /// Rotates probe padding over the most recent video packets.
    pub(crate) padding_cursor: u16,
    pub(crate) stalled_since_millis: u64,
    pub(crate) bwe: Bwe,
    pub(crate) history: Box<[HistorySlot]>,
    /// Forward error correction, when negotiated and switched on.
    pub(crate) fec: Option<FecIo>,
}

impl Io {
    /// I/O state for a negotiated offer, with sequence counters at their initial values.
    pub(crate) fn new(
        offer: SdpOffer,
        dtls: Dtls,
        sctp: Option<Sctp>,
        far_candidates: Vec<SocketAddr>,
        audio_out: OutboundStream,
        bwe: Bwe,
    ) -> Io {
        let far_user = String::from_utf8_lossy(&offer.far_user).into_owned();
        let far_secret = String::from_utf8_lossy(&offer.far_secret).into_owned();
        let history: Vec<HistorySlot> =
            (0..HISTORY_SLOTS).map(|_| HistorySlot::default()).collect();
        Io {
            offer,
            far_user,
            far_secret,
            checks: [PendingCheck::default(); CHECK_SLOTS],
            check_count: 0,
            check_cursor: 0,
            far_candidates,
            peer: None,
            peer_nominated: false,
            standby_peer: None,
            consent_millis: 0,
            dtls,
            sctp,
            audio_out,
            fir_tracker: FirTracker::default(),
            repair_seqno: 1,
            transport_seqno: 1,
            sealed: None,
            pacer: Pacer::default(),
            path_rtt_millis: 0.0,
            in_frame: false,
            frame_ticks: 0,
            last_media_seq: 0,
            sent_media: false,
            padding_cursor: 0,
            stalled_since_millis: 0,
            bwe,
            history: history.into_boxed_slice(),
            fec: None,
        }
    }

    /// RTX payload type for retransmissions and probe padding: the one for RED while video
    /// goes out RED-wrapped, else the one for the codec (0 without RTX).
    pub(crate) fn repair_type(&self) -> u8 {
        match &self.fec {
            Some(f) => f.red_repair_pt,
            None => self.offer.repair_payload_type,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Pacer;

    #[test]
    fn first_refill_fills_the_bucket() {
        let mut p = Pacer::default();
        p.refill(1_000, 8_000_000.0, 5_000.0);
        assert_eq!(p.tokens, 5_000.0);
        assert_eq!(p.refilled_micros, 1_000);
    }

    #[test]
    fn refill_earns_at_the_pace_and_caps_at_depth() {
        let mut p = Pacer {
            tokens: -1_000.0,
            refilled_micros: 1_000,
            wait_micros: 0,
        };
        // 8 Mbps = 1 byte per microsecond: 1 ms earns 1000 bytes.
        p.refill(2_000, 8_000_000.0, 50_000.0);
        assert_eq!(p.tokens, 0.0);
        assert_eq!(p.refilled_micros, 2_000);
        // A long gap only counts 50 ms, and the bucket never exceeds its depth.
        p.refill(10_000_000, 8_000_000.0, 20_000.0);
        assert_eq!(p.tokens, 20_000.0);
        p.tokens = -60_000.0;
        p.refill(20_000_000, 8_000_000.0, 100_000.0);
        assert_eq!(p.tokens, -10_000.0);
    }
}
