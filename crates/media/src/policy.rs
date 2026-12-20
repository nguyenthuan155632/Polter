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
pub fn is_uhd(width: i64, height: i64) -> bool {
    width * height > 2560 * 1440
}

/// Percentage of the target given to live frames by [`effective_bitrate_bps`].
pub const LIVE_SHARE_PERCENT: i64 = 80;

/// Average bitrate written to the encoder for a requested rate, before the 300 kbps floor.
///
/// Fixed rates pass through; settle refinements of non-key frames get a resolution floor capped
/// by `upper_bps`; settle key frames pass through; live frames use 80% of the target.
pub fn effective_bitrate_bps(
    bps: i64,
    is_pinned: bool,
    is_polish: bool,
    is_intra: bool,
    pixels: i64,
    upper_bps: i64,
) -> i64 {
    live_share_bitrate_bps(
        bps,
        is_pinned,
        is_polish,
        is_intra,
        pixels,
        upper_bps,
        LIVE_SHARE_PERCENT,
    )
}

/// [`effective_bitrate_bps`] with live frames given `live_share_percent` (clamped to 50..=100)
/// of the target.
pub fn live_share_bitrate_bps(
    bps: i64,
    is_pinned: bool,
    is_polish: bool,
    is_intra: bool,
    pixels: i64,
    upper_bps: i64,
    live_share_percent: i64,
) -> i64 {
    if is_pinned {
        bps
    } else if is_polish && !is_intra {
        let lowest_bps = if pixels > 2560 * 1440 {
            5_000_000
        } else if pixels > 1920 * 1080 {
            3_500_000
        } else {
            2_500_000
        };
        upper_bps.min(bps.max(lowest_bps))
    } else if is_polish {
        bps
    } else {
        bps * live_share_percent.clamp(50, 100) / 100
    }
}

/// Window of the data-rate limit in seconds.
pub const DATA_RATE_WINDOW_SEC: f64 = 0.5;

/// Byte budget per 0.5 s window for a clamped average bitrate (2x burst when settling, else 1.5x).
pub fn data_rate_limit_bytes(clamped_bps: i64, is_polish: bool) -> i64 {
    let burst_factor = if is_polish { 2.0 } else { 1.50 };
    let bytes = ((clamped_bps as f64) / 8.0 * burst_factor * DATA_RATE_WINDOW_SEC) as i64;
    bytes.max(30_000)
}

/// Clamps a bandwidth-estimate target into `[300 kbps, cap]`.
pub fn clamp_target_bitrate(bps: i64, upper_bps: i64) -> i64 {
    bps.max(MIN_BITRATE_BPS).min(upper_bps)
}

/// Bitrate cap in bps for a viewer's `maxBitrateMbps` (default 25, clamped to 1..=50).
pub fn bitrate_cap_bps(max_bitrate_mbps: Option<i64>) -> i64 {
    max_bitrate_mbps.unwrap_or(25).clamp(1, 50) * 1_000_000
}

/// Expected frame rate during post-stop settle for the current target bitrate, if lowered.
pub fn polish_fps(target_bps: i64, is_uhd: bool) -> Option<i64> {
    if is_uhd {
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
/// `polish_mode` is post-stop settle on a non-key frame; `key_frame_dropped` reports an earlier
/// forced key frame the encoder dropped.
pub fn expected_frame_rate(
    polish_mode: bool,
    key_frame: bool,
    post_stop_settle: bool,
    key_frame_dropped: bool,
    encoder_fps: i64,
    target_bps: i64,
    is_uhd: bool,
) -> (i64, bool) {
    if polish_mode {
        match polish_fps(target_bps, is_uhd) {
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
    polish_mode: bool,
) -> i64 {
    let shortest_step_ns = 1_000_000_000 / encoder_fps.max(1);
    let longest_step_ns = if polish_mode {
        shortest_step_ns.max(250_000_000)
    } else {
        shortest_step_ns * 2
    };
    if last_timestamp_ns > 0 && timestamp_ns > last_timestamp_ns {
        (timestamp_ns - last_timestamp_ns)
            .max(shortest_step_ns)
            .min(longest_step_ns)
    } else {
        shortest_step_ns
    }
}

/// Packs the encode start time (µs) and the forced-key-frame bit into a source frame refcon.
pub fn pack_source_refcon(submit_us: u64, forced_key_frame: bool) -> usize {
    ((submit_us << 1) | u64::from(forced_key_frame)) as usize
}

/// Splits a source frame refcon into (forced key frame, encode start µs).
pub fn unpack_source_refcon(refcon: usize) -> (bool, u64) {
    let bits = refcon as u64;
    ((bits & 1) != 0, bits >> 1)
}

/// Encode duration in ns from the start µs, 0 when the start is unknown or in the future.
pub fn encode_cost_ns(submit_us: u64, stamp_us: u64) -> u64 {
    if submit_us > 0 && stamp_us >= submit_us {
        (stamp_us - submit_us) * 1_000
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
        let unit_kind = hevc_nal_type(set[0]);
        if unit_kind == HEVC_NAL_VPS && vps.is_none() {
            vps = Some(*set);
        } else if unit_kind == HEVC_NAL_SPS && sps.is_none() {
            sps = Some(*set);
        } else if unit_kind == HEVC_NAL_PPS && pps.is_none() {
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

/// [`CursorImage::scale`] of a picture with one pixel per host point.
pub const CURSOR_SCALE_ONE: u32 = 120;

/// A cursor picture the viewer draws as its own cursor: a PNG (base64) with its hot spot,
/// named by a hash of its content and scale so each picture goes to a viewer once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorImage {
    /// Content hash of the picture, hot spot and scale.
    pub id: u64,
    /// Hot spot column in picture pixels.
    pub hot_x: u32,
    /// Hot spot row in picture pixels.
    pub hot_y: u32,
    /// The picture as a base64 PNG.
    pub png_base64: String,
    /// Picture pixels per host point, in 120ths ([`CURSOR_SCALE_ONE`] on a scale 1 display,
    /// 240 at scale 2): the viewer shows the picture at its size in host points.
    pub scale: u32,
}

/// A cursor picture scale in 120ths as JSON: `2`, `1.5`.
fn scale_json(scale: u32) -> String {
    if scale.is_multiple_of(CURSOR_SCALE_ONE) {
        (scale / CURSOR_SCALE_ONE).to_string()
    } else {
        format!("{}", f64::from(scale) / f64::from(CURSOR_SCALE_ONE))
    }
}

/// What the viewer should do about the host cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CursorReport {
    /// Show the local cursor with this CSS cursor name.
    Shape(&'static str),
    /// Show the local cursor with this picture.
    Image(std::sync::Arc<CursorImage>),
    /// The video carries the cursor already: hide the local cursor.
    InVideo,
}

/// Cursor state recorded once "the video carries the cursor" was sent.
const CURSOR_IN_VIDEO: &str = "@video";

/// Cursor pictures a viewer is assumed to keep; the viewer keeps more than this.
const CURSOR_IMAGES_KEPT: usize = 32;

/// `{"type":"cursor-embedded","embedded":…}`.
pub fn cursor_embedded_message(embedded: bool) -> String {
    format!("{{\"type\":\"cursor-embedded\",\"embedded\":{embedded}}}")
}

/// `{"type":"cursor-image","id":…}`, with the picture and hot spot (both in picture pixels)
/// when `full`, and its scale (picture pixels per host point) when that is not 1.
pub fn cursor_image_message(image: &CursorImage, full: bool) -> String {
    if full {
        let scale = if image.scale == CURSOR_SCALE_ONE || image.scale == 0 {
            String::new()
        } else {
            format!(",\"scale\":{}", scale_json(image.scale))
        };
        format!(
            "{{\"type\":\"cursor-image\",\"id\":\"{:016x}\",\"x\":{},\"y\":{},\"png\":\"{}\"{scale}}}",
            image.id, image.hot_x, image.hot_y, image.png_base64
        )
    } else {
        format!("{{\"type\":\"cursor-image\",\"id\":\"{:016x}\"}}", image.id)
    }
}

/// The cursor state last sent to one viewer, and the cursor pictures it was sent.
#[derive(Debug, Clone)]
pub struct CursorSent {
    state: String,
    images: std::collections::VecDeque<u64>,
}

impl Default for CursorSent {
    fn default() -> CursorSent {
        CursorSent {
            state: "default".to_string(),
            images: std::collections::VecDeque::new(),
        }
    }
}

/// Messages that move the viewer from the last sent cursor state `sent` to `report`; `sent`
/// becomes the new state. The initial state is the `default` cursor.
pub fn cursor_messages(sent: &mut CursorSent, report: CursorReport) -> Vec<String> {
    let mut messages = Vec::new();
    let state = match &report {
        CursorReport::InVideo => CURSOR_IN_VIDEO.to_string(),
        CursorReport::Shape(shape) => (*shape).to_string(),
        CursorReport::Image(image) => format!("@image:{:016x}", image.id),
    };
    if state == sent.state {
        return messages;
    }
    match report {
        CursorReport::InVideo => messages.push(cursor_embedded_message(true)),
        CursorReport::Shape(shape) => {
            if sent.state == CURSOR_IN_VIDEO {
                messages.push(cursor_embedded_message(false));
            }
            messages.push(cursor_shape_message(shape));
        }
        CursorReport::Image(image) => {
            if sent.state == CURSOR_IN_VIDEO {
                messages.push(cursor_embedded_message(false));
            }
            let known = sent.images.iter().position(|id| *id == image.id);
            if let Some(at) = known {
                sent.images.remove(at);
            } else if sent.images.len() >= CURSOR_IMAGES_KEPT {
                sent.images.pop_front();
            }
            sent.images.push_back(image.id);
            messages.push(cursor_image_message(&image, known.is_none()));
        }
    }
    sent.state = state;
    messages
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
pub const POLISH_STEPS_MS: [i64; 9] = [28, 35, 45, 55, 65, 80, 95, 110, 120];
/// Delay before the first re-push after a dropped frame.
pub const FIRST_RESEND_PAUSE_MS: i64 = 30;
/// Delay between re-pushes once in the post-stop phase.
pub const WIND_DOWN_RESEND_PAUSE_MS: i64 = 4;
/// Re-push budget after a dropped frame.
pub const RESEND_LIMIT: i64 = 96;

/// Frame interval in ms: the configured rate or the recent motion interval, whichever is longer.
pub fn active_frame_interval_ms(queue_rate: i64, motion_cadence_ms: i64) -> i64 {
    let chosen_ms = (1000.0 / (queue_rate.max(1) as f64)).ceil() as i64;
    chosen_ms.max(motion_cadence_ms)
}

/// Quiet time after the last content frame before a re-push counts as post-stop.
pub fn post_stop_quiet_delay_ms(frame_ms: i64, was_moving: bool) -> i64 {
    if was_moving {
        FIRST_RESEND_PAUSE_MS.max(frame_ms * 2 + 12)
    } else {
        FIRST_RESEND_PAUSE_MS
    }
}

/// Delay of settle step `step` (0-based), the first step waiting at least the quiet delay.
pub fn settle_delay_ms(step: usize, quiet_delay_ms: i64) -> i64 {
    if step == 0 {
        POLISH_STEPS_MS[0].max(quiet_delay_ms)
    } else {
        POLISH_STEPS_MS[step]
    }
}

/// Submission timestamp: at least 1 ms after the previous submission.
pub fn submission_timestamp_ns(submitted_ns: i64, timestamp_ns: i64) -> i64 {
    (submitted_ns + 1_000_000).max(timestamp_ns)
}

#[cfg(test)]
#[path = "policy_tests.rs"]
mod tests;
