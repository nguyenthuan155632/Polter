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
}

/// Backend creating [`RtcSession`]s.
#[derive(Debug, Clone, Copy)]
pub struct RtcBackend {
    use_system_audio_capture: bool,
    config: BackendConfig,
}

impl RtcBackend {
    /// Backend whose sessions capture system audio when `use_system_audio_capture` is set.
    pub fn new(use_system_audio_capture: bool, config: BackendConfig) -> RtcBackend {
        RtcBackend {
            use_system_audio_capture,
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

    fn make_session(&self) -> Result<Arc<dyn MediaTransportSession>, MediaError> {
        let session = RtcSession::new(
            self.use_system_audio_capture,
            self.config.allow_software_encoder,
        )?;
        Ok(Arc::new(session))
    }
}

/// Registers the RTC backend (kind `rtc`) in `MediaTransportRegistry::shared()`, replacing any
/// earlier registration; `config` applies to every backend the registry creates.
pub fn register(config: BackendConfig) {
    MediaTransportRegistry::shared().register(
        MediaTransportBackendKind::Rtc,
        Arc::new(move |use_system_audio_capture| {
            Arc::new(RtcBackend::new(use_system_audio_capture, config))
                as Arc<dyn MediaTransportBackend>
        }),
    );
}
