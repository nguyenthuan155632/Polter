//! Transport backend of the media engine: one [`RtcSession`] per viewer joins a WebRTC engine
//! session (`polter-rtc`) to the hardware video encoder (`polter-media`), the Opus audio
//! pipeline (`polter-audio`) and the HTTP transfer pacer (`polter-http`).
//!
//! The session negotiates the viewer's offer (codec choice, bitrate limits, capture limits),
//! routes engine events (connection state, data-channel open and messages) to the media engine
//! on a per-session event thread, throttles key-frame requests by the measured round-trip time,
//! feeds bandwidth-estimate targets to the encoder, watches peer liveness, assembles stats and
//! tears everything down on close.
#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

mod backend;
mod events;
mod session;
mod sinks;

pub use backend::{register, BackendConfig, RtcBackend};
pub use session::{
    RtcSession, ANSWER_CAP, CONNECTED_INACTIVITY_TIMEOUT_NS, EVENT_THREAD_NAME_SUFFIX,
    HANDSHAKE_TIMEOUT_NS, LIVENESS_POLL_INTERVAL_NS, MAX_PENDING_INBOUND_DC_BYTES,
    MAX_PENDING_INBOUND_DC_ITEMS,
};
pub use sinks::{RtcAudioSink, RtcVideoSink};
