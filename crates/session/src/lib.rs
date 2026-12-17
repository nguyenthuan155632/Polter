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
    encoder_failed_message, RtcSession, ANSWER_LIMIT, CONNECT_DEADLINE_NS,
    EVENT_THREAD_NAME_SUFFIX, INBOX_BYTE_LIMIT, INBOX_ITEM_LIMIT, SILENCE_LIMIT_NS,
    WATCHDOG_PERIOD_NS,
};
pub use sinks::{RtcAudioSink, RtcVideoSink};
