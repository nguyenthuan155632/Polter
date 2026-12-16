//! Screen capture (ScreenCaptureKit), cursor shape capture and hardware video encoding
//! (VideoToolbox) for the macOS host, plus the media engine that runs one capture/encode
//! pipeline per viewer session on top of a pluggable WebRTC transport.

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

pub mod capture;
mod cf;
pub mod clock;
pub mod cursor;
pub mod encoder;
pub mod engine;
pub mod error;
pub mod limits;
pub mod pixel;
pub mod policy;
pub mod trace;
pub mod transport;

pub use capture::{CaptureStream, ScreenFeed};
pub use cursor::{cursor_digest, cursor_look, sample_cursor};
pub use encoder::{
    hardware_hevc_supported, rtp_timestamp_90khz, supported_codecs, EncodeTally, EncoderReadout,
    VideoEncoder,
};
pub use engine::{AnswerRequest, EngineConfig, EngineHooks, InputSession, StreamHub, ViewerNode};
pub use error::MediaError;
pub use limits::{
    fit_pixels, resolve_h264_profile_and_limits, resolve_hevc_limits, AvcLevel, CaptureLimits,
    H264Level, H264Profile, ProfileLevel,
};
pub use pixel::PixelBuffer;
pub use trace::FrameJournal;
pub use transport::{
    BackendMaker, Callback, DataCallback, LabelCallback, MediaTransportAnswerResult,
    MediaTransportBackend, MediaTransportBackendKind, MediaTransportOfferOptions,
    MediaTransportRegistry, MediaTransportSession, MediaTransportSessionSnapshot, StatsMap, Value,
    VideoCodec, VideoFrame, VideoFrameSink,
};
