//! Screen capture, cursor shape capture and video encoding, plus the media engine that runs one
//! capture/encode pipeline per viewer session on top of a pluggable WebRTC transport.
//!
//! macOS uses ScreenCaptureKit and VideoToolbox. Linux captures X11 (MIT-SHM + DAMAGE) or
//! wlroots compositors (wlr-screencopy) and encodes H.264 in software; its modules live in
//! `src/linux/` and are re-exported under the same paths.
//!
//! Windows shares the Linux capture feed (`linux/capture.rs`), encoder thread with its backend
//! fallback (`linux/encoder.rs`, `linux/backend.rs`) and source seam (`linux/source.rs`); its
//! own parts in `src/windows/` are the pixel buffer (a captured Direct3D texture or BGRX in
//! memory), the clock, the cursor names, the capture source over `polter-win-media` and the
//! Media Foundation encoder backends.

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

#[cfg(any(target_os = "linux", target_os = "windows"))]
mod bgrx;
#[cfg(target_os = "macos")]
pub mod capture;
#[cfg(target_os = "macos")]
mod cf;
#[cfg(target_os = "macos")]
pub mod clock;
pub mod colour;
#[cfg(target_os = "macos")]
pub mod cursor;
#[cfg(target_os = "macos")]
pub mod encoder;
pub mod engine;
pub mod error;
mod feed;
pub mod ladder;
pub mod limits;
#[cfg(any(target_os = "linux", target_os = "windows"))]
mod linux;
#[cfg(target_os = "macos")]
pub mod pixel;
pub mod policy;
mod queue;
pub mod slice_qp;
pub mod source;
#[cfg(target_os = "macos")]
pub mod still;
mod sys;
mod tally;
pub mod trace;
pub mod transport;
pub mod tuning;
mod win_profile;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::{capture, clock, cursor, encoder, pixel, still};
#[cfg(target_os = "windows")]
pub use linux::{capture, encoder};
#[cfg(target_os = "windows")]
pub use windows::{clock, cursor, pixel};

pub use capture::{CaptureStream, ScreenFeed};
pub use colour::{grant_colour, hevc_sps_format, CaptureFormat, ColourFormat, StreamFormat};
pub use cursor::sample_cursor;
#[cfg(target_os = "macos")]
pub use cursor::{cursor_digest, cursor_look};
#[cfg(target_os = "macos")]
pub use encoder::supported_colour_formats;
pub use encoder::{
    hardware_hevc_supported, rtp_timestamp_90khz, supported_codecs, EncodeTally, EncoderReadout,
    VideoEncoder,
};
pub use engine::{
    AnswerRequest, EngineConfig, EngineHooks, InputSession, ScreenCoverProbe, StreamHub,
    ViewerNode, WindowFollower,
};
pub use error::MediaError;
pub use limits::still_size;
pub use limits::{
    fit_pixels, resolve_h264_profile_and_limits, resolve_hevc_limits, AvcLevel, CaptureLimits,
    H264Level, H264Profile, ProfileLevel,
};
pub use pixel::PixelBuffer;
pub use source::{CaptureSource, WindowChange, WindowGeometry, WindowLookup, WindowSuccessor};
pub use trace::FrameJournal;
pub use transport::{
    BackendMaker, Callback, DataCallback, LabelCallback, MediaTransportAnswerResult,
    MediaTransportBackend, MediaTransportBackendKind, MediaTransportOfferOptions,
    MediaTransportRegistry, MediaTransportSession, MediaTransportSessionSnapshot, StatsMap, Value,
    VideoCodec, VideoFrame, VideoFrameSink,
};
pub use tuning::{ContentPriority, EncoderTuning, SpeedPreference};
