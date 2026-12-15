//! RTP / RTCP for the WebRTC engine: RFC 6184 H.264 and RFC 7798 HEVC packetization,
//! RFC 4588 RTX, RFC 8285 header extensions (playout-delay, transport-wide-cc),
//! RTCP SR building and RR / NACK / TWCC / PLI / FIR parsing, plus the pre-allocated
//! single-producer single-consumer TX slab ring the packetizer writes into.
//!
//! Sans-IO: bytes in, bytes out, time passed in as arguments.

#![deny(unsafe_op_in_unsafe_fn)]
#![forbid(unsafe_code)]

mod rtp_rtcp;
mod slab;

pub use rtp_rtcp::{
    h264_packetize_frame, h265_packetize_frame, rtcp_build_sr, rtcp_build_sr_clock,
    rtcp_parse_compound, rtp_build_rtx_packet, PacketSink, RtcpEvents, RtcpFirState, RtpSender,
    MAX_NACK_SEQS, NTP_UNIX_EPOCH_DELTA, RTP_HDR_LEN,
};
pub use slab::{Slab, SlabReader, SlabSlot, SlabWriter, SLAB_MASK, SLAB_SLOTS, SLAB_SLOT_SIZE};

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
