//! Windows-only test helper: the libopus decoder used by the shared tests.

/// libopus decoder to 48 kHz stereo interleaved Int16.
pub(crate) struct OpusDecoder {
    inner: polter_win_media::audio::OpusDecoder,
}

impl OpusDecoder {
    pub(crate) fn new() -> Self {
        Self {
            inner: polter_win_media::audio::OpusDecoder::new().expect("opus decoder"),
        }
    }

    pub(crate) fn decode(&mut self, packet: &[u8]) -> Vec<i16> {
        self.inner.decode(packet).expect("opus_decode")
    }
}
