//! The media transport the app streams with, obtained only through the registry.

use std::sync::Arc;

use polter_media::{
    MediaError, MediaTransportBackend, MediaTransportBackendKind, MediaTransportRegistry,
    MediaTransportSession,
};

/// Environment switch allowing the software video encoder when `"1"`.
pub const ALLOW_SOFTWARE_ENCODER_VARIABLE: &str = "POLTER_ALLOW_SW_ENCODER";

/// Environment switch offering forward error correction for video when `"1"`.
pub const VIDEO_FEC_VARIABLE: &str = "POLTER_VIDEO_FEC";

/// Whether the software encoder switch is on (exactly `"1"`; any other value is off).
pub fn allow_software_encoder(raw: Option<&str>) -> bool {
    raw == Some("1")
}

/// Whether the forward error correction switch is on (exactly `"1"`; any other value is off).
pub fn video_fec(raw: Option<&str>) -> bool {
    raw == Some("1")
}

/// Registers the WebRTC session backend (configuration name `rtc`) with the shared registry.
/// Called once at startup, before the server can receive an offer.
pub fn register_transports() {
    let raw = std::env::var(ALLOW_SOFTWARE_ENCODER_VARIABLE).ok();
    let fec = std::env::var(VIDEO_FEC_VARIABLE).ok();
    polter_session::register(polter_session::BackendConfig {
        allow_software_encoder: allow_software_encoder(raw.as_deref()),
        video_fec: video_fec(fec.as_deref()),
    });
}

/// Stand-in used when no backend of the configured kind is registered: no codecs, and every
/// session creation fails with the registry's error.
pub struct UnavailableBackend {
    kind: MediaTransportBackendKind,
    error: MediaError,
}

impl UnavailableBackend {
    /// Stand-in for an unregistered `rtc` backend.
    pub fn new() -> UnavailableBackend {
        UnavailableBackend {
            kind: MediaTransportBackendKind::Rtc,
            error: MediaError::BackendNotRegistered(
                MediaTransportBackendKind::Rtc.raw_value().to_string(),
            ),
        }
    }
}

impl Default for UnavailableBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaTransportBackend for UnavailableBackend {
    fn kind(&self) -> MediaTransportBackendKind {
        self.kind
    }

    fn supported_codecs(&self) -> Vec<String> {
        Vec::new()
    }

    fn make_session(&self) -> Result<Arc<dyn MediaTransportSession>, MediaError> {
        Err(self.error.clone())
    }
}

/// The backend of the configured kind (`<CLI>_MEDIA_BACKEND`, default `rtc`), with system
/// audio capture, or an [`UnavailableBackend`] carrying the registry's error.
pub fn make_backend() -> Arc<dyn MediaTransportBackend> {
    let variable = format!(
        "{}_MEDIA_BACKEND",
        polter_brand::CLI_NAME.to_ascii_uppercase()
    );
    let raw = std::env::var(variable).ok();
    let kind = MediaTransportRegistry::configured_kind(raw.as_deref());
    match MediaTransportRegistry::shared().make_backend(kind, true) {
        Ok(backend) => backend,
        Err(error) => Arc::new(UnavailableBackend { kind, error }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_backend_reports_the_registry_error() {
        let backend = UnavailableBackend {
            kind: MediaTransportBackendKind::Rtc,
            error: MediaError::BackendNotRegistered("rtc".into()),
        };
        assert!(backend.supported_codecs().is_empty());
        let message = match backend.make_session() {
            Err(e) => e.to_string(),
            Ok(_) => String::new(),
        };
        assert_eq!(message, "Media backend 'rtc' is not registered.");
    }

    #[test]
    fn software_encoder_switch_is_exactly_one() {
        assert!(allow_software_encoder(Some("1")));
        for raw in [None, Some(""), Some("0"), Some("true"), Some(" 1")] {
            assert!(!allow_software_encoder(raw));
        }
    }

    #[test]
    fn video_fec_switch_is_exactly_one() {
        assert!(video_fec(Some("1")));
        for raw in [None, Some(""), Some("0"), Some("true"), Some("1 ")] {
            assert!(!video_fec(raw));
        }
    }

    #[test]
    fn registered_backend_is_rtc() {
        register_transports();
        let backend = MediaTransportRegistry::shared()
            .make_backend(MediaTransportBackendKind::Rtc, false)
            .ok()
            .map(|b| b.kind());
        assert_eq!(backend, Some(MediaTransportBackendKind::Rtc));
    }
}
