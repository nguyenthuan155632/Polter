//! Opus encoder (libopus): 48 kHz stereo interleaved Int16 PCM in, one 20 ms packet out each
//! time a whole packet of PCM has been gathered.

use std::ffi::{c_int, c_void};

use super::framer::PcmFramer;
use super::opus::*;
use super::{AudioError, CHANNELS, OPUS_BPS, OUTPUT_BUFFER_SIZE, PACKET_FRAMES, RATE_HZ};

/// libopus encoder at 128 kbps: constrained VBR (the rate stays near 128 kbps even for tonal
/// music, which unconstrained VBR can double), music signal, complexity 10.
pub struct PacketEncoder {
    encoder: *mut c_void,
    framer: PcmFramer,
    packet: Vec<u8>,
    failures: u64,
}

// SAFETY: the encoder state is owned by this value and only used through `&mut self`; libopus
// keeps no thread-local state.
unsafe impl Send for PacketEncoder {}

impl PacketEncoder {
    /// Creates a 48 kHz stereo encoder.
    pub fn new() -> Result<Self, AudioError> {
        let mut err: c_int = 0;
        // SAFETY: valid rate, channel count and application; `err` is a live out parameter.
        let encoder = unsafe {
            opus_encoder_create(
                RATE_HZ as i32,
                CHANNELS as c_int,
                OPUS_APPLICATION_AUDIO,
                &mut err,
            )
        };
        if encoder.is_null() || err != OPUS_OK {
            return Err(AudioError::Opus(err));
        }
        // From here on, Drop frees the encoder on every return.
        let this = Self {
            encoder,
            framer: PcmFramer::new(),
            packet: vec![0; OUTPUT_BUFFER_SIZE],
            failures: 0,
        };
        for (request, value) in [
            (OPUS_SET_BITRATE_REQUEST, OPUS_BPS as i32),
            (OPUS_SET_VBR_REQUEST, 1),
            (OPUS_SET_VBR_CONSTRAINT_REQUEST, 1),
            (OPUS_SET_COMPLEXITY_REQUEST, 10),
            (OPUS_SET_SIGNAL_REQUEST, OPUS_SIGNAL_MUSIC),
        ] {
            // SAFETY: live encoder; each request takes exactly one opus_int32.
            let status = unsafe { opus_encoder_ctl(this.encoder, request, value) };
            if status != OPUS_OK {
                return Err(AudioError::Opus(status));
            }
        }
        Ok(this)
    }

    /// Appends interleaved stereo PCM and calls `on_packet` for each encoded 20 ms packet
    /// (at most [`OUTPUT_BUFFER_SIZE`] bytes). A packet that fails to encode is dropped
    /// (counted in [`PacketEncoder::failures`]); the stream goes on with the next one.
    pub fn feed(&mut self, interleaved: &[i16], mut on_packet: impl FnMut(&[u8])) {
        let Self {
            encoder,
            framer,
            packet,
            failures,
        } = self;
        framer.push(interleaved, |pcm| {
            // SAFETY: live encoder; `pcm` holds PACKET_FRAMES stereo frames and `packet` is
            // writable for its whole length.
            let len = unsafe {
                opus_encode(
                    *encoder,
                    pcm.as_ptr(),
                    PACKET_FRAMES as c_int,
                    packet.as_mut_ptr(),
                    packet.len() as i32,
                )
            };
            if len > 0 && (len as usize) <= packet.len() {
                on_packet(&packet[..len as usize]);
            } else {
                *failures += 1;
            }
        });
    }

    /// Packets dropped because the encoder failed on them.
    pub fn failures(&self) -> u64 {
        self.failures
    }
}

impl Drop for PacketEncoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_encoder_create and destroyed once.
        unsafe { opus_encoder_destroy(self.encoder) };
    }
}

/// libopus decoder, 48 kHz stereo; used by tests and diagnostics.
pub struct OpusDecoder {
    decoder: *mut c_void,
}

// SAFETY: as for the encoder.
unsafe impl Send for OpusDecoder {}

impl OpusDecoder {
    /// Creates a 48 kHz stereo decoder.
    pub fn new() -> Result<Self, AudioError> {
        let mut err: c_int = 0;
        // SAFETY: valid rate and channel count; live out parameter.
        let decoder = unsafe { opus_decoder_create(RATE_HZ as i32, CHANNELS as c_int, &mut err) };
        if decoder.is_null() || err != OPUS_OK {
            return Err(AudioError::Opus(err));
        }
        Ok(Self { decoder })
    }

    /// Decodes one packet into interleaved stereo PCM.
    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<i16>, AudioError> {
        let mut pcm = vec![0i16; 5760 * CHANNELS];
        // SAFETY: live decoder; `pcm` holds 5760 stereo frames (120 ms, the largest packet).
        let n = unsafe {
            opus_decode(
                self.decoder,
                packet.as_ptr(),
                packet.len() as i32,
                pcm.as_mut_ptr(),
                5760,
                0,
            )
        };
        if n < 0 {
            return Err(AudioError::Opus(n));
        }
        pcm.truncate(n as usize * CHANNELS);
        Ok(pcm)
    }
}

impl Drop for OpusDecoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_decoder_create and destroyed once.
        unsafe { opus_decoder_destroy(self.decoder) };
    }
}
