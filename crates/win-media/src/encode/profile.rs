//! Profile and level selection from the negotiated SDP, matching `crates/media/src/limits.rs`:
//! `profile-level-id` 42xxxx is (constrained) Baseline, 4dxxxx Main, 64xxxx High; the level
//! byte is used when it is a known level (3.0 to 5.2), else High falls back to 5.0 and the
//! others let the encoder choose. HEVC is Main with the negotiated `level-id`
//! (`max-recv-level-id` first), level 5.1 by default.

/// H.264 profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum H264Profile {
    /// Constrained Baseline (`42`).
    Baseline,
    /// Main (`4d`).
    Main,
    /// High (`64`).
    High,
}

/// What the encoder is asked to produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecProfile {
    /// H.264 with a profile and a `level_idc` (0: encoder chooses).
    H264 {
        /// Profile.
        profile: H264Profile,
        /// `level_idc` (31 for level 3.1), 0 for automatic.
        level_idc: u8,
    },
    /// HEVC Main with a `general_level_idc` (153 for level 5.1), 0 for automatic.
    Hevc {
        /// `general_level_idc`, 0 for automatic.
        level_idc: u8,
    },
}

const KNOWN_H264_LEVELS: [u8; 9] = [30, 31, 32, 40, 41, 42, 50, 51, 52];
const KNOWN_HEVC_LEVELS: [u8; 10] = [90, 93, 120, 123, 150, 153, 156, 180, 183, 186];

impl CodecProfile {
    /// From an H.264 `profile-level-id` (six hex digits, any case).
    pub fn h264_from_sdp(profile_level_id: &str) -> CodecProfile {
        let lower = profile_level_id.to_ascii_lowercase();
        let six = lower.len() == 6 && lower.chars().all(|c| c.is_ascii_hexdigit());
        let profile_code = if six { &lower[..2] } else { "64" };
        let level = if six {
            u8::from_str_radix(&lower[4..], 16).unwrap_or(0)
        } else {
            50
        };
        let known = KNOWN_H264_LEVELS.contains(&level);
        match profile_code {
            "42" => CodecProfile::H264 {
                profile: H264Profile::Baseline,
                level_idc: if known { level } else { 0 },
            },
            "4d" => CodecProfile::H264 {
                profile: H264Profile::Main,
                level_idc: if known { level } else { 0 },
            },
            "64" => CodecProfile::H264 {
                profile: H264Profile::High,
                level_idc: if known { level } else { 50 },
            },
            _ => CodecProfile::H264 {
                profile: H264Profile::Baseline,
                level_idc: 0,
            },
        }
    }

    /// From an HEVC `fmtp` line: the higher of `max-recv-level-id` (else `level-id`) and a
    /// verified client level, rounded down to a known level; 5.1 when neither is given.
    pub fn hevc_from_sdp(fmtp: &str, verified_level: Option<i64>) -> CodecProfile {
        let mut level_id = None;
        let mut recv_cap = None;
        for part in fmtp.split(';') {
            let Some((k, v)) = part.split_once('=') else {
                continue;
            };
            let Ok(v) = v.trim().parse::<i64>() else {
                continue;
            };
            match k.trim().to_ascii_lowercase().as_str() {
                "max-recv-level-id" => recv_cap = Some(v),
                "level-id" => level_id = Some(v),
                _ => {}
            }
        }
        let verified =
            verified_level.filter(|l| KNOWN_HEVC_LEVELS.contains(&(*l as u8)) && *l <= 255);
        let level = match [recv_cap.or(level_id), verified]
            .into_iter()
            .flatten()
            .max()
        {
            Some(l) => KNOWN_HEVC_LEVELS
                .iter()
                .copied()
                .filter(|k| i64::from(*k) <= l)
                .max()
                .unwrap_or(90),
            None => 153,
        };
        CodecProfile::Hevc { level_idc: level }
    }

    /// Whether this is HEVC.
    pub fn is_hevc(&self) -> bool {
        matches!(self, CodecProfile::Hevc { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h264_matches_the_shared_limits() {
        assert_eq!(
            CodecProfile::h264_from_sdp("42e01f"),
            CodecProfile::H264 {
                profile: H264Profile::Baseline,
                level_idc: 31
            }
        );
        assert_eq!(
            CodecProfile::h264_from_sdp("4D0034"),
            CodecProfile::H264 {
                profile: H264Profile::Main,
                level_idc: 52
            }
        );
        assert_eq!(
            CodecProfile::h264_from_sdp("640c1f"),
            CodecProfile::H264 {
                profile: H264Profile::High,
                level_idc: 31
            }
        );
        assert_eq!(
            CodecProfile::h264_from_sdp(""),
            CodecProfile::H264 {
                profile: H264Profile::High,
                level_idc: 50
            }
        );
        assert_eq!(
            CodecProfile::h264_from_sdp("42e0ff"),
            CodecProfile::H264 {
                profile: H264Profile::Baseline,
                level_idc: 0
            }
        );
        assert_eq!(
            CodecProfile::h264_from_sdp("580028"),
            CodecProfile::H264 {
                profile: H264Profile::Baseline,
                level_idc: 0
            }
        );
        assert_eq!(
            CodecProfile::h264_from_sdp("6400ff"),
            CodecProfile::H264 {
                profile: H264Profile::High,
                level_idc: 50
            }
        );
    }

    #[test]
    fn hevc_matches_the_shared_limits() {
        assert_eq!(
            CodecProfile::hevc_from_sdp("", None),
            CodecProfile::Hevc { level_idc: 153 }
        );
        assert_eq!(
            CodecProfile::hevc_from_sdp("level-id=100", None),
            CodecProfile::Hevc { level_idc: 93 }
        );
        assert_eq!(
            CodecProfile::hevc_from_sdp("level-id=30", None),
            CodecProfile::Hevc { level_idc: 90 }
        );
        assert_eq!(
            CodecProfile::hevc_from_sdp(" Level-ID = 120 ; max-recv-level-id=156", None),
            CodecProfile::Hevc { level_idc: 156 }
        );
        assert_eq!(
            CodecProfile::hevc_from_sdp("level-id=abc", Some(999)),
            CodecProfile::Hevc { level_idc: 153 }
        );
        assert_eq!(
            CodecProfile::hevc_from_sdp("level-id=93", Some(150)),
            CodecProfile::Hevc { level_idc: 150 }
        );
    }
}
