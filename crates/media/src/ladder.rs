//! The size ladder: lowers the capture size when the bitrate cannot carry the picture during
//! motion, and raises it again when the bitrate recovers or the screen has been still long
//! enough for a full-size settle.
//!
//! The decision is pure: the engine samples the target bitrate, the frame rate, the codec and
//! the feed's motion a few times a second and applies the step [`SizeLadder::tick`] returns.
//! Steps are fractions of the "full" size, the capture size [`crate::limits::fit_pixels`]
//! chose for the codec level and the viewer's size limit, so a step never exceeds either.

use std::collections::VecDeque;

use crate::limits::CaptureLimits;
use crate::policy;
use crate::tuning::ContentPriority;

/// Scale of each step against the full size, as `(numerator, denominator)`, largest first.
pub const SCALE_STEPS: [(i64, i64); 5] = [(1, 1), (3, 4), (2, 3), (1, 2), (1, 3)];

/// A step never makes the long edge shorter than this (or the full size's, if shorter).
pub const FLOOR_LONG_EDGE: i64 = 960;
/// A step never makes the short edge shorter than this (or the full size's, if shorter).
pub const FLOOR_SHORT_EDGE: i64 = 540;

/// Bits per pixel per frame below which H.264 motion turns to blocks and smeared text.
pub const H264_NEED_BPP: f64 = 0.03;
/// Bits per pixel per frame below which HEVC motion turns to blocks and smeared text.
pub const HEVC_NEED_BPP: f64 = 0.02;
/// A step down picks the largest step with at least this much of the need.
pub const DOWN_HEADROOM: f64 = 1.1;
/// A step up needs this much of the need at the larger step.
pub const UP_HEADROOM: f64 = 1.75;

/// Bits per pixel per second a still full-size picture needs from the settle pass (H.264).
pub const H264_STILL_NEED: f64 = 0.4;
/// Bits per pixel per second a still full-size picture needs from the settle pass (HEVC).
pub const HEVC_STILL_NEED: f64 = 0.27;

/// Share of the frame rate at which content must change for the screen to count as moving.
pub const MOTION_SHARE: f64 = 0.3;

/// Time constant of the bitrate smoothing.
pub const SMOOTH_MS: i64 = 2_000;
/// Motion at a low bitrate this long steps down.
pub const DOWN_DWELL_MS: i64 = 2_500;
/// Motion at a low bitrate this long steps down when the viewer chose smooth motion: frames
/// keep coming at any quality then, so a picture too large for the bitrate smears at once.
pub const MOTION_DOWN_DWELL_MS: i64 = 1_000;
/// Down dwell right after a return to full size on a still screen: the bitrate is known low.
pub const RETURN_DOWN_DWELL_MS: i64 = 1_000;
/// A bitrate clearly above the next larger step's need this long steps up (doubles on flaps).
pub const UP_DWELL_MS: i64 = 8_000;
/// A still screen this long returns to full size when the settle can sharpen it (doubles on
/// flaps).
pub const STILL_RETURN_MS: i64 = 8_000;
/// Longest up dwell or still delay after repeated flaps.
pub const BACKOFF_LIMIT_MS: i64 = 64_000;
/// Still this long, a low bitrate stops counting towards a step down.
pub const STILL_FORGET_MS: i64 = 3_000;
/// Shortest gap between two changes.
pub const MIN_GAP_MS: i64 = 3_000;
/// At most this many changes per minute.
pub const MAX_CHANGES_PER_MINUTE: usize = 4;
/// A step down this soon after a step up or return marks it as a flap.
pub const FLAP_WINDOW_MS: i64 = 60_000;
/// Without a flap for this long, the backoff is forgotten.
pub const CALM_RESET_MS: i64 = 300_000;

/// Codec family, for the per-codec thresholds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LadderCodec {
    /// H.264.
    H264,
    /// HEVC.
    Hevc,
}

impl LadderCodec {
    /// The codec of negotiated level limits: H.264 counts 16x16 macroblocks, HEVC samples.
    pub fn from_limits(limits: CaptureLimits) -> LadderCodec {
        if limits.block_edge == 1 {
            LadderCodec::Hevc
        } else {
            LadderCodec::H264
        }
    }

    /// Bits per pixel per frame motion needs.
    pub fn need_bpp(self) -> f64 {
        match self {
            LadderCodec::H264 => H264_NEED_BPP,
            LadderCodec::Hevc => HEVC_NEED_BPP,
        }
    }

    /// Bits per pixel per second a still picture needs from the settle pass.
    pub fn still_need(self) -> f64 {
        match self {
            LadderCodec::H264 => H264_STILL_NEED,
            LadderCodec::Hevc => HEVC_STILL_NEED,
        }
    }
}

fn gcd(mut a: i64, mut b: i64) -> i64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

/// Size of `step` of `full` before the floor: even pixels, the exact aspect ratio of `full`
/// when the even grid has a size within 3% of the scale, else each edge rounded to even.
fn raw_size(full: (i64, i64), step: usize) -> (i64, i64) {
    let (width, height) = (full.0.max(2), full.1.max(2));
    let Some(&(num, den)) = SCALE_STEPS.get(step) else {
        return (width, height);
    };
    if num >= den {
        return (width, height);
    }
    let wanted_w = width as f64 * num as f64 / den as f64;
    let wanted_h = height as f64 * num as f64 / den as f64;
    let a = gcd(width, height);
    let cell_w = width / a * 2;
    let cell_h = height / a * 2;
    let units = ((wanted_w / cell_w as f64) as i64).min((wanted_h / cell_h as f64) as i64);
    if units > 0 && (cell_w * units) as f64 >= wanted_w * 0.97 {
        return (cell_w * units, cell_h * units);
    }
    let even = |v: f64| ((v as i64) / 2 * 2).max(2);
    (even(wanted_w), even(wanted_h))
}

/// Whether `step` keeps text legible on `full`: neither edge under the floor (or under the
/// full size's own edge, when that is smaller).
fn allowed(full: (i64, i64), step: usize) -> bool {
    if step == 0 {
        return true;
    }
    if step >= SCALE_STEPS.len() {
        return false;
    }
    let (w, h) = raw_size(full, step);
    let full_long = full.0.max(full.1);
    let full_short = full.0.min(full.1);
    w.max(h) >= FLOOR_LONG_EDGE.min(full_long) && w.min(h) >= FLOOR_SHORT_EDGE.min(full_short)
}

/// The smallest step (highest index) allowed on `full`.
pub fn deepest_step(full: (i64, i64)) -> usize {
    (0..SCALE_STEPS.len())
        .take_while(|step| allowed(full, *step))
        .last()
        .unwrap_or(0)
}

/// Capture size of `step` of the full size `full`, never below the floor: a step too deep for
/// `full` gives the deepest allowed one.
pub fn scaled_size(full: (i64, i64), step: usize) -> (i64, i64) {
    raw_size(full, step.min(deepest_step(full)))
}

/// Scale of a step against the full size (1.0 for the full size).
pub fn step_scale(step: usize) -> f64 {
    let (num, den) = SCALE_STEPS[step.min(SCALE_STEPS.len() - 1)];
    num as f64 / den as f64
}

/// Bits per pixel per frame at `bps` for `step` of `full` at `fps`.
pub fn bits_per_pixel(bps: f64, full: (i64, i64), step: usize, fps: i64) -> f64 {
    let (w, h) = scaled_size(full, step);
    bps / ((w * h) as f64 * fps.max(1) as f64)
}

/// One look at the session, a few times a second.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LadderSample {
    /// Monotonic time in milliseconds.
    pub now_ms: i64,
    /// Full capture size: the codec-level and viewer fit of the source.
    pub full: (i64, i64),
    /// Capture frame rate.
    pub fps: i64,
    /// Negotiated codec.
    pub codec: LadderCodec,
    /// The encoder's target bitrate (the bandwidth estimate within the viewer's cap); 0 when
    /// unknown.
    pub target_bps: i64,
    /// The viewer's bitrate cap.
    pub cap_bps: i64,
    /// A fixed benchmark bitrate is in force: the ladder stays at full size.
    pub fixed_rate: bool,
    /// Content changes per second since the previous sample.
    pub content_fps: f64,
    /// Time since the content last changed.
    pub idle_ms: i64,
    /// What the viewer asked to matter most in the picture.
    pub priority: ContentPriority,
}

/// What the last change was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Down,
    Up,
    StillReturn,
}

/// The per-session ladder state; see the module docs.
#[derive(Debug, Clone)]
pub struct SizeLadder {
    step: usize,
    last_ms: Option<i64>,
    context: Option<((i64, i64), i64, LadderCodec)>,
    smooth_bps: f64,
    down_ms: i64,
    up_ms: i64,
    changes: VecDeque<i64>,
    last_change: Option<(i64, Change)>,
    up_dwell_ms: i64,
    still_delay_ms: i64,
    last_flap_ms: Option<i64>,
}

impl Default for SizeLadder {
    fn default() -> Self {
        SizeLadder::new()
    }
}

impl SizeLadder {
    /// A ladder at full size.
    pub fn new() -> SizeLadder {
        SizeLadder {
            step: 0,
            last_ms: None,
            context: None,
            smooth_bps: 0.0,
            down_ms: 0,
            up_ms: 0,
            changes: VecDeque::new(),
            last_change: None,
            up_dwell_ms: UP_DWELL_MS,
            still_delay_ms: STILL_RETURN_MS,
            last_flap_ms: None,
        }
    }

    /// The current step (0 is the full size).
    pub fn step(&self) -> usize {
        self.step
    }

    /// Takes `step` as the one in force without counting a change: the capture could not
    /// apply the last step and kept this one.
    pub fn adopt(&mut self, step: usize) {
        self.step = step.min(SCALE_STEPS.len() - 1);
    }

    /// The smoothed target bitrate.
    pub fn smoothed_bps(&self) -> f64 {
        self.smooth_bps
    }

    fn change_allowed(&mut self, now: i64) -> bool {
        while self.changes.front().is_some_and(|at| now - *at >= 60_000) {
            self.changes.pop_front();
        }
        let gap_ok = self
            .last_change
            .is_none_or(|(at, _)| now - at >= MIN_GAP_MS);
        gap_ok && self.changes.len() < MAX_CHANGES_PER_MINUTE
    }

    fn make_change(&mut self, now: i64, step: usize, kind: Change) -> Option<usize> {
        if kind == Change::Down {
            if let Some((at, previous)) = self.last_change {
                if now - at < FLAP_WINDOW_MS {
                    match previous {
                        Change::Up => {
                            self.up_dwell_ms = (self.up_dwell_ms * 2).min(BACKOFF_LIMIT_MS);
                            self.last_flap_ms = Some(now);
                        }
                        Change::StillReturn => {
                            self.still_delay_ms = (self.still_delay_ms * 2).min(BACKOFF_LIMIT_MS);
                            self.last_flap_ms = Some(now);
                        }
                        Change::Down => {}
                    }
                }
            }
        }
        self.step = step;
        self.down_ms = 0;
        self.up_ms = 0;
        self.changes.push_back(now);
        self.last_change = Some((now, kind));
        Some(step)
    }

    /// Takes one sample; returns the new step when it changes.
    pub fn tick(&mut self, sample: &LadderSample) -> Option<usize> {
        let now = sample.now_ms;
        let dt = match self.last_ms {
            Some(previous) => (now - previous).clamp(0, 5_000),
            None => 0,
        };
        self.last_ms = Some(now);
        if sample.fixed_rate {
            self.down_ms = 0;
            self.up_ms = 0;
            if self.step != 0 {
                self.step = 0;
                return Some(0);
            }
            return None;
        }
        let full = sample.full;
        let fps = sample.fps.max(1);
        let context = (full, fps, sample.codec);
        if self.context != Some(context) {
            // A new source size, frame rate or codec: the clocks start over, the step stays.
            self.context = Some(context);
            self.down_ms = 0;
            self.up_ms = 0;
        }
        let deepest = deepest_step(full);
        if self.step > deepest {
            // The new full size is too small for the step: the deepest legible one, at once
            // (the capture applies the same clamp, so this costs no extra key frame).
            self.step = deepest;
            return Some(deepest);
        }
        if self
            .last_flap_ms
            .is_some_and(|at| now - at >= CALM_RESET_MS)
        {
            self.up_dwell_ms = UP_DWELL_MS;
            self.still_delay_ms = STILL_RETURN_MS;
            self.last_flap_ms = None;
        }
        if sample.target_bps <= 0 {
            return None;
        }
        let latest = sample.target_bps as f64;
        if self.smooth_bps <= 0.0 {
            self.smooth_bps = latest;
        } else {
            let alpha = 1.0 - (-(dt as f64) / SMOOTH_MS as f64).exp();
            self.smooth_bps += (latest - self.smooth_bps) * alpha;
        }
        let smooth = self.smooth_bps;
        let careful = smooth.min(latest);
        let need = sample.codec.need_bpp();
        let bpp = |step: usize, bps: f64| bits_per_pixel(bps, full, step, fps);
        let moving = sample.content_fps >= MOTION_SHARE * fps as f64;

        // Motion at a bitrate the picture cannot carry.
        if bpp(self.step, smooth) >= need {
            self.down_ms = 0;
        } else if moving {
            self.down_ms += dt;
        } else if sample.idle_ms >= STILL_FORGET_MS {
            self.down_ms = 0;
        }
        // A bitrate that clearly carries a larger step.
        let up_target = (0..self.step).find(|step| bpp(*step, careful) >= need * UP_HEADROOM);
        if up_target.is_some() {
            self.up_ms += dt;
        } else {
            self.up_ms = 0;
        }

        let down_dwell = match (self.last_change, sample.priority) {
            (Some((at, Change::StillReturn)), _) if now - at < FLAP_WINDOW_MS => {
                RETURN_DOWN_DWELL_MS
            }
            (_, ContentPriority::Motion) => MOTION_DOWN_DWELL_MS,
            (_, ContentPriority::Text) => DOWN_DWELL_MS,
        };
        if self.down_ms >= down_dwell && self.step < deepest {
            let target = (self.step + 1..=deepest)
                .find(|step| bpp(*step, smooth) >= need * DOWN_HEADROOM)
                .unwrap_or(deepest);
            if self.change_allowed(now) {
                return self.make_change(now, target, Change::Down);
            }
            return None;
        }
        if let Some(target) = up_target {
            if self.up_ms >= self.up_dwell_ms && self.change_allowed(now) {
                return self.make_change(now, target, Change::Up);
            }
        }
        if self.step > 0 && sample.idle_ms >= self.still_delay_ms && self.settle_carries(sample) {
            // A still screen: the settle pass sharpens a full-size picture even at a low
            // bitrate, and a downscaled one stays soft.
            if self.change_allowed(now) {
                return self.make_change(now, 0, Change::StillReturn);
            }
        }
        None
    }

    /// Whether the settle pass has the bits to sharpen a still full-size picture.
    fn settle_carries(&self, sample: &LadderSample) -> bool {
        let pixels = sample.full.0 * sample.full.1;
        if pixels <= 0 {
            return false;
        }
        let settle_bps = policy::effective_bitrate_bps(
            sample.target_bps,
            false,
            true,
            false,
            pixels,
            sample.cap_bps,
        );
        settle_bps as f64 / pixels as f64 >= sample.codec.still_need()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P1080: (i64, i64) = (1920, 1080);
    const P1440: (i64, i64) = (2560, 1440);
    const P2160: (i64, i64) = (3840, 2160);
    const CAP: i64 = 25_000_000;

    fn sample(
        now_ms: i64,
        full: (i64, i64),
        fps: i64,
        codec: LadderCodec,
        bps: i64,
    ) -> LadderSample {
        LadderSample {
            now_ms,
            full,
            fps,
            codec,
            target_bps: bps,
            cap_bps: CAP,
            fixed_rate: false,
            content_fps: fps as f64,
            idle_ms: 0,
            priority: ContentPriority::Text,
        }
    }

    /// Feeds `sample` (with its time advanced) every 500 ms for `ms`; returns the changes.
    fn run(
        ladder: &mut SizeLadder,
        from: &mut i64,
        ms: i64,
        mut make: impl FnMut(i64) -> LadderSample,
    ) -> Vec<(i64, usize)> {
        let mut changes = Vec::new();
        let end = *from + ms;
        while *from < end {
            *from += 500;
            let s = make(*from);
            if let Some(step) = ladder.tick(&s) {
                changes.push((*from, step));
            }
        }
        changes
    }

    /// The step a ladder settles on after a minute of motion at a steady bitrate.
    fn steady_motion_step(full: (i64, i64), fps: i64, codec: LadderCodec, bps: i64) -> usize {
        let mut ladder = SizeLadder::new();
        let mut now = 0;
        run(&mut ladder, &mut now, 60_000, |t| {
            sample(t, full, fps, codec, bps)
        });
        ladder.step()
    }

    #[test]
    fn steps_keep_even_sizes_and_the_aspect_ratio() {
        assert_eq!(scaled_size(P1440, 0), P1440);
        assert_eq!(scaled_size(P1440, 1), (1920, 1080));
        assert_eq!(scaled_size(P1440, 3), (1280, 720));
        assert_eq!(scaled_size(P2160, 2), (2560, 1440));
        assert_eq!(scaled_size(P2160, 4), (1280, 720));
        assert_eq!(scaled_size(P1080, 3), (960, 540));
        // A size whose exact-aspect grid is coarse is rounded edge by edge instead.
        let (w, h) = scaled_size((2940, 1912), 1);
        assert_eq!((w % 2, h % 2), (0, 0));
        assert_eq!((w, h), (2204, 1434));
        // Every step of a few odd sizes stays even and within 1% of the source aspect.
        for full in [
            (2940, 1912),
            (3456, 2234),
            (1366, 768),
            (1180, 2556),
            (2560, 1600),
        ] {
            for step in 0..SCALE_STEPS.len() {
                let (w, h) = scaled_size(full, step);
                assert_eq!((w % 2, h % 2), (0, 0), "{full:?} step {step}");
                let aspect = (w as f64 / h as f64) / (full.0 as f64 / full.1 as f64);
                assert!((aspect - 1.0).abs() < 0.01, "{full:?} step {step}: {w}x{h}");
                assert!(w <= full.0 && h <= full.1);
            }
        }
    }

    #[test]
    fn the_floor_keeps_text_legible() {
        assert_eq!(deepest_step(P1080), 3, "1080p goes down to 960x540");
        assert_eq!(deepest_step(P1440), 3, "1440p goes down to 1280x720");
        assert_eq!(deepest_step(P2160), 4, "4K goes down to 1280x720");
        assert_eq!(
            deepest_step((1280, 720)),
            1,
            "720p goes down to 960x540 only"
        );
        // A source at or under the floor is never scaled.
        assert_eq!(deepest_step((1000, 600)), 0);
        assert_eq!(deepest_step((960, 540)), 0);
        // A phone-sized viewer limit leaves nothing to scale.
        assert_eq!(deepest_step((1170, 540)), 0);
        // A tall window keeps its short edge.
        assert_eq!(deepest_step((1180, 2556)), 3);
        assert_eq!(scaled_size((1180, 2556), 4), scaled_size((1180, 2556), 3));
        for full in [P1080, P1440, P2160, (2940, 1912), (1180, 2556)] {
            let (w, h) = scaled_size(full, SCALE_STEPS.len() - 1);
            assert!(w.max(h) >= 960 && w.min(h) >= 540, "{full:?}: {w}x{h}");
        }
    }

    #[test]
    fn codec_is_read_from_the_level_limits() {
        let hevc = CaptureLimits::hevc_level(153).unwrap();
        assert_eq!(LadderCodec::from_limits(hevc), LadderCodec::Hevc);
        let avc = crate::limits::AvcLevel::format("640032")
            .unwrap()
            .capture_limits();
        assert_eq!(LadderCodec::from_limits(avc), LadderCodec::H264);
    }

    #[test]
    fn a_bitrate_that_carries_the_picture_keeps_full_size() {
        assert_eq!(
            steady_motion_step(P1080, 30, LadderCodec::H264, 4_000_000),
            0
        );
        assert_eq!(
            steady_motion_step(P1440, 60, LadderCodec::Hevc, 8_000_000),
            0
        );
        assert_eq!(
            steady_motion_step(P2160, 60, LadderCodec::H264, 25_000_000),
            0
        );
    }

    #[test]
    fn a_low_bitrate_under_motion_steps_down_after_the_dwell() {
        let mut ladder = SizeLadder::new();
        let mut now = 0;
        let changes = run(&mut ladder, &mut now, 10_000, |t| {
            sample(t, P1440, 30, LadderCodec::H264, 1_000_000)
        });
        // One change, straight to the step the bitrate carries, after the dwell.
        assert_eq!(changes.len(), 1, "{changes:?}");
        let (at, step) = changes[0];
        assert!(
            (DOWN_DWELL_MS..=DOWN_DWELL_MS + 1_000).contains(&at),
            "at {at}"
        );
        assert_eq!(step, 3);
    }

    #[test]
    fn smooth_motion_steps_down_sooner_to_the_same_step() {
        let mut ladder = SizeLadder::new();
        let mut now = 0;
        let changes = run(&mut ladder, &mut now, 10_000, |t| LadderSample {
            priority: ContentPriority::Motion,
            ..sample(t, P1440, 30, LadderCodec::H264, 1_000_000)
        });
        assert_eq!(changes.len(), 1, "{changes:?}");
        let (at, step) = changes[0];
        assert!(
            (MOTION_DOWN_DWELL_MS..=MOTION_DOWN_DWELL_MS + 1_000).contains(&at),
            "at {at}"
        );
        assert!(at < DOWN_DWELL_MS);
        assert_eq!(step, 3, "the same step as sharp text picks");
        // A bitrate that carries the picture keeps full size whatever the priority.
        let mut ladder = SizeLadder::new();
        let mut now = 0;
        let changes = run(&mut ladder, &mut now, 60_000, |t| LadderSample {
            priority: ContentPriority::Motion,
            ..sample(t, P1080, 30, LadderCodec::H264, 4_000_000)
        });
        assert!(changes.is_empty(), "{changes:?}");
        // A still screen does not step down either.
        let mut ladder = SizeLadder::new();
        let mut now = 0;
        let changes = run(&mut ladder, &mut now, 30_000, |t| LadderSample {
            priority: ContentPriority::Motion,
            content_fps: 0.0,
            idle_ms: t,
            ..sample(t, P1440, 30, LadderCodec::H264, 500_000)
        });
        assert!(changes.is_empty(), "{changes:?}");
    }

    #[test]
    fn a_short_dip_does_not_step_down() {
        let mut ladder = SizeLadder::new();
        let mut now = 0;
        run(&mut ladder, &mut now, 5_000, |t| {
            sample(t, P1440, 30, LadderCodec::H264, 6_000_000)
        });
        let changes = run(&mut ladder, &mut now, 1_500, |t| {
            sample(t, P1440, 30, LadderCodec::H264, 500_000)
        });
        assert!(changes.is_empty());
        let changes = run(&mut ladder, &mut now, 20_000, |t| {
            sample(t, P1440, 30, LadderCodec::H264, 6_000_000)
        });
        assert!(changes.is_empty());
        assert_eq!(ladder.step(), 0);
    }

    #[test]
    fn a_still_screen_does_not_step_down() {
        let mut ladder = SizeLadder::new();
        let mut now = 0;
        let changes = run(&mut ladder, &mut now, 30_000, |t| LadderSample {
            content_fps: 0.0,
            idle_ms: t,
            ..sample(t, P1440, 30, LadderCodec::H264, 500_000)
        });
        assert!(changes.is_empty());
        // Typing (a few changes a second) is not sustained motion either.
        let changes = run(&mut ladder, &mut now, 30_000, |t| LadderSample {
            content_fps: 6.0,
            idle_ms: 100,
            ..sample(t, P1440, 30, LadderCodec::H264, 500_000)
        });
        assert!(changes.is_empty());
    }

    #[test]
    fn pauses_in_motion_do_not_reset_the_dwell_but_a_long_stop_does() {
        let mut ladder = SizeLadder::new();
        let mut now = 0;
        // Scroll for 1.5 s, pause for 1 s, scroll again: the motion adds up.
        let mut changes = run(&mut ladder, &mut now, 1_500, |t| {
            sample(t, P1440, 30, LadderCodec::H264, 800_000)
        });
        changes.extend(run(&mut ladder, &mut now, 1_000, |t| LadderSample {
            content_fps: 0.0,
            idle_ms: 1_000,
            ..sample(t, P1440, 30, LadderCodec::H264, 800_000)
        }));
        assert!(changes.is_empty());
        let changes = run(&mut ladder, &mut now, 1_500, |t| {
            sample(t, P1440, 30, LadderCodec::H264, 800_000)
        });
        assert_eq!(changes.len(), 1);

        let mut ladder = SizeLadder::new();
        let mut now = 0;
        run(&mut ladder, &mut now, 2_000, |t| {
            sample(t, P1440, 30, LadderCodec::H264, 800_000)
        });
        run(&mut ladder, &mut now, 1_000, |t| LadderSample {
            content_fps: 0.0,
            idle_ms: STILL_FORGET_MS,
            ..sample(t, P1440, 30, LadderCodec::H264, 800_000)
        });
        let changes = run(&mut ladder, &mut now, 2_000, |t| {
            sample(t, P1440, 30, LadderCodec::H264, 800_000)
        });
        assert!(changes.is_empty(), "the dwell started over: {changes:?}");
    }

    #[test]
    fn a_recovered_bitrate_steps_up_only_after_the_longer_dwell() {
        let mut ladder = SizeLadder::new();
        let mut now = 0;
        run(&mut ladder, &mut now, 5_000, |t| {
            sample(t, P1440, 30, LadderCodec::H264, 1_000_000)
        });
        assert_eq!(ladder.step(), 3);
        // Just enough for 3/4 at the down threshold is not enough to go up.
        let changes = run(&mut ladder, &mut now, 30_000, |t| {
            sample(t, P1440, 30, LadderCodec::H264, 2_000_000)
        });
        assert!(changes.is_empty(), "{changes:?}");
        let start = now;
        let changes = run(&mut ladder, &mut now, 30_000, |t| {
            sample(t, P1440, 30, LadderCodec::H264, 8_000_000)
        });
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(changes[0].1, 0, "straight back to full size");
        // The smoothing and the dwell both take their time.
        assert!(changes[0].0 - start >= UP_DWELL_MS, "{changes:?}");
    }

    #[test]
    fn a_noisy_bitrate_never_oscillates() {
        // A bandwidth estimate swinging +-40% around 1.6 Mbps every half second, with spikes.
        let mut ladder = SizeLadder::new();
        let mut now = 0;
        let mut i = 0u64;
        let changes = run(&mut ladder, &mut now, 600_000, |t| {
            i += 1;
            let wobble = [1.0, 1.4, 0.6, 1.2, 0.8, 1.35, 0.65, 3.0, 0.9][(i % 9) as usize];
            sample(
                t,
                P1440,
                30,
                LadderCodec::H264,
                (1_600_000.0 * wobble) as i64,
            )
        });
        assert!(changes.len() <= 1, "{changes:?}");
    }

    #[test]
    fn a_bitrate_on_the_edge_settles_and_changes_are_capped() {
        // A bitrate that alternates between bad and good every 4 s, under constant motion.
        let mut ladder = SizeLadder::new();
        let mut now = 0;
        let changes = run(&mut ladder, &mut now, 600_000, |t| {
            let bps = if (t / 4_000) % 2 == 0 {
                600_000
            } else {
                12_000_000
            };
            sample(t, P1440, 30, LadderCodec::H264, bps)
        });
        // Never more than the per-minute cap in any minute, and fewer as the backoff grows.
        for (at, _) in &changes {
            let in_minute = changes
                .iter()
                .filter(|(other, _)| *other >= *at && *other < at + 60_000)
                .count();
            assert!(in_minute <= MAX_CHANGES_PER_MINUTE, "{changes:?}");
        }
        for pair in changes.windows(2) {
            assert!(pair[1].0 - pair[0].0 >= MIN_GAP_MS);
        }
        let late = changes.iter().filter(|(at, _)| *at >= 300_000).count();
        assert!(late <= 8, "the backoff slows flapping down: {changes:?}");
    }

    #[test]
    fn a_still_screen_returns_to_full_size_when_the_settle_can_sharpen_it() {
        let mut ladder = SizeLadder::new();
        let mut now = 0;
        run(&mut ladder, &mut now, 5_000, |t| {
            sample(t, P1440, 30, LadderCodec::H264, 700_000)
        });
        assert_eq!(ladder.step(), 3);
        let stop = now;
        let changes = run(&mut ladder, &mut now, 20_000, |t| LadderSample {
            content_fps: 0.0,
            idle_ms: t - stop,
            ..sample(t, P1440, 30, LadderCodec::H264, 700_000)
        });
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0], (stop + STILL_RETURN_MS, 0));
        // Motion again: back down quickly, the bitrate being known low.
        let start = now;
        let changes = run(&mut ladder, &mut now, 5_000, |t| {
            sample(t, P1440, 30, LadderCodec::H264, 700_000)
        });
        assert_eq!(changes.len(), 1);
        assert!(
            changes[0].0 - start <= RETURN_DOWN_DWELL_MS + 500,
            "{changes:?}"
        );
        // The next return waits twice as long.
        let stop = now;
        let changes = run(&mut ladder, &mut now, 30_000, |t| LadderSample {
            content_fps: 0.0,
            idle_ms: t - stop,
            ..sample(t, P1440, 30, LadderCodec::H264, 700_000)
        });
        assert_eq!(changes, vec![(stop + 2 * STILL_RETURN_MS, 0)]);
    }

    #[test]
    fn a_still_screen_stays_small_when_the_cap_cannot_sharpen_full_size() {
        let mut ladder = SizeLadder::new();
        let mut now = 0;
        let saver = |t: i64, idle: i64| LadderSample {
            cap_bps: 3_000_000,
            content_fps: if idle > 0 { 0.0 } else { 30.0 },
            idle_ms: idle,
            ..sample(t, P2160, 30, LadderCodec::H264, 3_000_000)
        };
        run(&mut ladder, &mut now, 5_000, |t| saver(t, 0));
        assert!(ladder.step() > 0);
        let stop = now;
        let changes = run(&mut ladder, &mut now, 60_000, |t| saver(t, t - stop));
        assert!(changes.is_empty(), "3 Mbps cannot settle 4K: {changes:?}");
    }

    #[test]
    fn saver_lowers_the_size_under_motion() {
        // Saver mode: 30 fps within 3 Mbps.
        let saver = |full, codec| steady_motion_step(full, 30, codec, 3_000_000);
        assert_eq!(saver(P1080, LadderCodec::H264), 0);
        assert!(saver(P1440, LadderCodec::H264) > 0);
        assert!(saver((2940, 1912), LadderCodec::H264) > 0);
        assert!(saver(P2160, LadderCodec::H264) > 0);
        assert!(saver(P2160, LadderCodec::Hevc) > 0);
        assert_eq!(saver(P1440, LadderCodec::Hevc), 0);
    }

    #[test]
    fn a_fixed_benchmark_bitrate_bypasses_the_ladder() {
        let mut ladder = SizeLadder::new();
        let mut now = 0;
        let changes = run(&mut ladder, &mut now, 60_000, |t| LadderSample {
            fixed_rate: true,
            ..sample(t, P2160, 60, LadderCodec::H264, 300_000)
        });
        assert!(changes.is_empty());
        assert_eq!(ladder.step(), 0);
        // A ladder already down goes back to full size at once.
        let mut ladder = SizeLadder::new();
        let mut now = 0;
        run(&mut ladder, &mut now, 5_000, |t| {
            sample(t, P2160, 60, LadderCodec::H264, 300_000)
        });
        assert!(ladder.step() > 0);
        assert_eq!(
            ladder.tick(&LadderSample {
                fixed_rate: true,
                ..sample(now + 500, P2160, 60, LadderCodec::H264, 300_000)
            }),
            Some(0)
        );
    }

    #[test]
    fn an_unknown_bitrate_changes_nothing() {
        let mut ladder = SizeLadder::new();
        let mut now = 0;
        let changes = run(&mut ladder, &mut now, 30_000, |t| {
            sample(t, P2160, 60, LadderCodec::H264, 0)
        });
        assert!(changes.is_empty());
    }

    #[test]
    fn a_new_source_size_restarts_the_clocks_and_respects_its_floor() {
        let mut ladder = SizeLadder::new();
        let mut now = 0;
        run(&mut ladder, &mut now, 5_000, |t| {
            sample(t, P2160, 30, LadderCodec::H264, 500_000)
        });
        assert_eq!(ladder.step(), 4);
        // The viewer turns the phone: the fit is now 1080p, where step 4 is below the floor.
        assert_eq!(
            ladder.tick(&sample(now + 500, P1080, 30, LadderCodec::H264, 500_000)),
            Some(3)
        );
        now += 500;
        assert_eq!(ladder.step(), 3);
        assert_eq!(scaled_size(P1080, 4), (960, 540));
        // A small window: nothing to scale, at once and from then on.
        let changes = run(&mut ladder, &mut now, 10_000, |t| {
            sample(t, (1200, 800), 30, LadderCodec::H264, 500_000)
        });
        assert_eq!(changes.iter().map(|c| c.1).collect::<Vec<_>>(), vec![0]);
        assert_eq!(ladder.step(), 0);
    }

    #[test]
    fn a_step_the_capture_kept_is_adopted() {
        let mut ladder = SizeLadder::new();
        let mut now = 0;
        run(&mut ladder, &mut now, 5_000, |t| {
            sample(t, P1440, 30, LadderCodec::H264, 800_000)
        });
        assert_eq!(ladder.step(), 3);
        // The resize failed: the capture is still at full size, and the ladder follows it.
        ladder.adopt(0);
        assert_eq!(ladder.step(), 0);
        let changes = run(&mut ladder, &mut now, 10_000, |t| {
            sample(t, P1440, 30, LadderCodec::H264, 800_000)
        });
        assert_eq!(changes.first().map(|c| c.1), Some(3), "it tries again");
    }

    #[test]
    fn the_step_never_exceeds_the_full_fit() {
        for full in [P1080, P1440, P2160, (2940, 1912), (1180, 2556), (800, 600)] {
            for step in 0..8 {
                let (w, h) = scaled_size(full, step);
                assert!(w <= full.0 && h <= full.1);
            }
        }
    }

    /// The step a minute of motion settles on, for the table in the change description.
    #[test]
    #[ignore = "prints the ladder table"]
    fn print_ladder_table() {
        for codec in [LadderCodec::H264, LadderCodec::Hevc] {
            for fps in [30, 60] {
                for (name, full) in [("1080p", P1080), ("1440p", P1440), ("4K", P2160)] {
                    let row: Vec<String> = [500_000, 1_000_000, 2_000_000, 4_000_000, 8_000_000]
                        .iter()
                        .map(|bps| {
                            let (w, h) =
                                scaled_size(full, steady_motion_step(full, fps, codec, *bps));
                            format!("{w}x{h}")
                        })
                        .collect();
                    println!("{codec:?} {fps} fps {name}: {}", row.join(" | "));
                }
            }
        }
    }
}
