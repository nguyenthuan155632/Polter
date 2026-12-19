//! RTP packetization (H.264 / HEVC), RTX, RTCP SR building and compound RTCP parsing.

use std::sync::atomic::{AtomicU32, Ordering};

use crate::RtpError;

/// Length of the fixed RTP header.
pub const FIXED_HEADER_LEN: usize = 12;
/// Seconds between the NTP epoch (1900) and the Unix epoch (1970).
pub const NTP_EPOCH_OFFSET: u64 = 2_208_988_800;
/// Most NACKed sequence numbers one parse reports.
pub const MAX_NACK_SEQS: usize = 256;

pub(crate) fn be16(p: &[u8]) -> u16 {
    u16::from_be_bytes([p[0], p[1]])
}

pub(crate) fn be32(p: &[u8]) -> u32 {
    u32::from_be_bytes([p[0], p[1], p[2], p[3]])
}

pub(crate) fn put_be16(p: &mut [u8], v: u16) {
    p[..2].copy_from_slice(&v.to_be_bytes());
}

pub(crate) fn put_be32(p: &mut [u8], v: u32) {
    p[..4].copy_from_slice(&v.to_be_bytes());
}

fn ext_id_valid(id: u8) -> bool {
    (1..=14).contains(&id)
}

/// Destination of packetized RTP packets: hands out buffers and takes finished packets.
pub trait PacketSink {
    /// Returns the buffer for the next packet (its length is the capacity), or `None`.
    fn reserve(&mut self) -> Option<&mut [u8]>;
    /// Commits the first `pkt_len` bytes of the last acquired buffer as one packet.
    fn submit(&mut self, pkt_len: usize) -> Result<(), RtpError>;
}

/// State of one outgoing RTP stream.
#[derive(Debug, Default)]
pub struct OutboundStream {
    /// Synchronization source.
    pub ssrc: u32,
    /// Sequence number of the next packet.
    pub seq: u16,
    /// Payload type.
    pub pt: u8,
    /// RFC 8285 id 1..=14 of the playout-delay extension, 0 when disabled.
    pub playout_ext: u8,
    /// RFC 8285 id 1..=14 of the transport-wide-cc extension, 0 when disabled.
    pub transport_cc_ext: u8,
    /// Largest RTP payload including header extensions (e.g. 1180).
    pub payload_budget: u16,
    /// RED (RFC 2198) payload type every packet is wrapped in, 0 when off. With RED the
    /// header carries this payload type and the payload starts with a one-byte RED block
    /// header naming `pt`.
    pub red_pt: u8,
    /// Playout delay `(min_10ms << 12) | max_10ms`, updatable from another thread.
    pub playout_bounds: AtomicU32,
    /// Packets sent (RTCP SR sender's packet count).
    pub packet_count: u32,
    /// Payload octets sent (RTCP SR sender's octet count).
    pub octet_count: u32,
    /// RTP timestamp of the last packet sent.
    pub last_ticks: u32,
    /// Monotonic milliseconds at which `last_ticks` was sent, 0 when unknown.
    pub last_ticks_millis: u64,
}

impl OutboundStream {
    /// Creates a sender as `init` leaves it.
    pub fn new(ssrc: u32, pt: u8, payload_budget: u16) -> Self {
        let mut s = OutboundStream::default();
        s.init(ssrc, pt, payload_budget);
        s
    }

    /// Resets every field; a `payload_budget` of 256 or less becomes 1180; `seq` starts at 1.
    pub fn init(&mut self, ssrc: u32, pt: u8, payload_budget: u16) {
        *self = OutboundStream::default();
        self.ssrc = ssrc;
        self.pt = pt;
        self.payload_budget = if payload_budget > 256 {
            payload_budget
        } else {
            1180
        };
        self.seq = 1;
    }

    /// Enables the playout-delay extension with id 1..=14; any other id disables it.
    pub fn set_playout_delay(&mut self, ext_id: u8) {
        self.playout_ext = if ext_id_valid(ext_id) { ext_id } else { 0 };
    }

    /// Picks the playout delay from the round-trip time; 15..20 ms keeps the current value.
    pub fn update_playout_delay(&self, round_trip_millis: f64) {
        // NaN and non-positive values are ignored.
        if round_trip_millis.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
            return;
        }
        let (min_10ms, max_10ms): (u32, u32) = if round_trip_millis < 3.0 {
            (0, 0)
        } else if round_trip_millis < 15.0 {
            (0, 2)
        } else if round_trip_millis >= 20.0 {
            (0, 10)
        } else {
            return;
        };
        let packed = ((min_10ms & 0xFFF) << 12) | (max_10ms & 0xFFF);
        self.playout_bounds.store(packed, Ordering::Relaxed);
    }

    /// Wraps every packet in RED with payload type 1..=127 (any other value turns RED off).
    pub fn set_red(&mut self, red_pt: u8) {
        self.red_pt = if (1..=127).contains(&red_pt) && red_pt != self.pt {
            red_pt
        } else {
            0
        };
    }

    /// Length of the RED block header ahead of every payload: 1 with RED, else 0.
    pub fn red_len(&self) -> usize {
        usize::from(self.red_pt != 0)
    }

    /// Offset of the codec payload: the RTP header plus the RED block header, if any.
    pub fn payload_at(&self) -> usize {
        self.header_len() + self.red_len()
    }

    /// Writes the header of a RED packet carrying one block of payload type `block_pt` (such
    /// as ULPFEC) at `rtp_ticks` with the next sequence number and M=0; returns the offset
    /// of the block. Needs RED to be on.
    pub fn write_red_block_header(
        &mut self,
        dst: &mut [u8],
        rtp_ticks: u32,
        block_pt: u8,
    ) -> Result<usize, RtpError> {
        let at = self.payload_at();
        if self.red_pt == 0 || dst.len() < at {
            return Err(RtpError::InvalidInput);
        }
        let seq = self.take_seqno();
        self.write_header(dst, false, seq, rtp_ticks);
        dst[at - 1] = block_pt & 0x7F;
        Ok(at)
    }

    /// Enables the transport-wide-cc extension with id 1..=14; any other id disables it.
    pub fn set_twcc(&mut self, ext_id: u8) {
        self.transport_cc_ext = if ext_id_valid(ext_id) { ext_id } else { 0 };
    }

    /// RTP header length including the header extension block.
    pub fn header_len(&self) -> usize {
        FIXED_HEADER_LEN + self.extension_len()
    }

    /// Byte offset of the 2-byte transport-wide sequence number, 0 when TWCC is off.
    pub fn transport_cc_at(&self) -> u8 {
        if !ext_id_valid(self.transport_cc_ext) {
            return 0;
        }
        let with_playout = ext_id_valid(self.playout_ext);
        // 12-byte RTP header + 4-byte extension header + optional 4-byte playout-delay
        // + 1-byte TWCC element header.
        (FIXED_HEADER_LEN + 4 + if with_playout { 4 } else { 0 } + 1) as u8
    }

    pub(crate) fn extension_len(&self) -> usize {
        let with_playout = ext_id_valid(self.playout_ext);
        let with_transport_cc = ext_id_valid(self.transport_cc_ext);
        if !with_playout && !with_transport_cc {
            return 0;
        }
        let mut body = 0usize;
        if with_playout {
            body += 4; // 1-byte element header + 3-byte playout-delay
        }
        if with_transport_cc {
            body += 3; // 1-byte element header + 2-byte TWCC sequence
        }
        // Padded to a 4-byte boundary (RFC 8285).
        let padded = (body + 3) & !3usize;
        4 + padded // 0xBEDE + length, then the padded body
    }

    pub(crate) fn usable_payload(&self) -> usize {
        let ext = self.extension_len() + self.red_len();
        let max = self.payload_budget as usize;
        if max > ext + 16 {
            max - ext
        } else {
            max
        }
    }

    pub(crate) fn write_header(&self, dst: &mut [u8], marker: bool, seq: u16, ts: u32) -> usize {
        let with_playout = ext_id_valid(self.playout_ext);
        let with_transport_cc = ext_id_valid(self.transport_cc_ext);
        let extended = with_playout || with_transport_cc;

        dst[0] = if extended { 0x90 } else { 0x80 }; // V=2, P=0, X=extended, CC=0
        let header_pt = if self.red_pt != 0 {
            self.red_pt
        } else {
            self.pt
        };
        dst[1] = (if marker { 0x80 } else { 0x00 }) | (header_pt & 0x7F);
        put_be16(&mut dst[2..], seq);
        put_be32(&mut dst[4..], ts);
        put_be32(&mut dst[8..], self.ssrc);
        if !extended {
            if self.red_pt != 0 {
                // Primary RED block header: F=0, then the codec payload type.
                dst[FIXED_HEADER_LEN] = self.pt & 0x7F;
            }
            return FIXED_HEADER_LEN;
        }

        let extension_total = self.extension_len();
        let extension_words = ((extension_total - 4) / 4) as u16;
        dst[12] = 0xBE;
        dst[13] = 0xDE;
        put_be16(&mut dst[14..], extension_words);

        let mut pos = 16usize;
        if with_playout {
            let packed = self.playout_bounds.load(Ordering::Relaxed);
            let lower_delay = ((packed >> 12) & 0xFFF) as u16;
            let upper_delay = (packed & 0xFFF) as u16;
            dst[pos] = (self.playout_ext << 4) | 2; // L=2 -> 3 bytes
            dst[pos + 1] = ((lower_delay >> 4) & 0xFF) as u8;
            dst[pos + 2] = (((lower_delay & 0x0F) << 4) | ((upper_delay >> 8) & 0x0F)) as u8;
            dst[pos + 3] = (upper_delay & 0xFF) as u8;
            pos += 4;
        }
        if with_transport_cc {
            // Transport-wide-cc: 2-byte sequence, stamped when the packet goes on the wire.
            dst[pos] = (self.transport_cc_ext << 4) | 1; // L=1 -> 2 bytes
            dst[pos + 1] = 0;
            dst[pos + 2] = 0;
            pos += 3;
        }
        while pos < FIXED_HEADER_LEN + extension_total {
            dst[pos] = 0; // padding to the 32-bit boundary
            pos += 1;
        }
        if self.red_pt != 0 {
            dst[pos] = self.pt & 0x7F;
        }
        FIXED_HEADER_LEN + extension_total
    }

    pub(crate) fn take_seqno(&mut self) -> u16 {
        let seq = self.seq;
        self.seq = seq.wrapping_add(1);
        seq
    }

    pub(crate) fn account(&mut self, content_len: usize, rtp_ticks: u32) {
        let content_len = content_len + self.red_len();
        self.packet_count = self.packet_count.wrapping_add(1);
        self.octet_count = self.octet_count.wrapping_add(content_len as u32);
        self.last_ticks = rtp_ticks;
    }
}
