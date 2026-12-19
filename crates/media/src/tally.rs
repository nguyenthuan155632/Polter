//! Encoder counters and the figures derived from them, shared by the encoders of every system.

use crate::colour::{ColourFormat, StreamFormat};

/// Name reported before an encoder has opened.
#[cfg(target_os = "macos")]
const DEFAULT_LABEL: &str = "VideoToolbox Low Latency";
/// Name reported before an encoder has opened.
#[cfg(target_os = "linux")]
const DEFAULT_LABEL: &str = "openh264";
/// Name reported before an encoder has opened.
#[cfg(target_os = "windows")]
const DEFAULT_LABEL: &str = "Media Foundation";

/// Encoder statistics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodeTally {
    /// Encoded width.
    pub width: i64,
    /// Encoded height.
    pub height: i64,
    /// Frames handed to the packetizer.
    pub frames_encoded: i64,
    /// Sum of encode durations in nanoseconds.
    pub encode_ns_sum: u64,
    /// Uptime of the first sent frame.
    pub first_stamp_ns: u64,
    /// Uptime of the last sent frame.
    pub prev_stamp_ns: u64,
    /// Encoder display name.
    pub encoder_label: String,
    /// Colour format the live session was opened for.
    pub colour: ColourFormat,
    /// What the encoded stream holds, once known (encoders that do not report it leave `None`).
    pub stream_format: Option<StreamFormat>,
}

impl Default for EncodeTally {
    fn default() -> EncodeTally {
        EncodeTally {
            width: 0,
            height: 0,
            frames_encoded: 0,
            encode_ns_sum: 0,
            first_stamp_ns: 0,
            prev_stamp_ns: 0,
            encoder_label: DEFAULT_LABEL.to_string(),
            colour: ColourFormat::Standard,
            stream_format: None,
        }
    }
}

/// Derived encoder figures for snapshots and stats.
#[derive(Debug, Clone, PartialEq)]
pub struct EncoderReadout {
    /// Encoded width.
    pub width: i64,
    /// Encoded height.
    pub height: i64,
    /// Frames encoded.
    pub frames: i64,
    /// Average frame rate between the first and last frame (0 under 50 ms).
    pub fps: f64,
    /// Total encode time in seconds.
    pub total_encode_sec: f64,
    /// Average encode time in ms.
    pub avg_encode_ms: f64,
    /// Encoder display name.
    pub name: String,
    /// Name of the colour format the session was opened for.
    pub colour: &'static str,
    /// Bit depth, chroma and range of the encoded stream, when the encoder reports them.
    pub colour_format: Option<String>,
}

impl EncodeTally {
    /// Average rate and encode time derived from the counters.
    pub fn snapshot(&self) -> EncoderReadout {
        let span_sec = if self.prev_stamp_ns > self.first_stamp_ns {
            (self.prev_stamp_ns - self.first_stamp_ns) as f64 / 1_000_000_000.0
        } else {
            0.0
        };
        let mean_fps = if span_sec > 0.05 {
            self.frames_encoded as f64 / span_sec
        } else {
            0.0
        };
        let total_encode_sec = self.encode_ns_sum as f64 / 1_000_000_000.0;
        let avg_encode_ms = if self.frames_encoded > 0 {
            (self.encode_ns_sum as f64 / 1_000_000.0) / self.frames_encoded as f64
        } else {
            0.0
        };
        EncoderReadout {
            width: self.width,
            height: self.height,
            frames: self.frames_encoded,
            fps: mean_fps,
            total_encode_sec,
            avg_encode_ms,
            name: self.encoder_label.clone(),
            colour: self.colour.name(),
            colour_format: self.stream_format.map(|f| f.describe()),
        }
    }
}
