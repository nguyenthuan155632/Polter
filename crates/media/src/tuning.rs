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

/// How VideoToolbox's "prioritize encoding speed over quality" is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeedPreference {
    /// Always favour speed.
    Speed,
    /// Always favour quality.
    Quality,
    /// Favour quality while the encode time leaves headroom in the frame interval.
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
        }
    }

    /// Highest frame QP for a content priority.
    pub fn max_frame_qp(&self, priority: ContentPriority) -> i64 {
        match (priority, self.text_max_qp) {
            (ContentPriority::Text, Some(qp)) => qp.clamp(1, UNCAPPED_QP),
            _ => UNCAPPED_QP,
        }
    }
}

impl Default for EncoderTuning {
    fn default() -> EncoderTuning {
        EncoderTuning::legacy()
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
    }
}
