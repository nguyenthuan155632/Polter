//! System audio capture: WASAPI loopback of the default playback device, 48 kHz stereo Int16,
//! on `polter-win-media`'s capture thread. A missing device only means silence; the thread
//! follows a change of the default device.

use crate::AudioError;

type PcmCallback = Box<dyn FnMut(&[i16]) + Send>;

/// Running system audio capture; dropping it without `stop` also stops it.
pub struct SystemAudioCapture {
    inner: polter_win_media::audio::SystemAudioCapture,
}

impl SystemAudioCapture {
    /// Starts capture in the background; `deliver_pcm` receives 48 kHz stereo interleaved Int16
    /// PCM on the capture thread. Failures are retried in the background.
    pub fn start(deliver_pcm: PcmCallback) -> Self {
        Self {
            inner: polter_win_media::audio::SystemAudioCapture::start(deliver_pcm),
        }
    }

    /// Like `start`, but waits for the first open of the stream and returns its error.
    pub fn try_start(deliver_pcm: PcmCallback) -> Result<Self, AudioError> {
        polter_win_media::audio::SystemAudioCapture::try_start(deliver_pcm)
            .map(|inner| Self { inner })
            .map_err(|e| AudioError::Capture(e.to_string()))
    }

    /// Stops capture and waits for the thread.
    pub fn stop(self) {
        self.inner.stop();
    }
}
