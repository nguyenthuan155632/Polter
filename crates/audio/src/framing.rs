//! Opus stream settings shared by every platform, and the gathering of incoming PCM into whole
//! 20 ms packets before it reaches the platform encoder.

/// PCM frames per Opus packet (20 ms at 48 kHz).
pub const PACKET_FRAMES: usize = 960;
/// Interleaved channel count of the PCM input and of the Opus stream.
pub const CHANNELS: usize = 2;
/// Sample rate of the PCM input and of the Opus stream, in Hz.
pub const RATE_HZ: f64 = 48_000.0;
/// Encoder bit rate, in bits per second.
pub const OPUS_BPS: u32 = 128_000;
/// Size of the encoded-packet output buffer, in bytes (the largest Opus packet).
pub const OUTPUT_BUFFER_SIZE: usize = 1275;
/// Interleaved samples in one packet of PCM.
pub(crate) const PACKET_SAMPLES: usize = PACKET_FRAMES * CHANNELS;

/// Gathers interleaved stereo PCM until a whole packet is pending.
pub(crate) struct PcmFramer {
    /// Interleaved samples waiting for the packet to fill; never grows past one packet.
    pending: Vec<i16>,
}

impl PcmFramer {
    pub(crate) fn new() -> Self {
        Self {
            pending: Vec::with_capacity(PACKET_SAMPLES),
        }
    }

    /// Appends PCM and calls `on_full` with each complete packet of `PACKET_SAMPLES` samples.
    /// A trailing sample without its stereo partner is ignored.
    pub(crate) fn push(&mut self, interleaved_int16: &[i16], mut on_full: impl FnMut(&[i16])) {
        let whole_frames = interleaved_int16.len() / CHANNELS * CHANNELS;
        let mut rest = &interleaved_int16[..whole_frames];
        while !rest.is_empty() {
            let room = PACKET_SAMPLES - self.pending.len();
            let (head, tail) = rest.split_at(room.min(rest.len()));
            self.pending.extend_from_slice(head);
            rest = tail;
            if self.pending.len() == PACKET_SAMPLES {
                on_full(&self.pending);
                self.pending.clear();
            }
        }
    }
}
