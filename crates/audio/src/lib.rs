//! System audio capture and Opus encoding for the macOS host.
//!
//! System audio comes from a dedicated ScreenCaptureKit stream as 48 kHz stereo Float32 sample
//! buffers, is converted to interleaved Int16, accumulated into 20 ms frames and encoded to
//! 128 kbps stereo Opus with an AudioToolbox `AudioConverter`. Each packet is handed to an
//! [`OpusPacketSink`] together with its 48 kHz RTP timestamp.
#![deny(unsafe_op_in_unsafe_fn)]

pub(crate) mod capture;
mod convert;
mod encoder;
mod pipeline;

pub use capture::{SystemAudioCapture, QUEUE_LABEL};
pub use convert::{convert_interleaved, convert_planar, float_to_int16, SystemAudioOutput};
pub use encoder::{
    opus_output_format, pcm_input_format, OpusEncoder, BIT_RATE, CHANNELS, FRAME_COUNT_PER_PACKET,
    K_NO_MORE_AUDIO_DATA, OUTPUT_BUFFER_SIZE, SAMPLE_RATE,
};
pub use objc2_core_media::CMSampleBuffer;
pub use pipeline::{samples_48k, uptime_ns, AudioPipeline, OpusPacketSink, GAP_RESYNC_NS};

/// Errors of this crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioError {
    /// `AudioConverterNew` failed with this `OSStatus`.
    ConverterNew(i32),
}

impl core::fmt::Display for AudioError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            AudioError::ConverterNew(status) => {
                write!(f, "AudioConverterNew failed (status {status})")
            }
        }
    }
}

impl std::error::Error for AudioError {}

#[cfg(test)]
mod tests;
