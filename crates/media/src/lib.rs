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

pub use capture::{CaptureStream, MediaCapture};
pub use cursor::{current_cursor_shape, cursor_fingerprint, cursor_shape};
pub use encoder::{
    hardware_hevc_supported, rtp_timestamp_90khz, supported_codecs, EncoderSnapshot, VideoEncoder,
    VideoStats,
};
pub use engine::{AnswerRequest, EngineConfig, EngineHooks, InputSession, MediaEngine, ViewerNode};
pub use error::MediaError;
pub use limits::{
    fitted_pixel_size, resolve_h264_profile_and_limits, resolve_hevc_limits, CaptureLimits,
    H264HighLevel, H264Level, H264Profile, ProfileLevel,
};
pub use pixel::PixelBuffer;
pub use trace::FrameTrace;
pub use transport::{
    BackendFactory, Callback, DataCallback, LabelCallback, MediaTransportAnswerResult,
    MediaTransportBackend, MediaTransportBackendKind, MediaTransportOfferOptions,
    MediaTransportRegistry, MediaTransportSession, MediaTransportSessionSnapshot, StatsMap, Value,
    VideoCodec, VideoFrame, VideoFrameSink,
};
