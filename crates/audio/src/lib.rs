//! System audio capture and Opus encoding for the host.
//!
//! System audio is captured as 48 kHz stereo, converted to interleaved Int16, accumulated into
//! 20 ms frames and encoded to 128 kbps stereo Opus. Each packet is handed to an
//! [`OpusPacketSink`] together with its 48 kHz RTP timestamp.
//!
//! - macOS: a dedicated ScreenCaptureKit stream (Float32) and an AudioToolbox `AudioConverter`.
//! - Linux: the default sink's monitor through libpulse-simple (PulseAudio or PipeWire) and
//!   libopus, both loaded at run time so a missing library only means no sound.
#![deny(unsafe_op_in_unsafe_fn)]

mod framing;
mod pipeline;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as sys;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as sys;

pub use framing::{CHANNELS, OPUS_BPS, OUTPUT_BUFFER_SIZE, PACKET_FRAMES, RATE_HZ};
pub use pipeline::{ticks_48k, uptime_ns, AudioPipeline, OpusPacketSink, GAP_RESYNC_NS};
pub use sys::capture::SystemAudioCapture;
pub use sys::encoder::PacketEncoder;

#[cfg(target_os = "macos")]
pub use macos::{
    capture::QUEUE_LABEL,
    convert::{convert_interleaved, convert_planar, float_to_int16, PcmExtractor},
    encoder::{opus_output_format, pcm_input_format, INPUT_DRAINED},
};
#[cfg(target_os = "macos")]
pub use objc2_core_media::CMSampleBuffer;

/// Why the host will send no sound, when a library it needs is missing; `None` when both the
/// Opus encoder and the sound server client library load. Whether a sound server is running is
/// only known once capture starts.
#[cfg(target_os = "linux")]
pub fn missing_sound_library() -> Option<String> {
    if let Err(e) = linux::pulse::available() {
        return Some(e.to_string());
    }
    PacketEncoder::new().err().map(|e| e.to_string())
}

/// Errors of this crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioError {
    /// `AudioConverterNew` failed with this `OSStatus`.
    #[cfg(target_os = "macos")]
    ConverterNew(i32),
    /// A shared library could not be loaded; names the library and the packages that ship it.
    #[cfg(target_os = "linux")]
    MissingLibrary(&'static str),
    /// No PulseAudio or PipeWire server could be reached (`pa_context` error code).
    #[cfg(target_os = "linux")]
    NoServer(i32),
    /// The record stream could not be opened or broke (`pa_simple` error code).
    #[cfg(target_os = "linux")]
    Stream(i32),
    /// `opus_encoder_create` or a setting failed with this libopus error code.
    #[cfg(target_os = "linux")]
    Opus(i32),
}

impl core::fmt::Display for AudioError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            #[cfg(target_os = "macos")]
            AudioError::ConverterNew(status) => {
                write!(f, "AudioConverterNew failed (status {status})")
            }
            #[cfg(target_os = "linux")]
            AudioError::MissingLibrary(what) => f.write_str(what),
            #[cfg(target_os = "linux")]
            AudioError::NoServer(code) => write!(
                f,
                "no PulseAudio or PipeWire sound server reachable ({})",
                linux::pulse::error_text(*code)
            ),
            #[cfg(target_os = "linux")]
            AudioError::Stream(code) => write!(
                f,
                "sound server monitor stream failed ({})",
                linux::pulse::error_text(*code)
            ),
            #[cfg(target_os = "linux")]
            AudioError::Opus(code) => write!(f, "libopus failed (error {code})"),
        }
    }
}

impl std::error::Error for AudioError {}

#[cfg(test)]
mod tests;
