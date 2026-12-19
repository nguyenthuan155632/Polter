//! Boundary between the media engine and the WebRTC transport: session/backend traits, the
//! encoded video frame handed to the RTC engine, and the backend registry.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use crate::colour::ColourFormat;
use crate::error::MediaError;
use crate::limits::CaptureLimits;
use crate::pixel::PixelBuffer;
use crate::tuning::ContentPriority;

/// Callback without arguments, callable from any thread.
pub type Callback = Arc<dyn Fn() + Send + Sync>;
/// Callback receiving a data-channel label.
pub type LabelCallback = Arc<dyn Fn(&str) + Send + Sync>;
/// Callback receiving a data-channel payload.
pub type DataCallback = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// JSON-like value of a stats or summary entry.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// Boolean.
    Bool(bool),
    /// Integer.
    Int(i64),
    /// Floating-point number.
    Double(f64),
    /// String.
    Str(String),
}

/// Stats or summary dictionary, keys sorted.
pub type StatsMap = BTreeMap<String, Value>;

/// Kind of a registered transport backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaTransportBackendKind {
    /// The built-in WebRTC engine.
    Rtc,
}

impl MediaTransportBackendKind {
    /// Configuration name of the kind.
    pub fn raw_value(self) -> &'static str {
        match self {
            MediaTransportBackendKind::Rtc => "rtc",
        }
    }

    /// Kind for a configuration name.
    pub fn from_raw(raw: &str) -> Option<MediaTransportBackendKind> {
        match raw {
            "rtc" => Some(MediaTransportBackendKind::Rtc),
            _ => None,
        }
    }
}

/// Parameters of an SDP offer from a viewer.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaTransportOfferOptions {
    /// Offer SDP.
    pub sdp: String,
    /// Requested frame rate.
    pub fps: i64,
    /// Requested bitrate cap in Mbps.
    pub max_bitrate_mbps: Option<i64>,
    /// Requested codec (`H264`, `H265`, `HEVC` or `auto`).
    pub codec: Option<String>,
    /// Preferred codec when `codec` is `auto`.
    pub preferred_codec: Option<String>,
    /// HEVC level the viewer verified it can decode.
    pub hevc_level: Option<i64>,
    /// Whether the viewer wants audio.
    pub audio: bool,
    /// Host addresses offered as ICE candidates.
    pub host_ips: Vec<String>,
    /// Direct (non-tailnet) connection.
    pub direct: bool,
    /// Path of an RTC event log to write, if tracing.
    pub trace_log_file: Option<String>,
    /// Fixed benchmark bitrate replacing the bandwidth estimate.
    pub fixed_benchmark_bitrate_bps: Option<i64>,
    /// Colour format the viewer asked for (granted only when negotiation allows it).
    pub colour: ColourFormat,
}

impl MediaTransportOfferOptions {
    /// Options with defaults for everything but the SDP, rate and addresses.
    pub fn new(sdp: String, fps: i64, host_ips: Vec<String>) -> MediaTransportOfferOptions {
        MediaTransportOfferOptions {
            sdp,
            fps,
            max_bitrate_mbps: None,
            codec: None,
            preferred_codec: None,
            hevc_level: None,
            audio: false,
            host_ips,
            direct: false,
            trace_log_file: None,
            fixed_benchmark_bitrate_bps: None,
            colour: ColourFormat::Standard,
        }
    }
}

/// Result of a negotiated offer.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaTransportAnswerResult {
    /// Answer SDP.
    pub sdp: String,
    /// Capture limits of the negotiated codec level.
    pub capture_limits: CaptureLimits,
}

/// Connection and encoder state of a session, for the session list.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaTransportSessionSnapshot {
    /// `closed`, `connecting` or `connected`.
    pub connection_state: String,
    /// `closed`, `checking` or `connected`.
    pub ice_state: String,
    /// Encoder display name.
    pub encoder: Option<String>,
    /// Encoded width.
    pub width: Option<i64>,
    /// Encoded height.
    pub height: Option<i64>,
    /// Frames encoded so far.
    pub frames_encoded: Option<i64>,
    /// Average encoded frame rate.
    pub fps: Option<f64>,
}

/// One WebRTC session as seen by the engine and the capture pipeline.
///
/// Control methods are called from engine threads; `push_video_frame`, `push_audio_pcm` and
/// `set_post_stop_settle` are hot-path calls from the capture queue and must be thread-safe.
pub trait MediaTransportSession: Send + Sync {
    /// Whether audio is being sent.
    fn has_audio(&self) -> bool;

    /// Sets the callback fired once the peer connection is up.
    fn set_on_connected(&self, callback: Option<Callback>);
    /// Sets the callback fired when the peer connection is lost.
    fn set_on_disconnected(&self, callback: Option<Callback>);
    /// Sets the callback fired when the viewer opens a data channel.
    fn set_on_data_channel_open(&self, callback: Option<LabelCallback>);
    /// Sets the callback fired for each data-channel message.
    fn set_on_data_channel_message(&self, callback: Option<DataCallback>);
    /// Sets the hot-path callback fired when the encoder drops a frame.
    fn set_on_frame_dropped(&self, callback: Option<Callback>);
    /// Sets the hot-path callback fired when the viewer asks for a key frame.
    fn set_on_keyframe_request(&self, callback: Option<Callback>);

    /// Answers an offer; `on_negotiated` runs with the negotiated limits before the answer
    /// is returned.
    fn negotiate_offer(
        &self,
        options: &MediaTransportOfferOptions,
        on_negotiated: &mut dyn FnMut(CaptureLimits) -> Result<(), MediaError>,
    ) -> Result<MediaTransportAnswerResult, MediaError>;

    /// Answers an audio renegotiation offer; `None` when the session cannot renegotiate.
    fn renegotiate_audio(&self, offer_sdp: &str) -> Result<Option<String>, MediaError>;
    /// Applies a new frame rate and/or bitrate cap; false when the session is not ready.
    fn update_stream(
        &self,
        max_bitrate_mbps: Option<i64>,
        update_bitrate: bool,
        fps: Option<i64>,
    ) -> bool;
    /// Applies what matters most in the picture from the next frame (an encoder without the
    /// setting ignores it).
    fn set_content_priority(&self, _priority: ContentPriority) {}
    /// Colour format granted by the last negotiation (always standard for transports without
    /// the formats); the capture is prepared in its pixel format.
    fn colour_format(&self) -> ColourFormat {
        ColourFormat::Standard
    }
    /// Sends a text message on the data channel.
    fn send_data_channel_text(&self, text: &str) -> bool;
    /// Connection and encoder state.
    fn snapshot(&self) -> MediaTransportSessionSnapshot;
    /// Stats dictionary for the viewer's stats route.
    fn stats(&self, include_extended: bool) -> StatsMap;
    /// Closes the session.
    fn close(&self);

    /// Encodes and sends one captured frame.
    fn push_video_frame(
        &self,
        pixel_buffer: &PixelBuffer,
        timestamp_ns: i64,
        force_key_frame: bool,
    );
    /// Sends 48 kHz stereo interleaved PCM from a synthetic or external audio feed.
    fn push_audio_pcm(&self, interleaved_i16: &[i16], host_time: u64);
    /// Hints whether the next frames are low-cadence post-stop refinements.
    fn set_post_stop_settle(&self, _active: bool) {}
}

/// Factory of transport sessions.
pub trait MediaTransportBackend: Send + Sync {
    /// Kind of the backend.
    fn kind(&self) -> MediaTransportBackendKind;
    /// Codecs the host can send, e.g. `["H265", "H264"]`.
    fn supported_codecs(&self) -> Vec<String>;
    /// Colour formats beyond the standard one the host can send (names as
    /// [`ColourFormat::name`]); none unless the backend's encoder produces them.
    fn supported_colours(&self) -> Vec<String> {
        Vec::new()
    }
    /// Creates a session.
    fn make_session(&self) -> Result<Arc<dyn MediaTransportSession>, MediaError>;
}

/// Video codec of an encoded frame.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    /// H.264.
    H264 = 0,
    /// H.265 / HEVC.
    H265 = 1,
}

/// One encoded video frame for the RTC packetizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoFrame<'a> {
    /// Codec of the bitstream.
    pub codec: VideoCodec,
    /// Encoded bytes (`len` bytes).
    pub data: &'a [u8],
    /// Number of encoded bytes.
    pub len: usize,
    /// 1 = 4-byte big-endian length-prefixed NAL units (AVCC/HVCC), 0 = Annex B.
    pub is_avcc: i32,
    /// RTP timestamp on the 90 kHz clock.
    pub rtp_timestamp_90khz: u32,
    /// 1 for a key frame.
    pub is_keyframe: i32,
    /// HEVC video parameter set, key frames only.
    pub vps: Option<&'a [u8]>,
    /// Length of `vps`.
    pub vps_len: usize,
    /// Sequence parameter set, key frames only.
    pub sps: Option<&'a [u8]>,
    /// Length of `sps`.
    pub sps_len: usize,
    /// Picture parameter set, key frames only.
    pub pps: Option<&'a [u8]>,
    /// Length of `pps`.
    pub pps_len: usize,
}

/// Receiver of encoded frames: the RTC engine's `send_video_frame_ex`.
pub trait VideoFrameSink: Send + Sync {
    /// Packetizes a frame; returns the number of RTP packets enqueued (>= 0) or a negative error.
    fn send_video_frame_ex(&self, frame: &VideoFrame<'_>) -> i32;
}

/// Creates a backend; the argument asks for system audio capture.
pub type BackendMaker = Arc<dyn Fn(bool) -> Arc<dyn MediaTransportBackend> + Send + Sync>;

/// Registry of transport backend factories selectable by configuration.
pub struct MediaTransportRegistry {
    factories: Mutex<Vec<(MediaTransportBackendKind, BackendMaker)>>,
}

impl MediaTransportRegistry {
    /// The process-wide registry (starts empty; the app registers its RTC backend).
    pub fn shared() -> &'static MediaTransportRegistry {
        static SHARED: OnceLock<MediaTransportRegistry> = OnceLock::new();
        SHARED.get_or_init(|| MediaTransportRegistry {
            factories: Mutex::new(Vec::new()),
        })
    }

    /// Registers or replaces the factory of a kind.
    pub fn register(&self, kind: MediaTransportBackendKind, factory: BackendMaker) {
        let mut factories = self.factories.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = factories.iter_mut().find(|(k, _)| *k == kind) {
            entry.1 = factory;
        } else {
            factories.push((kind, factory));
        }
    }

    /// Whether a kind has a factory.
    pub fn is_registered(&self, kind: MediaTransportBackendKind) -> bool {
        let factories = self.factories.lock().unwrap_or_else(|p| p.into_inner());
        factories.iter().any(|(k, _)| *k == kind)
    }

    /// Kind named by a configuration value (an environment variable in the app); `lite`,
    /// empty and unknown names select the RTC backend.
    pub fn configured_kind(raw: Option<&str>) -> MediaTransportBackendKind {
        let Some(raw) = raw.map(|r| r.trim().to_lowercase()) else {
            return MediaTransportBackendKind::Rtc;
        };
        if raw.is_empty() || raw == "lite" {
            return MediaTransportBackendKind::Rtc;
        }
        MediaTransportBackendKind::from_raw(&raw).unwrap_or(MediaTransportBackendKind::Rtc)
    }

    /// Creates a backend of `kind`.
    pub fn make_backend(
        &self,
        kind: MediaTransportBackendKind,
        use_system_audio_capture: bool,
    ) -> Result<Arc<dyn MediaTransportBackend>, MediaError> {
        let factory = {
            let factories = self.factories.lock().unwrap_or_else(|p| p.into_inner());
            factories
                .iter()
                .find(|(k, _)| *k == kind)
                .map(|(_, f)| Arc::clone(f))
        };
        match factory {
            Some(factory) => Ok(factory(use_system_audio_capture)),
            None => Err(MediaError::BackendNotRegistered(
                kind.raw_value().to_string(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_kind_defaults() {
        assert_eq!(
            MediaTransportRegistry::configured_kind(None),
            MediaTransportBackendKind::Rtc
        );
        assert_eq!(
            MediaTransportRegistry::configured_kind(Some(" LITE \n")),
            MediaTransportBackendKind::Rtc
        );
        assert_eq!(
            MediaTransportRegistry::configured_kind(Some("unknown")),
            MediaTransportBackendKind::Rtc
        );
        assert_eq!(MediaTransportBackendKind::Rtc.raw_value(), "rtc");
    }

    #[test]
    fn unregistered_backend_error() {
        let registry = MediaTransportRegistry {
            factories: Mutex::new(Vec::new()),
        };
        assert!(!registry.is_registered(MediaTransportBackendKind::Rtc));
        let err = registry
            .make_backend(MediaTransportBackendKind::Rtc, true)
            .err()
            .map(|e| e.to_string());
        assert_eq!(
            err.as_deref(),
            Some("Media backend 'rtc' is not registered.")
        );
    }
}
