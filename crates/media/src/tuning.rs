//! Encoder quality settings and the pure decisions made from them.
//!
//! [`EncoderTuning::default`] is what the host uses; [`EncoderTuning::legacy`] reproduces the
//! encoder as it was before these settings existed, so the encode bench can compare both.

/// What matters most in the captured content, chosen by the viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContentPriority {
    /// Readable text: frame quality has a floor and the frame rate drops when the bitrate is
    /// short.
    #[default]
    Text,
    /// Smooth motion: every frame is sent, at whatever quality the bitrate allows.
    Motion,
}

impl ContentPriority {
    /// The priority a viewer names (`text` or `motion`); `None` for anything else.
    pub fn from_name(name: &str) -> Option<ContentPriority> {
        match name {
            "text" => Some(ContentPriority::Text),
            "motion" => Some(ContentPriority::Motion),
            _ => None,
        }
    }

    /// The name the viewer uses for this priority.
    pub fn name(self) -> &'static str {
        match self {
            ContentPriority::Text => "text",
            ContentPriority::Motion => "motion",
        }
    }
}

/// How VideoToolbox's "prioritize encoding speed over quality" is set (plain sessions only:
/// low-latency sessions do not support it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeedPreference {
    /// Always favour speed.
    Speed,
    /// Always favour quality.
    Quality,
    /// Favour quality when the frame size and rate leave encode-time headroom.
    Adaptive,
}

/// Encoder settings that trade picture quality against bitrate and encode time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderTuning {
    /// Percentage of the bandwidth-estimate target given to live frames.
    pub live_share_percent: i64,
    /// Ask for low-latency rate control for HEVC as well as for H.264.
    pub hevc_low_latency: bool,
    /// How encode speed is traded against quality.
    pub speed: SpeedPreference,
    /// Highest frame QP while [`ContentPriority::Text`] is in force; `None` leaves QP uncapped.
    pub text_max_qp: Option<i64>,
    /// Give every key frame a low expected frame rate and the full target, as key frames below
    /// 1.5 Mbps already get, so low-latency rate control does not drop the frames after it.
    pub pace_key_frames: bool,
}

/// Highest QP of the codecs (no cap).
pub const UNCAPPED_QP: i64 = 51;

impl EncoderTuning {
    /// The encoder as it behaved before tuning: 80% live share, plain rate control for HEVC,
    /// speed over quality, no QP cap.
    pub fn legacy() -> EncoderTuning {
        EncoderTuning {
            live_share_percent: 80,
            hevc_low_latency: false,
            speed: SpeedPreference::Speed,
            text_max_qp: None,
            pace_key_frames: false,
        }
    }

    /// Highest frame QP for a content priority.
    pub fn max_frame_qp(&self, priority: ContentPriority) -> i64 {
        match (priority, self.text_max_qp) {
            (ContentPriority::Text, Some(qp)) => qp.clamp(1, UNCAPPED_QP),
            _ => UNCAPPED_QP,
        }
    }

    /// Highest QP of the next frame. A key frame sent again because the encoder dropped the
    /// previous one is never capped: the viewer needs a picture before it needs a sharp one.
    pub fn frame_qp_cap(&self, priority: ContentPriority, key_frame_retry: bool) -> i64 {
        if key_frame_retry {
            UNCAPPED_QP
        } else {
            self.max_frame_qp(priority)
        }
    }
}

/// Largest pixel rate (pixels per second) at which [`SpeedPreference::Adaptive`] favours
/// quality: 2560x1440 at 30 fps. Above it, encoding favouring quality took longer than the frame
/// interval in the encode bench.
pub const QUALITY_PIXEL_RATE: i64 = 2560 * 1440 * 30;

/// Whether a new session should favour quality over encoding speed.
///
/// VideoToolbox accepts later changes of the preference but ignores them, so this is decided
/// when the session is created. Low-latency sessions do not support the preference at all.
pub fn favour_quality(speed: SpeedPreference, width: i64, height: i64, fps: i64) -> bool {
    match speed {
        SpeedPreference::Speed => false,
        SpeedPreference::Quality => true,
        SpeedPreference::Adaptive => width * height * fps.max(1) <= QUALITY_PIXEL_RATE,
    }
}

impl Default for EncoderTuning {
    /// The host's settings, each kept because the encode bench measured it better than the
    /// legacy one.
    fn default() -> EncoderTuning {
        EncoderTuning {
            // Without pacing, the frames after a key frame of 1.5 Mbps or more were dropped
            // for up to a second while low-latency rate control paid for the key frame.
            pace_key_frames: true,
            // Low-latency rate control is available for HEVC on current macOS and kept text
            // far sharper once still (the old plain sessions settled 0.01-0.03 SSIM lower).
            hevc_low_latency: true,
            // Caps of 36 and 40 dropped so many frames that stale pictures cost more than
            // sharper ones gained; 44 only drops frames the bitrate cannot carry.
            text_max_qp: Some(44),
            // Constant motion then produced 91% of the target with its busiest half second
            // under the target at 2 Mbps and more.
            live_share_percent: 90,
            // Plain sessions (when low-latency rate control is unavailable) favour quality up
            // to 2560x1440 at 30 fps, where encoding still fits the frame interval.
            speed: SpeedPreference::Adaptive,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_is_uncapped_speed_first() {
        let legacy = EncoderTuning::legacy();
        assert_eq!(legacy.max_frame_qp(ContentPriority::Text), UNCAPPED_QP);
        assert_eq!(legacy.max_frame_qp(ContentPriority::Motion), UNCAPPED_QP);
        assert_eq!(legacy.speed, SpeedPreference::Speed);
        assert_eq!(ContentPriority::default(), ContentPriority::Text);
        assert!(!legacy.pace_key_frames);
        assert!(EncoderTuning::default().pace_key_frames);
    }

    #[test]
    fn priorities_round_trip_through_their_names() {
        for priority in [ContentPriority::Text, ContentPriority::Motion] {
            assert_eq!(ContentPriority::from_name(priority.name()), Some(priority));
        }
        assert_eq!(ContentPriority::from_name("Motion"), None);
        assert_eq!(ContentPriority::from_name(""), None);
        assert_eq!(ContentPriority::from_name("speed"), None);
    }

    #[test]
    fn text_priority_caps_qp_except_key_frame_retries() {
        let tuning = EncoderTuning {
            text_max_qp: Some(40),
            ..EncoderTuning::legacy()
        };
        assert_eq!(tuning.max_frame_qp(ContentPriority::Text), 40);
        assert_eq!(tuning.max_frame_qp(ContentPriority::Motion), UNCAPPED_QP);
        assert_eq!(tuning.frame_qp_cap(ContentPriority::Text, false), 40);
        assert_eq!(
            tuning.frame_qp_cap(ContentPriority::Text, true),
            UNCAPPED_QP
        );
        assert_eq!(
            tuning.frame_qp_cap(ContentPriority::Motion, false),
            UNCAPPED_QP
        );
        let silly = EncoderTuning {
            text_max_qp: Some(80),
            ..EncoderTuning::legacy()
        };
        assert_eq!(silly.max_frame_qp(ContentPriority::Text), UNCAPPED_QP);
    }

    #[test]
    fn adaptive_speed_follows_the_pixel_rate() {
        use SpeedPreference::*;
        assert!(!favour_quality(Speed, 1280, 720, 30));
        assert!(favour_quality(Quality, 3840, 2160, 60));
        assert!(favour_quality(Adaptive, 2560, 1440, 30));
        assert!(favour_quality(Adaptive, 1920, 1080, 30));
        assert!(!favour_quality(Adaptive, 1920, 1080, 60));
        assert!(!favour_quality(Adaptive, 2560, 1440, 60));
        assert!(favour_quality(Adaptive, 1920, 1080, 0));
    }
}
