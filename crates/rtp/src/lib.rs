//! RTP / RTCP for the WebRTC engine: RFC 6184 H.264 and RFC 7798 HEVC packetization,
//! RFC 4588 RTX, RFC 2198 RED with RFC 5109 ULPFEC, RFC 8285 header extensions (playout-delay, transport-wide-cc),
//! RTCP SR building and RR / NACK / TWCC / PLI / FIR parsing, plus the pre-allocated
//! single-producer single-consumer TX slab ring the packetizer writes into.
//!
//! Sans-IO: bytes in, bytes out, time passed in as arguments.

#![deny(unsafe_op_in_unsafe_fn)]
#![forbid(unsafe_code)]

mod fec;
mod packetize;
mod repair;
mod rtcp;
mod slab;
mod stream;

pub use fec::{
    interleaved_mask, strip_red, ulpfec_header_len, write_ulpfec, ULPFEC_HEADER_LEN,
    ULPFEC_LONG_HEADER_LEN, ULPFEC_MAX_MEDIA, ULPFEC_SHORT_HEADER_LEN,
};
pub use packetize::{packetize_h264, packetize_h265};
pub use repair::{
    write_padding_packet, write_repair_packet, MAX_PADDING_LEN, PADDING_TRANSPORT_CC_AT,
};
pub use rtcp::{
    read_compound, write_sender_report, write_sender_report_at_rate, FirTracker, RtcpDigest,
};
pub use slab::{Slab, SlabReader, SlabSlot, SlabWriter, SLAB_MASK, SLAB_SLOTS, SLAB_SLOT_SIZE};
pub use stream::{OutboundStream, PacketSink, FIXED_HEADER_LEN, MAX_NACK_SEQS, NTP_EPOCH_OFFSET};

/// Error of an RTP / RTCP operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtpError {
    /// An argument was empty, too short, too long or out of range.
    InvalidInput,
    /// The sink gave no buffer, or one too small for the packet.
    NoBuffer,
    /// The sink refused to commit a packet.
    CommitFailed,
}

impl std::fmt::Display for RtpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            RtpError::InvalidInput => "invalid input",
            RtpError::NoBuffer => "no packet buffer",
            RtpError::CommitFailed => "packet commit failed",
        };
        f.write_str(s)
    }
}

impl std::error::Error for RtpError {}
