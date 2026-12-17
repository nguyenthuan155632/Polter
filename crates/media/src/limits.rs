//! Codec level limits, the negotiated profile/level resolution and the capture size fit.

/// Per-picture and per-second size budget of a codec level.
///
/// H.264 counts 16x16 macroblocks (`block_edge` 16); HEVC counts luma samples (`block_edge` 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureLimits {
    /// Edge of one counted block in pixels.
    pub block_edge: i64,
    /// Largest picture, in blocks.
    pub frame_budget: i64,
    /// Largest block rate, in blocks per second.
    pub rate_budget: i64,
}

impl CaptureLimits {
    /// HEVC Main tier limits keyed by `level-id` (30 x level number).
    pub const HEVC_TIERS: [(i64, CaptureLimits); 10] = [
        (90, CaptureLimits::hevc(552_960, 16_588_800)),
        (93, CaptureLimits::hevc(983_040, 33_177_600)),
        (120, CaptureLimits::hevc(2_228_224, 66_846_720)),
        (123, CaptureLimits::hevc(2_228_224, 133_693_440)),
        (150, CaptureLimits::hevc(8_912_896, 267_386_880)),
        (153, CaptureLimits::hevc(8_912_896, 534_773_760)),
        (156, CaptureLimits::hevc(8_912_896, 1_069_547_520)),
        (180, CaptureLimits::hevc(35_651_584, 1_069_547_520)),
        (183, CaptureLimits::hevc(35_651_584, 2_139_095_040)),
        (186, CaptureLimits::hevc(35_651_584, 4_278_190_080)),
    ];

    const fn hevc(frame: i64, second: i64) -> CaptureLimits {
        CaptureLimits {
            block_edge: 1,
            frame_budget: frame,
            rate_budget: second,
        }
    }

    /// Limits of one HEVC `level-id`, if it is a known level.
    pub fn hevc_level(level_code: i64) -> Option<CaptureLimits> {
        Self::HEVC_TIERS
            .iter()
            .find(|(key, _)| *key == level_code)
            .map(|(_, limits)| *limits)
    }
}

/// H.264 profile named by a VideoToolbox profile/level constant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum H264Profile {
    /// Constrained baseline (`42`).
    Baseline,
    /// Main (`4d`).
    Main,
    /// High (`64`).
    High,
}

/// H.264 level named by a VideoToolbox profile/level constant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum H264Level {
    /// Level 3.0.
    L3_0,
    /// Level 3.1.
    L3_1,
    /// Level 3.2.
    L3_2,
    /// Level 4.0.
    L4_0,
    /// Level 4.1.
    L4_1,
    /// Level 4.2.
    L4_2,
    /// Level 5.0.
    L5_0,
    /// Level 5.1.
    L5_1,
    /// Level 5.2.
    L5_2,
    /// Encoder-chosen level.
    Auto,
}

/// VideoToolbox `kVTProfileLevel_*` value the encoder is configured with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileLevel {
    /// One of the `kVTProfileLevel_H264_*` constants.
    H264(H264Profile, H264Level),
    /// `kVTProfileLevel_HEVC_Main_AutoLevel`.
    HevcMainAuto,
}

impl ProfileLevel {
    /// String value of the VideoToolbox constant, e.g. `H264_High_5_0`.
    pub fn name(self) -> &'static str {
        use H264Level::*;
        use H264Profile::*;
        match self {
            ProfileLevel::HevcMainAuto => "HEVC_Main_AutoLevel",
            ProfileLevel::H264(profile, level) => match (profile, level) {
                (Baseline, L3_0) => "H264_Baseline_3_0",
                (Baseline, L3_1) => "H264_Baseline_3_1",
                (Baseline, L3_2) => "H264_Baseline_3_2",
                (Baseline, L4_0) => "H264_Baseline_4_0",
                (Baseline, L4_1) => "H264_Baseline_4_1",
                (Baseline, L4_2) => "H264_Baseline_4_2",
                (Baseline, L5_0) => "H264_Baseline_5_0",
                (Baseline, L5_1) => "H264_Baseline_5_1",
                (Baseline, L5_2) => "H264_Baseline_5_2",
                (Baseline, Auto) => "H264_Baseline_AutoLevel",
                (Main, L3_0) => "H264_Main_3_0",
                (Main, L3_1) => "H264_Main_3_1",
                (Main, L3_2) => "H264_Main_3_2",
                (Main, L4_0) => "H264_Main_4_0",
                (Main, L4_1) => "H264_Main_4_1",
                (Main, L4_2) => "H264_Main_4_2",
                (Main, L5_0) => "H264_Main_5_0",
                (Main, L5_1) => "H264_Main_5_1",
                (Main, L5_2) => "H264_Main_5_2",
                (Main, Auto) => "H264_Main_AutoLevel",
                (High, L3_0) => "H264_High_3_0",
                (High, L3_1) => "H264_High_3_1",
                (High, L3_2) => "H264_High_3_2",
                (High, L4_0) => "H264_High_4_0",
                (High, L4_1) => "H264_High_4_1",
                (High, L4_2) => "H264_High_4_2",
                (High, L5_0) => "H264_High_5_0",
                (High, L5_1) => "H264_High_5_1",
                (High, L5_2) => "H264_High_5_2",
                (High, Auto) => "H264_High_AutoLevel",
            },
        }
    }
}

/// One H.264 High level: its VideoToolbox constant and its Table A-1 macroblock limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AvcLevel {
    /// VideoToolbox profile/level constant.
    pub profile: ProfileLevel,
    /// Maximum macroblocks per picture.
    pub block_budget: i64,
    /// Maximum macroblocks per second.
    pub rate_budget: i64,
}

impl AvcLevel {
    /// Known High levels keyed by `profile-level-id`.
    pub const FORMATS: [(&'static str, AvcLevel); 9] = [
        ("64001e", Self::high(H264Level::L3_0, 1620, 40500)),
        ("64001f", Self::high(H264Level::L3_1, 3600, 108_000)),
        ("640020", Self::high(H264Level::L3_2, 5120, 216_000)),
        ("640028", Self::high(H264Level::L4_0, 8192, 245_760)),
        ("640029", Self::high(H264Level::L4_1, 8192, 245_760)),
        ("64002a", Self::high(H264Level::L4_2, 8704, 522_240)),
        ("640032", Self::high(H264Level::L5_0, 22080, 589_824)),
        ("640033", Self::high(H264Level::L5_1, 36864, 983_040)),
        ("640034", Self::high(H264Level::L5_2, 36864, 2_073_600)),
    ];

    const fn high(level: H264Level, frame: i64, second: i64) -> AvcLevel {
        AvcLevel {
            profile: ProfileLevel::H264(H264Profile::High, level),
            block_budget: frame,
            rate_budget: second,
        }
    }

    /// Looks up a High level by its six-digit lowercase `profile-level-id`.
    pub fn format(profile_level_id: &str) -> Option<AvcLevel> {
        Self::FORMATS
            .iter()
            .find(|(key, _)| *key == profile_level_id)
            .map(|(_, level)| *level)
    }

    /// The level's limits counted in 16x16 macroblocks.
    pub fn capture_limits(&self) -> CaptureLimits {
        CaptureLimits {
            block_edge: 16,
            frame_budget: self.block_budget,
            rate_budget: self.rate_budget,
        }
    }

    fn format_or_level_5(level_code_hex: &str) -> AvcLevel {
        let fallback = Self::FORMATS[6].1;
        Self::format(&format!("6400{level_code_hex}")).unwrap_or(fallback)
    }
}

/// Character set of Foundation's `CharacterSet.whitespaces`: tab and the space separators.
fn is_inline_whitespace(c: char) -> bool {
    c == '\t'
        || (c.is_whitespace()
            && !matches!(
                c,
                '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}'
            ))
}

fn trim_inline_whitespace(s: &str) -> &str {
    s.trim_matches(is_inline_whitespace)
}

/// Splits on `separator` at most `max_splits` times: empty pieces are dropped and do not
/// count towards `max_splits`.
pub(crate) fn split_omitting_empty(s: &str, separator: char, max_splits: usize) -> Vec<&str> {
    let mut result = Vec::new();
    if max_splits == 0 || s.is_empty() {
        if !s.is_empty() {
            result.push(s);
        }
        return result;
    }
    let mut start = 0;
    for (index, c) in s.char_indices() {
        if index < start {
            continue;
        }
        if c == separator {
            let appended = if start == index {
                false
            } else {
                result.push(&s[start..index]);
                true
            };
            start = index + c.len_utf8();
            if appended && result.len() == max_splits {
                break;
            }
        }
    }
    if start != s.len() {
        result.push(&s[start..]);
    }
    result
}

/// Picks the HEVC limits from a negotiated `fmtp` line and the client's verified level.
///
/// The higher of the SDP level (`max-recv-level-id`, else `level-id`) and a known verified
/// level wins, rounded down to a known level; with neither, level 5.1 (153) is used.
pub fn resolve_hevc_limits(fmtp: &str, verified_client_level: Option<i64>) -> CaptureLimits {
    let mut level_code: Option<i64> = None;
    let mut recv_level_cap: Option<i64> = None;
    for part in split_omitting_empty(fmtp, ';', usize::MAX) {
        let kv = split_omitting_empty(trim_inline_whitespace(part), '=', 1);
        if kv.len() != 2 {
            continue;
        }
        let Ok(val) = trim_inline_whitespace(kv[1]).parse::<i64>() else {
            continue;
        };
        match trim_inline_whitespace(kv[0]).to_lowercase().as_str() {
            "max-recv-level-id" => recv_level_cap = Some(val),
            "level-id" => level_code = Some(val),
            _ => {}
        }
    }
    let level_in_sdp = recv_level_cap.or(level_code);
    let verified =
        verified_client_level.filter(|level| CaptureLimits::hevc_level(*level).is_some());
    let effective = [level_in_sdp, verified].into_iter().flatten().max();
    if let Some(effective_level) = effective {
        let keys = CaptureLimits::HEVC_TIERS.iter().map(|(key, _)| *key);
        let lowest = keys.clone().min().unwrap_or(90);
        let key = keys
            .filter(|key| *key <= effective_level)
            .max()
            .unwrap_or(lowest);
        return CaptureLimits::hevc_level(key).unwrap_or(CaptureLimits::HEVC_TIERS[0].1);
    }
    CaptureLimits::HEVC_TIERS[5].1
}

/// Maps an H.264 `profile-level-id` to the VideoToolbox profile/level and the High-level limits.
pub fn resolve_h264_profile_and_limits(profile_id: &str) -> (ProfileLevel, CaptureLimits) {
    let lower = profile_id.to_lowercase();
    let chars: Vec<char> = lower.chars().collect();
    let six = chars.len() == 6;
    let level_code_hex: String = if six {
        chars[4..].iter().collect()
    } else {
        "32".to_string()
    };
    let limits = AvcLevel::format_or_level_5(&level_code_hex).capture_limits();

    let profile_code: String = if six {
        chars[..2].iter().collect()
    } else {
        "64".to_string()
    };
    let level = match level_code_hex.as_str() {
        "1e" => H264Level::L3_0,
        "1f" => H264Level::L3_1,
        "20" => H264Level::L3_2,
        "28" => H264Level::L4_0,
        "29" => H264Level::L4_1,
        "2a" => H264Level::L4_2,
        "32" => H264Level::L5_0,
        "33" => H264Level::L5_1,
        "34" => H264Level::L5_2,
        _ => H264Level::Auto,
    };
    let toolbox_profile = match profile_code.as_str() {
        "42" => ProfileLevel::H264(H264Profile::Baseline, level),
        "4d" => ProfileLevel::H264(H264Profile::Main, level),
        "64" => AvcLevel::format_or_level_5(&level_code_hex).profile,
        _ => ProfileLevel::H264(H264Profile::Baseline, H264Level::Auto),
    };
    (toolbox_profile, limits)
}

/// Largest even capture size within the codec budget at `fps` and within `size_limit`,
/// keeping the source aspect ratio exact when the even pixel grid allows it.
pub fn fit_pixels(
    width: i64,
    height: i64,
    fps: i64,
    limits: CaptureLimits,
    size_limit: Option<(i64, i64)>,
) -> (i64, i64) {
    let width = (width / 2 * 2).max(2);
    let height = (height / 2 * 2).max(2);
    let widest = match size_limit {
        Some((w, _)) if w > 0 => w,
        _ => i64::MAX,
    };
    let tallest = match size_limit {
        Some((_, h)) if h > 0 => h,
        _ => i64::MAX,
    };
    // A zero frame rate cannot divide the per-second limit; use the per-frame limit.
    let per_second = limits
        .rate_budget
        .checked_div(fps)
        .unwrap_or(limits.frame_budget);
    let budget = limits.frame_budget.min(per_second);
    let block = limits.block_edge;
    let fits = |w: i64, h: i64| -> bool {
        w <= widest
            && h <= tallest
            && ((w + block - 1) / block) * ((h + block - 1) / block) <= budget
    };
    if fits(width, height) {
        return (width, height);
    }
    // Search a proportional scale and round each output dimension to even pixels.
    let mut low = 0.0f64;
    let mut high = 1.0f64;
    for _ in 0..50 {
        let scale = (low + high) / 2.0;
        let w = (((width as f64) * scale) as i64 / 2 * 2).max(2);
        let h = (((height as f64) * scale) as i64 / 2 * 2).max(2);
        if fits(w, h) {
            low = scale;
        } else {
            high = scale;
        }
    }
    let w = (((width as f64) * low) as i64 / 2 * 2).max(2);
    let h = (((height as f64) * low) as i64 / 2 * 2).max(2);
    // Use the exact source aspect ratio when it fits in the even pixel grid.
    let mut a = width;
    let mut b = height;
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    let cell_wide = width / a * 2;
    let cell_high = height / a * 2;
    let units = (w / cell_wide).min(h / cell_high);
    if units > 0 {
        return (cell_wide * units, cell_high * units);
    }
    (w, h)
}

/// Even pixel size of a display: `max(2, round(v) / 2 * 2)` for each dimension.
pub fn even_display_size(width: f64, height: f64) -> (i64, i64) {
    (
        ((width.round() as i64) / 2 * 2).max(2),
        ((height.round() as i64) / 2 * 2).max(2),
    )
}

/// Pixel size of a still of a window `points` in size at `scale` pixels per point: the
/// window's shape, at most `max_width` pixels wide and never larger than the window itself.
/// `None` for an empty window.
pub fn still_size(points: (f64, f64), scale: f64, max_width: u32) -> Option<(u32, u32)> {
    let (width, height) = points;
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    if !(width.is_finite() && height.is_finite() && width >= 1.0 && height >= 1.0) {
        return None;
    }
    let out_width = (width * scale)
        .round()
        .clamp(1.0, f64::from(max_width.max(1)));
    let out_height = (out_width * height / width).round().max(1.0);
    Some((out_width as u32, out_height as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_drops_empty_pieces() {
        assert_eq!(split_omitting_empty("a=1", '=', 1), vec!["a", "1"]);
        assert_eq!(split_omitting_empty("=5", '=', 1), vec!["5"]);
        assert_eq!(split_omitting_empty("a=", '=', 1), vec!["a"]);
        assert_eq!(split_omitting_empty("=a=5", '=', 1), vec!["a", "5"]);
        assert_eq!(split_omitting_empty("a==5", '=', 1), vec!["a", "=5"]);
        assert_eq!(
            split_omitting_empty(";;a;b;", ';', usize::MAX),
            vec!["a", "b"]
        );
        assert!(split_omitting_empty("", ';', usize::MAX).is_empty());
    }

    #[test]
    fn hevc_limits_default_and_rounding() {
        assert_eq!(
            resolve_hevc_limits("", None),
            CaptureLimits::hevc_level(153).unwrap()
        );
        assert_eq!(
            resolve_hevc_limits("level-id=100", None),
            CaptureLimits::hevc_level(93).unwrap()
        );
        assert_eq!(
            resolve_hevc_limits("level-id=30", None),
            CaptureLimits::hevc_level(90).unwrap()
        );
        assert_eq!(
            resolve_hevc_limits(" Level-ID = 120 ; max-recv-level-id=156", None),
            CaptureLimits::hevc_level(156).unwrap()
        );
        assert_eq!(
            resolve_hevc_limits("level-id=abc", Some(999)),
            CaptureLimits::hevc_level(153).unwrap()
        );
    }

    #[test]
    fn h264_profiles() {
        let (p, l) = resolve_h264_profile_and_limits("42e01f");
        assert_eq!(
            p,
            ProfileLevel::H264(H264Profile::Baseline, H264Level::L3_1)
        );
        assert_eq!(l.frame_budget, 3600);
        assert_eq!(l.block_edge, 16);
        let (p, l) = resolve_h264_profile_and_limits("4D0034");
        assert_eq!(p, ProfileLevel::H264(H264Profile::Main, H264Level::L5_2));
        assert_eq!(l.rate_budget, 2_073_600);
        let (p, l) = resolve_h264_profile_and_limits("640c1f");
        assert_eq!(p.name(), "H264_High_3_1");
        assert_eq!(l.frame_budget, 3600);
        let (p, l) = resolve_h264_profile_and_limits("");
        assert_eq!(p.name(), "H264_High_5_0");
        assert_eq!(l.frame_budget, 22080);
        let (p, l) = resolve_h264_profile_and_limits("42e0ff");
        assert_eq!(p.name(), "H264_Baseline_AutoLevel");
        assert_eq!(l.frame_budget, 22080);
        let (p, _) = resolve_h264_profile_and_limits("580028");
        assert_eq!(p.name(), "H264_Baseline_AutoLevel");
        let (p, _) = resolve_h264_profile_and_limits("6400ff");
        assert_eq!(p.name(), "H264_High_5_0");
    }

    #[test]
    fn fitted_size_h264_level_31() {
        let limits = AvcLevel::format("64001f").unwrap().capture_limits();
        // 3600 macroblocks per frame, 108000 / 30 = 3600 per frame at 30 fps.
        assert_eq!(fit_pixels(1280, 720, 30, limits, None), (1280, 720));
        let (w, h) = fit_pixels(1920, 1080, 30, limits, None);
        assert_eq!((w, h), (1280, 720));
        assert_eq!(fit_pixels(1, 1, 30, limits, None), (2, 2));
    }

    #[test]
    fn even_sizes() {
        assert_eq!(even_display_size(2939.5, 1911.4), (2940, 1910));
        assert_eq!(even_display_size(0.0, 1.0), (2, 2));
    }

    #[test]
    fn stills_keep_the_window_shape_within_the_width() {
        assert_eq!(still_size((1200.0, 800.0), 2.0, 360), Some((360, 240)));
        assert_eq!(still_size((420.0, 879.0), 2.0, 640), Some((640, 1339)));
        // A small window is not blown up.
        assert_eq!(still_size((100.0, 50.0), 1.0, 360), Some((100, 50)));
        assert_eq!(still_size((100.0, 50.0), f64::NAN, 360), Some((100, 50)));
        assert_eq!(still_size((3000.0, 2.0), 2.0, 120), Some((120, 1)));
        assert_eq!(still_size((0.0, 50.0), 2.0, 360), None);
        assert_eq!(still_size((f64::INFINITY, 50.0), 2.0, 360), None);
    }
}
