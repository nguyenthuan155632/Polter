//! OS-neutral half of the Windows encoder settings: the negotiated profile and level as the
//! Media Foundation encoder of `polter-win-media` takes them, and the even coded size it needs.
//! Built everywhere so the tests run on any development machine.
#![cfg_attr(not(target_os = "windows"), allow(dead_code))]

use crate::limits::{H264Level, H264Profile, ProfileLevel};

/// Codec, profile and `level_idc` (0: the encoder chooses).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WinProfile {
    /// H.264 with its profile.
    H264(H264Profile, u8),
    /// HEVC Main.
    Hevc(u8),
}

/// The Media Foundation settings for a negotiated profile and level.
pub(crate) fn win_profile(profile: ProfileLevel) -> WinProfile {
    match profile {
        ProfileLevel::HevcMainAuto => WinProfile::Hevc(0),
        ProfileLevel::H264(p, level) => WinProfile::H264(p, h264_level_idc(level)),
    }
}

/// `level_idc` of an H.264 level (31 for 3.1), 0 for an encoder-chosen one.
pub(crate) fn h264_level_idc(level: H264Level) -> u8 {
    match level {
        H264Level::L3_0 => 30,
        H264Level::L3_1 => 31,
        H264Level::L3_2 => 32,
        H264Level::L4_0 => 40,
        H264Level::L4_1 => 41,
        H264Level::L4_2 => 42,
        H264Level::L5_0 => 50,
        H264Level::L5_1 => 51,
        H264Level::L5_2 => 52,
        H264Level::Auto => 0,
    }
}

/// The coded size for a picture size: Media Foundation encoders take even sizes only, so odd
/// ones lose their last column or row (at least 2 x 2).
pub(crate) fn even_size(width: u32, height: u32) -> (u32, u32) {
    ((width & !1).max(2), (height & !1).max(2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_and_levels() {
        assert_eq!(
            win_profile(ProfileLevel::H264(H264Profile::High, H264Level::L5_1)),
            WinProfile::H264(H264Profile::High, 51)
        );
        assert_eq!(
            win_profile(ProfileLevel::H264(H264Profile::Baseline, H264Level::Auto)),
            WinProfile::H264(H264Profile::Baseline, 0)
        );
        assert_eq!(win_profile(ProfileLevel::HevcMainAuto), WinProfile::Hevc(0));
        assert_eq!(h264_level_idc(H264Level::L3_2), 32);
    }

    #[test]
    fn sizes_become_even() {
        assert_eq!(even_size(1920, 1080), (1920, 1080));
        assert_eq!(even_size(1281, 721), (1280, 720));
        assert_eq!(even_size(1, 0), (2, 2));
    }
}
