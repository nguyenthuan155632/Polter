//! Pure decisions of the encoder and the engine: bitrate, cadence, timestamps, NAL units and
//! data-channel message classification.

/// Lowest bitrate the encoder is ever configured with.
pub const MIN_BITRATE_BPS: i64 = 300_000;
/// Percentage drop of the target bitrate that counts as congestion.
pub const BITRATE_DROP_PERCENT: i64 = 5;

/// True when the bitrate fell by at least 5% from a positive previous value.
pub fn bitrate_dropped(previous: i64, current: i64) -> bool {
    previous > 0 && current * 100 <= previous * (100 - BITRATE_DROP_PERCENT)
}

/// True for frames larger than 2560x1440 pixels.
pub fn is_4k(width: i64, height: i64) -> bool {
    width * height > 2560 * 1440
}

/// Average bitrate written to the encoder for a requested rate, before the 300 kbps floor.
///
/// Fixed rates pass through; settle refinements of non-key frames get a resolution floor capped
/// by `cap_bps`; settle key frames pass through; live frames use 80% of the target.
pub fn effective_bitrate_bps(
    bps: i64,
    is_fixed: bool,
    is_settle: bool,
    is_key_frame: bool,
    pixels: i64,
    cap_bps: i64,
) -> i64 {
    if is_fixed {
        bps
    } else if is_settle && !is_key_frame {
        let floor_bps = if pixels > 2560 * 1440 {
            5_000_000
        } else if pixels > 1920 * 1080 {
            3_500_000
        } else {
            2_500_000
        };
        cap_bps.min(bps.max(floor_bps))
    } else if is_settle {
        bps
    } else {
        ((bps as f64) * 0.80) as i64
    }
}

/// Window of the data-rate limit in seconds.
pub const DATA_RATE_WINDOW_SEC: f64 = 0.5;

/// Byte budget per 0.5 s window for a clamped average bitrate (2x burst when settling, else 1.5x).
pub fn data_rate_limit_bytes(clamped_bps: i64, is_settle: bool) -> i64 {
    let burst_multiplier = if is_settle { 2.0 } else { 1.50 };
    let bytes = ((clamped_bps as f64) / 8.0 * burst_multiplier * DATA_RATE_WINDOW_SEC) as i64;
    bytes.max(30_000)
}

/// Clamps a bandwidth-estimate target into `[300 kbps, cap]`.
pub fn clamp_target_bitrate(bps: i64, cap_bps: i64) -> i64 {
    bps.max(MIN_BITRATE_BPS).min(cap_bps)
}

/// Bitrate cap in bps for a viewer's `maxBitrateMbps` (default 25, clamped to 1..=50).
pub fn bitrate_cap_bps(max_bitrate_mbps: Option<i64>) -> i64 {
    max_bitrate_mbps.unwrap_or(25).clamp(1, 50) * 1_000_000
}

/// Expected frame rate during post-stop settle for the current target bitrate, if lowered.
pub fn settle_fps(target_bps: i64, is_4k: bool) -> Option<i64> {
    if is_4k {
        if target_bps < 1_500_000 {
            return Some(4);
        }
        if target_bps < 3_000_000 {
            return Some(5);
        }
        return if target_bps < 6_000_000 {
            Some(6)
        } else {
            None
        };
    }
    if target_bps < 1_200_000 {
        return Some(3);
    }
    if target_bps < 2_000_000 {
        return Some(5);
    }
    if target_bps < 4_000_000 {
        Some(6)
    } else {
        None
    }
}

/// Expected frame rate and settle state for the next encoded frame.
///
/// `settle_mode` is post-stop settle on a non-key frame; `key_frame_dropped` reports an earlier
/// forced key frame the encoder dropped.
pub fn expected_frame_rate(
    settle_mode: bool,
    key_frame: bool,
    post_stop_settle: bool,
    key_frame_dropped: bool,
    encoder_fps: i64,
    target_bps: i64,
    is_4k: bool,
) -> (i64, bool) {
    if settle_mode {
        match settle_fps(target_bps, is_4k) {
            Some(fps) => (encoder_fps.min(fps), true),
            None => (encoder_fps, true),
        }
    } else if key_frame {
        if post_stop_settle || key_frame_dropped || target_bps < 1_500_000 {
            let cap = if target_bps < 2_000_000 { 6 } else { 12 };
            (encoder_fps.min(cap), true)
        } else {
            (encoder_fps, false)
        }
    } else {
        (encoder_fps, false)
    }
}

/// Duration given to a frame: the gap since the previous one clamped to
/// `[1/fps, 2/fps]` (up to 250 ms while settling), or `1/fps` for the first frame.
pub fn clamped_frame_duration_ns(
    last_timestamp_ns: i64,
    timestamp_ns: i64,
    encoder_fps: i64,
    settle_mode: bool,
) -> i64 {
    let min_delta_ns = 1_000_000_000 / encoder_fps.max(1);
    let max_delta_ns = if settle_mode {
        min_delta_ns.max(250_000_000)
    } else {
        min_delta_ns * 2
    };
    if last_timestamp_ns > 0 && timestamp_ns > last_timestamp_ns {
        (timestamp_ns - last_timestamp_ns)
            .max(min_delta_ns)
            .min(max_delta_ns)
    } else {
        min_delta_ns
    }
}

/// Packs the encode start time (µs) and the forced-key-frame bit into a source frame refcon.
pub fn pack_source_refcon(encode_start_us: u64, forced_key_frame: bool) -> usize {
    ((encode_start_us << 1) | u64::from(forced_key_frame)) as usize
}

/// Splits a source frame refcon into (forced key frame, encode start µs).
pub fn unpack_source_refcon(refcon: usize) -> (bool, u64) {
    let bits = refcon as u64;
    ((bits & 1) != 0, bits >> 1)
}

/// Encode duration in ns from the start µs, 0 when the start is unknown or in the future.
pub fn encode_duration_ns(encode_start_us: u64, now_us: u64) -> u64 {
    if encode_start_us > 0 && now_us >= encode_start_us {
        (now_us - encode_start_us) * 1_000
    } else {
        0
    }
}

/// 90 kHz RTP timestamp of a nanosecond presentation time (wrapping).
pub fn rtp_timestamp_90khz_from_ns(value: i64) -> u32 {
    ((value as u64).wrapping_mul(90) / 1_000_000) as u32
}

/// HEVC NAL unit type of a NAL unit header.
pub fn hevc_nal_type(first_byte: u8) -> u8 {
    (first_byte >> 1) & 0x3F
}

/// HEVC VPS NAL unit type.
pub const HEVC_NAL_VPS: u8 = 32;
/// HEVC SPS NAL unit type.
pub const HEVC_NAL_SPS: u8 = 33;
/// HEVC PPS NAL unit type.
pub const HEVC_NAL_PPS: u8 = 34;
/// At most this many HEVC parameter sets are inspected per key frame.
pub const MAX_HEVC_PARAMETER_SETS: usize = 8;

/// First VPS, SPS and PPS of a key frame, each absent when not found.
pub type ParameterSets<'a> = (Option<&'a [u8]>, Option<&'a [u8]>, Option<&'a [u8]>);

/// First VPS, SPS and PPS among HEVC parameter sets; sets shorter than 2 bytes are skipped.
pub fn select_hevc_parameter_sets<'a>(sets: &[&'a [u8]]) -> ParameterSets<'a> {
    let mut vps = None;
    let mut sps = None;
    let mut pps = None;
    for set in sets {
        if set.len() < 2 {
            continue;
        }
        let nal_type = hevc_nal_type(set[0]);
        if nal_type == HEVC_NAL_VPS && vps.is_none() {
            vps = Some(*set);
        } else if nal_type == HEVC_NAL_SPS && sps.is_none() {
            sps = Some(*set);
        } else if nal_type == HEVC_NAL_PPS && pps.is_none() {
            pps = Some(*set);
        }
    }
    (vps, sps, pps)
}

/// Splits a buffer of 4-byte big-endian length-prefixed NAL units (AVCC/HVCC) into units.
///
/// Returns `None` when a length runs past the end of the buffer.
pub fn avcc_nal_units(data: &[u8]) -> Option<Vec<&[u8]>> {
    let mut units = Vec::new();
    let mut offset = 0usize;
    while offset < data.len() {
        let header = data.get(offset..offset + 4)?;
        let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let start = offset + 4;
        let unit = data.get(start..start.checked_add(len)?)?;
        units.push(unit);
        offset = start + len;
    }
    Some(units)
}

/// Kind of a data-channel message received from the viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataChannelMessage {
    /// Input event or any other control message for the input session.
    Control,
    /// `video-ready`: the viewer shows a picture.
    PictureReady,
    /// `request-keyframe`: the viewer asks for a key frame.
    RequestKeyframe,
}

/// Classifies a data-channel message: binary input (first byte 0x01..=0x06) first, then the two
/// text commands, everything else is input.
pub fn classify_data_channel_message(data: &[u8]) -> DataChannelMessage {
    match data.first() {
        Some(first) if (0x01..=0x06).contains(first) => DataChannelMessage::Control,
        _ if data == b"video-ready" => DataChannelMessage::PictureReady,
        _ if data == b"request-keyframe" => DataChannelMessage::RequestKeyframe,
        _ => DataChannelMessage::Control,
    }
}

/// Data-channel text announcing a new cursor shape.
pub fn cursor_shape_message(shape: &str) -> String {
    format!("{{\"type\":\"cursor-shape\",\"cursor\":\"{shape}\"}}")
}

/// `kCGDisplayBeginConfigurationFlag`.
pub const DISPLAY_BEGIN_CONFIGURATION: u32 = 1 << 0;
/// Add, remove, enabled, disabled, mirror and unmirror display change flags.
pub const DISPLAY_RELEVANT_CHANGES: u32 =
    (1 << 4) | (1 << 5) | (1 << 8) | (1 << 9) | (1 << 10) | (1 << 11);

/// True when a display reconfiguration (not its begin phase) adds, removes, enables,
/// disables or (un)mirrors a display.
pub fn display_change_needs_restart(flags: u32) -> bool {
    flags & DISPLAY_BEGIN_CONFIGURATION == 0 && flags & DISPLAY_RELEVANT_CHANGES != 0
}

/// Capture settle intervals in ms after motion stops.
pub const SETTLE_INTERVALS_MS: [i64; 9] = [28, 35, 45, 55, 65, 80, 95, 110, 120];
/// Delay before the first re-push after a dropped frame.
pub const INITIAL_DROP_RETRY_DELAY_MS: i64 = 30;
/// Delay between re-pushes once in the post-stop phase.
pub const POST_STOP_DROP_RETRY_DELAY_MS: i64 = 4;
/// Re-push budget after a dropped frame.
pub const MAX_DROP_RETRIES: i64 = 96;

/// Frame interval in ms: the configured rate or the recent motion interval, whichever is longer.
pub fn active_frame_interval_ms(queue_fps: i64, recent_motion_interval_ms: i64) -> i64 {
    let configured_ms = (1000.0 / (queue_fps.max(1) as f64)).ceil() as i64;
    configured_ms.max(recent_motion_interval_ms)
}

/// Quiet time after the last content frame before a re-push counts as post-stop.
pub fn post_stop_quiet_delay_ms(frame_ms: i64, last_frame_was_motion: bool) -> i64 {
    if last_frame_was_motion {
        INITIAL_DROP_RETRY_DELAY_MS.max(frame_ms * 2 + 12)
    } else {
        INITIAL_DROP_RETRY_DELAY_MS
    }
}

/// Delay of settle step `step` (0-based), the first step waiting at least the quiet delay.
pub fn settle_delay_ms(step: usize, quiet_delay_ms: i64) -> i64 {
    if step == 0 {
        SETTLE_INTERVALS_MS[0].max(quiet_delay_ms)
    } else {
        SETTLE_INTERVALS_MS[step]
    }
}

/// Submission timestamp: at least 1 ms after the previous submission.
pub fn submission_timestamp_ns(last_submission_ns: i64, timestamp_ns: i64) -> i64 {
    (last_submission_ns + 1_000_000).max(timestamp_ns)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pacer_drop_matches_c_tests() {
        assert!(!bitrate_dropped(0, 0));
        assert!(!bitrate_dropped(100_000_000, 95_000_001));
        assert!(bitrate_dropped(100_000_000, 95_000_000));
    }

    #[test]
    fn bitrate_rules() {
        assert_eq!(
            effective_bitrate_bps(1_000_000, true, true, false, 0, 0),
            1_000_000
        );
        assert_eq!(
            effective_bitrate_bps(4_000_000, false, false, false, 0, 0),
            3_200_000
        );
        assert_eq!(
            effective_bitrate_bps(1_000_000, false, true, false, 3840 * 2160, 25_000_000),
            5_000_000
        );
        assert_eq!(
            effective_bitrate_bps(1_000_000, false, true, false, 2560 * 1440, 25_000_000),
            3_500_000
        );
        assert_eq!(
            effective_bitrate_bps(1_000_000, false, true, false, 1920 * 1080, 2_000_000),
            2_000_000
        );
        assert_eq!(
            effective_bitrate_bps(1_000_000, false, true, true, 0, 0),
            1_000_000
        );
        assert_eq!(data_rate_limit_bytes(300_000, false), 30_000);
        assert_eq!(data_rate_limit_bytes(4_000_000, false), 375_000);
        assert_eq!(data_rate_limit_bytes(4_000_000, true), 500_000);
        assert_eq!(clamp_target_bitrate(10, 25_000_000), 300_000);
        assert_eq!(clamp_target_bitrate(30_000_000, 25_000_000), 25_000_000);
        assert_eq!(bitrate_cap_bps(None), 25_000_000);
        assert_eq!(bitrate_cap_bps(Some(0)), 1_000_000);
        assert_eq!(bitrate_cap_bps(Some(80)), 50_000_000);
    }

    #[test]
    fn cadence_rules() {
        assert_eq!(settle_fps(1_000_000, true), Some(4));
        assert_eq!(settle_fps(2_000_000, true), Some(5));
        assert_eq!(settle_fps(5_000_000, true), Some(6));
        assert_eq!(settle_fps(6_000_000, true), None);
        assert_eq!(settle_fps(1_000_000, false), Some(3));
        assert_eq!(settle_fps(1_500_000, false), Some(5));
        assert_eq!(settle_fps(3_000_000, false), Some(6));
        assert_eq!(settle_fps(4_000_000, false), None);
        assert_eq!(
            expected_frame_rate(true, false, true, false, 60, 1_000_000, false),
            (3, true)
        );
        assert_eq!(
            expected_frame_rate(true, false, true, false, 60, 9_000_000, false),
            (60, true)
        );
        assert_eq!(
            expected_frame_rate(false, true, false, false, 60, 1_000_000, false),
            (6, true)
        );
        assert_eq!(
            expected_frame_rate(false, true, false, true, 60, 3_000_000, false),
            (12, true)
        );
        assert_eq!(
            expected_frame_rate(false, true, false, false, 60, 3_000_000, false),
            (60, false)
        );
        assert_eq!(
            expected_frame_rate(false, false, true, false, 30, 100, true),
            (30, false)
        );
        assert_eq!(clamped_frame_duration_ns(0, 5, 60, false), 16_666_666);
        assert_eq!(
            clamped_frame_duration_ns(1_000, 1_000_000_000, 60, false),
            33_333_332
        );
        assert_eq!(
            clamped_frame_duration_ns(1_000, 1_000_000_000, 60, true),
            250_000_000
        );
        assert_eq!(
            clamped_frame_duration_ns(1_000, 2_000_000, 60, true),
            16_666_666
        );
        assert_eq!(
            clamped_frame_duration_ns(5_000, 1_000, 0, false),
            1_000_000_000
        );
    }

    #[test]
    fn refcon_and_timestamps() {
        let packed = pack_source_refcon(123_456, true);
        assert_eq!(unpack_source_refcon(packed), (true, 123_456));
        assert_eq!(
            unpack_source_refcon(pack_source_refcon(7, false)),
            (false, 7)
        );
        assert_eq!(encode_duration_ns(10, 15), 5_000);
        assert_eq!(encode_duration_ns(0, 15), 0);
        assert_eq!(encode_duration_ns(20, 15), 0);
        assert_eq!(rtp_timestamp_90khz_from_ns(1_000_000_000), 90_000);
        assert_eq!(
            rtp_timestamp_90khz_from_ns(100_000_000_000_000),
            9_000_000_000u64 as u32
        );
    }

    #[test]
    fn hevc_parameter_sets() {
        let vps = [0x40u8, 0x01, 0xAA];
        let sps = [0x42u8, 0x01, 0xBB];
        let sps2 = [0x42u8, 0x01, 0xCC];
        let pps = [0x44u8, 0x01];
        let sei = [0x4Eu8, 0x01];
        let short = [0x40u8];
        let sets: Vec<&[u8]> = vec![&short, &sei, &sps, &vps, &sps2, &pps];
        let (v, s, p) = select_hevc_parameter_sets(&sets);
        assert_eq!(v, Some(&vps[..]));
        assert_eq!(s, Some(&sps[..]));
        assert_eq!(p, Some(&pps[..]));
        assert_eq!(hevc_nal_type(0x26), 19);
    }

    #[test]
    fn avcc_units() {
        let data = [0, 0, 0, 2, 0x65, 0x88, 0, 0, 0, 1, 0x41];
        assert_eq!(
            avcc_nal_units(&data),
            Some(vec![&data[4..6], &data[10..11]])
        );
        assert_eq!(avcc_nal_units(&data[..9]), None);
        assert_eq!(avcc_nal_units(&[]), Some(vec![]));
    }

    #[test]
    fn data_channel_classes() {
        assert_eq!(
            classify_data_channel_message(&[0x01, 0x00]),
            DataChannelMessage::Control
        );
        assert_eq!(
            classify_data_channel_message(&[0x06]),
            DataChannelMessage::Control
        );
        assert_eq!(
            classify_data_channel_message(b"video-ready"),
            DataChannelMessage::PictureReady
        );
        assert_eq!(
            classify_data_channel_message(b"request-keyframe"),
            DataChannelMessage::RequestKeyframe
        );
        assert_eq!(
            classify_data_channel_message(b"{\"a\":1}"),
            DataChannelMessage::Control
        );
        assert_eq!(
            classify_data_channel_message(b""),
            DataChannelMessage::Control
        );
        assert_eq!(
            cursor_shape_message("ew-resize"),
            "{\"type\":\"cursor-shape\",\"cursor\":\"ew-resize\"}"
        );
    }

    #[test]
    fn display_flags() {
        assert!(!display_change_needs_restart(
            DISPLAY_BEGIN_CONFIGURATION | (1 << 4)
        ));
        assert!(display_change_needs_restart(1 << 5));
        assert!(!display_change_needs_restart(1 << 3));
        assert!(display_change_needs_restart((1 << 11) | (1 << 3)));
    }

    #[test]
    fn capture_timing() {
        assert_eq!(active_frame_interval_ms(60, 0), 17);
        assert_eq!(active_frame_interval_ms(0, 0), 1000);
        assert_eq!(active_frame_interval_ms(60, 40), 40);
        assert_eq!(post_stop_quiet_delay_ms(17, true), 46);
        assert_eq!(post_stop_quiet_delay_ms(5, true), 30);
        assert_eq!(post_stop_quiet_delay_ms(17, false), 30);
        assert_eq!(settle_delay_ms(0, 46), 46);
        assert_eq!(settle_delay_ms(0, 10), 28);
        assert_eq!(settle_delay_ms(8, 99), 120);
        assert_eq!(submission_timestamp_ns(10_000_000, 5), 11_000_000);
        assert_eq!(submission_timestamp_ns(0, 50_000_000), 50_000_000);
    }
}
