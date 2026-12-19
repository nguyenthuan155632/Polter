//! The RTC transport backend and its registration in the media engine's registry.

use std::sync::Arc;

use polter_media::{
    MediaError, MediaTransportBackend, MediaTransportBackendKind, MediaTransportRegistry,
    MediaTransportSession,
};

use crate::session::RtcSession;

/// App settings the backend needs (the app reads them from its environment).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackendConfig {
    /// Allow the software VideoToolbox encoder when no hardware encoder can be created
    /// (the app's "allow software encoder" switch, `"1"` in its environment).
    pub allow_software_encoder: bool,
    /// Offer forward error correction (ULPFEC in RED) for video to viewers whose offer
    /// carries it (the app's `POLTER_VIDEO_FEC` switch, `"1"` in its environment).
    pub video_fec: bool,
}

/// Backend creating [`RtcSession`]s.
#[derive(Debug, Clone, Copy)]
pub struct RtcBackend {
    system_audio: bool,
    config: BackendConfig,
}

impl RtcBackend {
    /// Backend whose sessions capture system audio when `system_audio` is set.
    pub fn new(system_audio: bool, config: BackendConfig) -> RtcBackend {
        RtcBackend {
            system_audio,
            config,
        }
    }
}

impl MediaTransportBackend for RtcBackend {
    fn kind(&self) -> MediaTransportBackendKind {
        MediaTransportBackendKind::Rtc
    }

    fn supported_codecs(&self) -> Vec<String> {
        polter_media::supported_codecs()
    }

    #[cfg(target_os = "macos")]
    fn supported_colours(&self) -> Vec<String> {
        polter_media::supported_colour_formats()
            .into_iter()
            .map(|colour| colour.name().to_string())
            .collect()
    }

    fn make_session(&self) -> Result<Arc<dyn MediaTransportSession>, MediaError> {
        let session = RtcSession::new(self.system_audio, self.config.allow_software_encoder)?;
        session.set_video_fec(self.config.video_fec);
        Ok(Arc::new(session))
    }
}

/// Registers the RTC backend (kind `rtc`) in `MediaTransportRegistry::shared()`, replacing any
/// earlier registration; `config` applies to every backend the registry creates.
pub fn register(config: BackendConfig) {
    MediaTransportRegistry::shared().register(
        MediaTransportBackendKind::Rtc,
        Arc::new(move |system_audio| {
            Arc::new(RtcBackend::new(system_audio, config)) as Arc<dyn MediaTransportBackend>
        }),
    );
}
