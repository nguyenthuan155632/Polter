//! System audio: WASAPI loopback of the default render device, converted to 48 kHz stereo
//! Int16, and Opus encoding (20 ms packets, 128 kbps) with libopus, built from the pinned
//! official release and linked statically (see build.rs; BSD-3-Clause).

#[cfg(target_os = "windows")]
pub mod capture;
pub mod convert;
#[cfg(target_os = "windows")]
pub mod encoder;
pub(crate) mod framer;
#[cfg(target_os = "windows")]
pub mod opus;
pub(crate) mod silence;

#[cfg(target_os = "windows")]
pub use capture::SystemAudioCapture;
#[cfg(target_os = "windows")]
pub use encoder::{OpusDecoder, PacketEncoder};

/// PCM frames per Opus packet (20 ms at 48 kHz).
pub const PACKET_FRAMES: usize = 960;
/// Interleaved channel count of the PCM handed out and of the Opus stream.
pub const CHANNELS: usize = 2;
/// Sample rate of the PCM handed out and of the Opus stream, in Hz.
pub const RATE_HZ: u32 = 48_000;
/// Encoder bit rate, in bits per second.
pub const OPUS_BPS: u32 = 128_000;
/// Largest Opus packet, in bytes (RFC 6716, section 3.4, R5).
pub const OUTPUT_BUFFER_SIZE: usize = 1275;
/// Interleaved samples in one packet of PCM.
pub const PACKET_SAMPLES: usize = PACKET_FRAMES * CHANNELS;

/// Errors of system audio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioError {
    /// A WASAPI call failed; names the step and the HRESULT.
    Wasapi(String),
    /// There is no default render device.
    NoDevice,
    /// libopus failed with this error code.
    Opus(i32),
}

impl core::fmt::Display for AudioError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            AudioError::Wasapi(s) => write!(f, "system audio: {s}"),
            AudioError::NoDevice => f.write_str("system audio: no default playback device"),
            AudioError::Opus(code) => write!(f, "libopus failed (error {code})"),
        }
    }
}

impl std::error::Error for AudioError {}

/// State of the capture thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureStatus {
    /// Opening the first stream.
    Starting,
    /// Capturing from this device (friendly id); `engine_converts` is false when the mix format
    /// is converted here.
    Running {
        /// Endpoint id of the device.
        device: String,
        /// Whether the audio engine delivers 48 kHz stereo Int16 itself.
        engine_converts: bool,
    },
    /// No playback device; silence is produced until one appears.
    NoDevice,
    /// The stream could not be opened; retried in the background.
    Failed(String),
    /// Stopped.
    Stopped,
}
