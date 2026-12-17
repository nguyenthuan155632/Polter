//! libopus encoder: 48 kHz stereo interleaved Int16 PCM in, one Opus packet (960 frames,
//! 20 ms, 128 kbps) out each time a full packet of PCM has been gathered.

use std::ffi::{c_int, c_void};

use super::opus::{
    opus, Opus, MISSING, OPUS_APPLICATION_AUDIO, OPUS_OK, OPUS_SET_BITRATE_REQUEST,
    OPUS_SET_COMPLEXITY_REQUEST, OPUS_SET_SIGNAL_REQUEST, OPUS_SET_VBR_REQUEST, OPUS_SIGNAL_MUSIC,
};
use crate::framing::{PcmFramer, CHANNELS, OPUS_BPS, OUTPUT_BUFFER_SIZE, PACKET_FRAMES};
use crate::AudioError;

/// Opus encoder on libopus. PCM is gathered until one packet's worth is pending.
pub struct PacketEncoder {
    lib: &'static Opus,
    encoder: *mut c_void,
    framer: PcmFramer,
    packet: Vec<u8>,
}

// SAFETY: the libopus encoder state is owned exclusively by this value and only used through
// `&mut self`; libopus keeps no thread-local state.
unsafe impl Send for PacketEncoder {}

impl PacketEncoder {
    /// Creates a 48 kHz stereo encoder at 128 kbps (VBR, music signal).
    pub fn new() -> Result<Self, AudioError> {
        let lib = opus().ok_or(AudioError::MissingLibrary(MISSING))?;
        let mut err: c_int = 0;
        // SAFETY: valid rate, channel count and application; `err` is a live out parameter.
        let encoder = unsafe {
            (lib.encoder_create)(48_000, CHANNELS as c_int, OPUS_APPLICATION_AUDIO, &mut err)
        };
        if encoder.is_null() || err != OPUS_OK {
            return Err(AudioError::Opus(err));
        }
        let this = Self {
            lib,
            encoder,
            framer: PcmFramer::new(),
            packet: vec![0; OUTPUT_BUFFER_SIZE],
        };
        for (request, value) in [
            (OPUS_SET_BITRATE_REQUEST, OPUS_BPS as i32),
            (OPUS_SET_VBR_REQUEST, 1),
            (OPUS_SET_COMPLEXITY_REQUEST, 10),
            (OPUS_SET_SIGNAL_REQUEST, OPUS_SIGNAL_MUSIC),
        ] {
            // SAFETY: live encoder; each of these requests takes exactly one opus_int32.
            let status = unsafe { (lib.encoder_ctl)(encoder, request, value) };
            if status != OPUS_OK {
                return Err(AudioError::Opus(status));
            }
        }
        Ok(this)
    }

    /// Appends interleaved stereo Int16 PCM and calls `on_packet` for each encoded 960-frame
    /// packet. A trailing sample without its stereo partner is ignored.
    pub fn feed(&mut self, interleaved_int16: &[i16], mut on_packet: impl FnMut(&[u8])) {
        let Self {
            lib,
            encoder,
            framer,
            packet,
        } = self;
        framer.push(interleaved_int16, |pcm| {
            // SAFETY: live encoder; `pcm` holds exactly PACKET_FRAMES stereo frames and
            // `packet` is writable for its full length.
            let len = unsafe {
                (lib.encode)(
                    *encoder,
                    pcm.as_ptr(),
                    PACKET_FRAMES as c_int,
                    packet.as_mut_ptr(),
                    packet.len() as i32,
                )
            };
            // A negative length is an error; drop the packet and carry on.
            if len > 0 && (len as usize) <= packet.len() {
                on_packet(&packet[..len as usize]);
            }
        });
    }
}

impl Drop for PacketEncoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_encoder_create and destroyed exactly once.
        unsafe { (self.lib.encoder_destroy)(self.encoder) };
    }
}
