//! WebRTC host session engine: a send-only media host for one browser viewer.
//!
//! A [`Session`] owns a dual-stack UDP socket and, once an SDP offer is handled, a dedicated
//! I/O thread that runs ICE (host candidates, consent freshness), the DTLS-SRTP handshake,
//! the paced SRTP video path with NACK/RTX and transport-wide congestion control, the
//! priority Opus audio path, RTCP sender reports and feedback, and an SCTP data channel.
//! Every public method is safe to call from any thread; callbacks run on the I/O thread
//! (except `on_intra_wanted`, which can also fire from `send_video_frame_ex`).
#![deny(unsafe_op_in_unsafe_fn)]

mod fec;
mod internal;
mod media;
mod platform;
mod send;
mod session;
mod transport;

pub use polter_sdp::CodecChoice;
pub use session::{RtcError, Session, SessionCallbacks, SessionConfig, Stats, VideoFrame};
pub use transport::is_tailscale_addr;

/// Largest data-channel message the engine sends (bytes).
pub const SCTP_MAX_MSG_SIZE: u32 = 262_144;
