//! Transport-wide-cc (TWCC) RTCP feedback parser and trendline delay-based bandwidth
//! estimator, with an acknowledged/sent bitrate estimator, a one-way queuing delay tracker,
//! an AIMD rate controller and a loss-based controller.
//!
//! Sans-IO: every entry point takes the current time in microseconds as an argument.

#![deny(unsafe_op_in_unsafe_fn)]
#![forbid(unsafe_code)]
// Bounds are applied as separate comparisons, in a fixed order, so the results for NaN
// and signed-zero inputs are fully defined (`clamp` would panic or differ on them).
#![allow(clippy::manual_clamp, clippy::manual_range_contains)]

use core::fmt;

/// Number of slots in the sent-packet ring (indexed by TWCC sequence number).
pub const PKT_RING: u32 = 4096;
/// Mask applied to a TWCC sequence number to index the sent-packet ring.
pub const PKT_MASK: u32 = PKT_RING - 1;
/// Number of sequence numbers covered by the "already reported" bitmap.
pub const FB_WIN: u32 = 16384;
/// Mask applied to a TWCC sequence number to index the "already reported" bitmap.
pub const FB_MASK: u32 = FB_WIN - 1;
/// Number of points kept by the trendline linear regression.
pub const TREND_WINDOW: usize = 20;
/// Number of samples kept by the acknowledged and sent bitrate estimators.
pub const ACK_WINDOW: usize = 64;

const DEFAULT_MIN_BPS: u32 = 300_000;
const DEFAULT_MAX_BPS: u32 = 25_000_000;
const BURST_GROUP_US: i64 = 5000;
const BURST_MAX_RECV_US: i64 = 35000;
const TREND_GAIN: f64 = 4.0;
const TREND_SMOOTH: f64 = 0.9;
const K_UP: f64 = 0.0087;
const K_DOWN: f64 = 0.00018;
const MIN_THRESH_MS: f64 = 6.0;
const MAX_THRESH_MS: f64 = 600.0;
const MAX_THRESH_DT_MS: f64 = 100.0;
const OVERUSE_TIME_MS: f64 = 85.0;
const ACK_WINDOW_US: i64 = 350_000;
const FAST_ACK_WINDOW_US: i64 = 120_000;
const SENT_BUCKET_US: i64 = 20000;
const OWD_WIN_US: i64 = 10_000_000;

/// Reasons a TWCC feedback packet is rejected; the estimator state is left untouched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BweError {
    /// Shorter than the 20-byte TWCC header.
    TooShort,
    /// Not RTCP version 2, PT 205, FMT 15.
    NotTwcc,
    /// Padding bit set with a zero or oversized padding length.
    BadPadding,
    /// Packet status count is zero or larger than the sent-packet ring.
    BadStatusCount,
    /// A run-length chunk has a run length of zero.
    ZeroRun,
    /// Status chunks or receive deltas run past the end of the payload.
    Truncated,
}

impl fmt::Display for BweError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            BweError::TooShort => "twcc feedback shorter than header",
            BweError::NotTwcc => "not a twcc feedback packet",
            BweError::BadPadding => "invalid rtcp padding",
            BweError::BadStatusCount => "invalid packet status count",
            BweError::ZeroRun => "run-length chunk with zero run",
            BweError::Truncated => "truncated status chunks or deltas",
        };
        f.write_str(s)
    }
}

impl std::error::Error for BweError {}

/// Delay-based detector verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BwUsage {
    /// Delay trend within the adaptive threshold.
    #[default]
    Normal = 0,
    /// Delay trend below the negative threshold.
    Underuse = 1,
    /// Delay trend above the threshold long enough to signal congestion.
    Overuse = 2,
}

/// AIMD rate controller state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RateState {
    /// Rate is allowed to grow.
    #[default]
    Increase = 0,
    /// Rate is held.
    Hold = 1,
    /// Rate was just cut.
    Decrease = 2,
}

/// One slot of the sent-packet ring.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SentPkt {
    /// TWCC sequence number stored in this slot.
    pub twcc_seq: u16,
    /// Packet size in bytes.
    pub size_bytes: u16,
    /// Slot holds a sent packet.
    pub valid: bool,
    /// Packet was a retransmission.
    pub is_rtx: bool,
    /// Feedback status: 0 = unreported, 1 = reported lost, 2 = reported received.
    pub reported: u8,
    /// Send time in microseconds.
    pub send_time_us: i64,
}

/// A group of packets sent within 5 ms, used for inter-arrival deltas.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Burst {
    /// Burst holds at least one packet.
    pub valid: bool,
    /// Send time of the first packet.
    pub first_send_us: i64,
    /// Send time of the latest packet.
    pub last_send_us: i64,
    /// Receive time of the first packet.
    pub first_recv_us: i64,
    /// Receive time of the latest packet.
    pub last_recv_us: i64,
}

/// One point of the trendline regression.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TrendPt {
    /// Arrival time relative to the first arrival, in ms.
    pub arrival_ms: f64,
    /// Smoothed accumulated delay, in ms.
    pub smoothed_delay_ms: f64,
}

/// One sample of a bitrate estimator.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AckSample {
    /// Sample time in microseconds.
    pub time_us: i64,
    /// Bytes counted at that time.
    pub bytes: u32,
}

/// Bandwidth estimator state.
#[derive(Debug, Clone, PartialEq)]
pub struct Bwe {
    /// Lower bound of every target, bits per second.
    pub min_bps: u32,
    /// Upper bound of every target, bits per second.
    pub max_bps: u32,
    /// Delay-based target, bits per second.
    pub delay_target_bps: u32,
    /// Loss-based target, bits per second.
    pub loss_target_bps: u32,
    /// Combined target handed to the encoder, bits per second.
    pub target_bps: u32,
    /// Last target reported to the caller.
    pub last_notified_bps: u32,
    /// Time of the last report to the caller.
    pub last_notify_us: i64,

    /// Sent packets indexed by `seq & PKT_MASK` (length `PKT_RING`).
    pub sent_ring: Box<[SentPkt]>,
    /// Bitmap of sequence numbers already counted by feedback (`FB_WIN` bits).
    pub fb_reported: Box<[u64]>,
    /// Highest TWCC sequence number sent.
    pub last_sent_seq: u16,
    /// `last_sent_seq` is set.
    pub has_sent_seq: bool,

    /// A feedback reference time has been seen.
    pub has_ref_time: bool,
    /// Last 24-bit reference time (64 ms units).
    pub last_ref_time_24: i32,
    /// Unwrapped reference time base in microseconds.
    pub ref_time_base_us: i64,

    /// Previous completed send burst.
    pub prev_burst: Burst,
    /// Burst being accumulated.
    pub cur_burst: Burst,

    /// Accumulated inter-group delay variation, ms.
    pub accumulated_delay_ms: f64,
    /// Exponentially smoothed accumulated delay, ms.
    pub smoothed_delay_ms: f64,
    /// Arrival time of the first delta, ms.
    pub first_arrival_ms: f64,
    /// `first_arrival_ms` is set.
    pub has_first_arrival: bool,
    /// Arrival time of the last delta, ms.
    pub last_trend_arrival_ms: f64,
    /// Modified trend of the previous delta.
    pub prev_modified_trend: f64,
    /// Adaptive overuse threshold, ms.
    pub threshold_ms: f64,
    /// Time spent above the threshold, ms (-1 when not overusing).
    pub overuse_time_ms: f64,
    /// Consecutive deltas above the threshold.
    pub overuse_counter: i32,
    /// Number of deltas seen, capped at 1000.
    pub num_deltas: u32,
    /// Trendline regression points (ring of `TREND_WINDOW`).
    pub trend_hist: [TrendPt; TREND_WINDOW],
    /// Number of valid regression points.
    pub trend_count: usize,
    /// Next regression slot to write.
    pub trend_head: usize,
    /// Detector verdict.
    pub bw_state: BwUsage,

    /// AIMD state.
    pub rate_state: RateState,
    /// Time of the last rate update.
    pub last_rate_update_us: i64,
    /// Time of the last overuse signal.
    pub last_overuse_us: i64,
    /// Time of the last rate decrease.
    pub last_decrease_us: i64,
    /// Highest send time acknowledged by the last feedback.
    pub fb_max_send_us: i64,
    /// `fb_max_send_us` is set.
    pub has_fb_max_send: bool,
    /// An overuse or loss cut happened recently.
    pub had_overuse: bool,
    /// Sender was application-limited at the last update.
    pub was_idle_alr: bool,
    /// Time the sender left the application-limited state.
    pub idle_exit_us: i64,
    /// Fast ramp allowed until this time.
    pub burst_ramp_until_us: i64,

    /// Acknowledged bytes samples (ring of `ACK_WINDOW`).
    pub ack_ring: [AckSample; ACK_WINDOW],
    /// Next acknowledged sample slot.
    pub ack_head: usize,
    /// Number of acknowledged samples.
    pub ack_count: usize,
    /// Acknowledged bitrate over 350 ms (smoothed), bits per second.
    pub acked_bps: f64,
    /// Acknowledged bitrate over 120 ms, bits per second.
    pub fast_acked_bps: f64,

    /// One-way delay tracking started.
    pub has_owd: bool,
    /// Minimum one-way delay in the current window, us.
    pub owd_win_cur_us: i64,
    /// Minimum one-way delay in the previous window, us.
    pub owd_win_prev_us: i64,
    /// Start of the current one-way delay window.
    pub owd_win_start_us: i64,
    /// One-way delay anchor for route-change detection, us.
    pub owd_anchor_us: i64,
    /// Time the one-way delay last moved by 3 ms or more.
    pub last_owd_change_us: i64,
    /// Time queuing delay first exceeded 95 ms (0 if not high).
    pub qdelay_high_since_us: i64,
    /// Relative queuing delay, ms.
    pub qdelay_ms: f64,

    /// Sent bytes buckets (ring of `ACK_WINDOW`, 20 ms buckets).
    pub sent_rate_ring: [AckSample; ACK_WINDOW],
    /// Next sent bucket slot.
    pub sent_rate_head: usize,
    /// Number of sent buckets.
    pub sent_rate_count: usize,
    /// Start of the current sent bucket.
    pub sent_bucket_start_us: i64,
    /// Sent bitrate over 350 ms (smoothed), bits per second.
    pub sent_bps: f64,

    /// Packets received in the loss window.
    pub loss_win_recv: u32,
    /// Packets lost in the loss window.
    pub loss_win_lost: u32,
    /// Start of the loss window.
    pub loss_win_start_us: i64,
    /// Time of the last loss-based decrease.
    pub last_loss_decrease_us: i64,
    /// Loss rate of the last dense loss window.
    pub last_loss_rate: f64,

    /// Latest RTT sample, ms (0 if unmeasured).
    pub rtt_ms: f64,
    /// Windowed minimum RTT, ms (0 if unmeasured).
    pub min_rtt_ms: f64,
    /// Minimum RTT in the current window, ms.
    pub rtt_win_cur_ms: f64,
    /// Minimum RTT in the previous window, ms.
    pub rtt_win_prev_ms: f64,
    /// Start of the current RTT window.
    pub rtt_win_start_us: i64,
}

fn rd_be16(p: &[u8], off: usize) -> u16 {
    ((p[off] as u16) << 8) | (p[off + 1] as u16)
}

fn clamp_u32(v: f64, lo: u32, hi: u32) -> u32 {
    if v < lo as f64 {
        return lo;
    }
    if v > hi as f64 {
        return hi;
    }
    v as u32
}

fn rate_window_estimate(
    ring: &[AckSample],
    count: usize,
    now_us: i64,
    window_us: i64,
    use_ema: bool,
    io_bps: &mut f64,
) {
    let mut win_start_us = now_us;
    let mut fallback_start_us: i64 = 0;
    let mut has_fallback = false;
    for s in &ring[..count] {
        let t = s.time_us;
        if now_us > t {
            let age = now_us.wrapping_sub(t);
            if age <= window_us {
                if t < win_start_us {
                    win_start_us = t;
                }
            } else if age <= 1_000_000 && (!has_fallback || t > fallback_start_us) {
                fallback_start_us = t;
                has_fallback = true;
            }
        }
    }
    if win_start_us == now_us && has_fallback {
        win_start_us = fallback_start_us;
    }
    if now_us <= win_start_us {
        return;
    }

    let span_us = now_us.wrapping_sub(win_start_us);
    if span_us < 40000 {
        return;
    }

    let mut sum_bytes: u64 = 0;
    for s in &ring[..count] {
        let t = s.time_us;
        if t > win_start_us && t <= now_us {
            sum_bytes = sum_bytes.wrapping_add(s.bytes as u64);
        }
    }
    if sum_bytes > 0 {
        let inst_bps = ((sum_bytes as f64) * 8.0 * 1e6) / (span_us as f64);
        if !use_ema || *io_bps <= 0.0 {
            *io_bps = inst_bps;
        } else {
            let alpha = if inst_bps < *io_bps { 0.55 } else { 0.35 };
            *io_bps = (1.0 - alpha) * (*io_bps) + alpha * inst_bps;
        }
    }
}

impl Default for Bwe {
    fn default() -> Self {
        Bwe::new(0, 0)
    }
}

impl Bwe {
    fn zeroed() -> Self {
        Bwe {
            min_bps: 0,
            max_bps: 0,
            delay_target_bps: 0,
            loss_target_bps: 0,
            target_bps: 0,
            last_notified_bps: 0,
            last_notify_us: 0,
            sent_ring: vec![SentPkt::default(); PKT_RING as usize].into_boxed_slice(),
            fb_reported: vec![0u64; (FB_WIN / 64) as usize].into_boxed_slice(),
            last_sent_seq: 0,
            has_sent_seq: false,
            has_ref_time: false,
            last_ref_time_24: 0,
            ref_time_base_us: 0,
            prev_burst: Burst::default(),
            cur_burst: Burst::default(),
            accumulated_delay_ms: 0.0,
            smoothed_delay_ms: 0.0,
            first_arrival_ms: 0.0,
            has_first_arrival: false,
            last_trend_arrival_ms: 0.0,
            prev_modified_trend: 0.0,
            threshold_ms: 0.0,
            overuse_time_ms: 0.0,
            overuse_counter: 0,
            num_deltas: 0,
            trend_hist: [TrendPt::default(); TREND_WINDOW],
            trend_count: 0,
            trend_head: 0,
            bw_state: BwUsage::Normal,
            rate_state: RateState::Increase,
            last_rate_update_us: 0,
            last_overuse_us: 0,
            last_decrease_us: 0,
            fb_max_send_us: 0,
            has_fb_max_send: false,
            had_overuse: false,
            was_idle_alr: false,
            idle_exit_us: 0,
            burst_ramp_until_us: 0,
            ack_ring: [AckSample::default(); ACK_WINDOW],
            ack_head: 0,
            ack_count: 0,
            acked_bps: 0.0,
            fast_acked_bps: 0.0,
            has_owd: false,
            owd_win_cur_us: 0,
            owd_win_prev_us: 0,
            owd_win_start_us: 0,
            owd_anchor_us: 0,
            last_owd_change_us: 0,
            qdelay_high_since_us: 0,
            qdelay_ms: 0.0,
            sent_rate_ring: [AckSample::default(); ACK_WINDOW],
            sent_rate_head: 0,
            sent_rate_count: 0,
            sent_bucket_start_us: 0,
            sent_bps: 0.0,
            loss_win_recv: 0,
            loss_win_lost: 0,
            loss_win_start_us: 0,
            last_loss_decrease_us: 0,
            last_loss_rate: 0.0,
            rtt_ms: 0.0,
            min_rtt_ms: 0.0,
            rtt_win_cur_ms: 0.0,
            rtt_win_prev_ms: 0.0,
            rtt_win_start_us: 0,
        }
    }

    /// Creates an estimator; a zero bound selects the default (300 kbps / 25 Mbps).
    pub fn new(min_bps: u32, max_bps: u32) -> Self {
        let mut b = Bwe::zeroed();
        b.init_fields(min_bps, max_bps);
        b
    }

    /// Resets the estimator to its initial state, as `new` does.
    pub fn init(&mut self, min_bps: u32, max_bps: u32) {
        *self = Bwe::new(min_bps, max_bps);
    }

    fn init_fields(&mut self, min_bps: u32, max_bps: u32) {
        self.min_bps = if min_bps > 0 {
            min_bps
        } else {
            DEFAULT_MIN_BPS
        };
        self.max_bps = if max_bps > 0 {
            max_bps
        } else {
            DEFAULT_MAX_BPS
        };
        if self.max_bps < self.min_bps {
            self.max_bps = self.min_bps;
        }

        let start_bps = clamp_u32(4_000_000.0, self.min_bps, self.max_bps);
        self.delay_target_bps = start_bps;
        self.loss_target_bps = self.max_bps;
        self.target_bps = start_bps;
        self.last_notified_bps = start_bps;
        self.threshold_ms = 12.5;
        self.bw_state = BwUsage::Normal;
        self.rate_state = RateState::Increase;
    }

    /// Changes the bitrate bounds (zero keeps a bound) and re-clamps every target.
    pub fn set_limits(&mut self, min_bps: u32, max_bps: u32) {
        if min_bps > 0 {
            self.min_bps = min_bps;
        }
        if max_bps > 0 {
            self.max_bps = max_bps;
        }
        if self.max_bps < self.min_bps {
            self.max_bps = self.min_bps;
        }
        self.delay_target_bps = clamp_u32(self.delay_target_bps as f64, self.min_bps, self.max_bps);
        self.loss_target_bps = clamp_u32(self.loss_target_bps as f64, self.min_bps, self.max_bps);
        let combined = if self.delay_target_bps < self.loss_target_bps {
            self.delay_target_bps
        } else {
            self.loss_target_bps
        };
        self.target_bps = clamp_u32(combined as f64, self.min_bps, self.max_bps);
    }

    /// Feeds an RTT sample in ms; non-finite or non-positive samples are ignored.
    pub fn on_rtt(&mut self, rtt_ms: f64, now_us: i64) {
        if !rtt_ms.is_finite() || rtt_ms <= 0.0 {
            return;
        }
        self.rtt_ms = rtt_ms;
        if self.rtt_win_cur_ms <= 0.0 {
            self.rtt_win_cur_ms = rtt_ms;
            self.rtt_win_prev_ms = rtt_ms;
            self.rtt_win_start_us = now_us;
        } else if now_us > 0 && self.rtt_win_start_us == 0 {
            self.rtt_win_start_us = now_us;
            if rtt_ms < self.rtt_win_cur_ms {
                self.rtt_win_cur_ms = rtt_ms;
            }
        } else if now_us > self.rtt_win_start_us
            && now_us.wrapping_sub(self.rtt_win_start_us) >= 5_000_000
        {
            if now_us.wrapping_sub(self.rtt_win_start_us) >= 10_000_000 {
                self.rtt_win_prev_ms = rtt_ms;
            } else {
                self.rtt_win_prev_ms = self.rtt_win_cur_ms;
            }
            self.rtt_win_cur_ms = rtt_ms;
            self.rtt_win_start_us = now_us;
        } else if rtt_ms < self.rtt_win_cur_ms {
            self.rtt_win_cur_ms = rtt_ms;
        }
        self.min_rtt_ms =
            if self.rtt_win_prev_ms > 0.0 && self.rtt_win_prev_ms < self.rtt_win_cur_ms {
                self.rtt_win_prev_ms
            } else {
                self.rtt_win_cur_ms
            };
    }

    /// Raises the start rate on a short first RTT; returns the new target if it changed.
    pub fn on_initial_rtt(&mut self, rtt_ms: f64) -> Option<u32> {
        if !rtt_ms.is_finite() || rtt_ms <= 0.0 {
            return None;
        }
        self.on_rtt(rtt_ms, self.last_rate_update_us);
        if rtt_ms >= 20.0 {
            return None;
        }
        if self.had_overuse || self.num_deltas != 0 {
            return None;
        }
        let start_bps = if rtt_ms < 15.0 {
            if self.max_bps >= 30_000_000 {
                18_000_000.0
            } else {
                12_000_000.0
            }
        } else {
            10_000_000.0
        };
        let init_start = clamp_u32(start_bps, self.min_bps, self.max_bps);
        if init_start <= self.delay_target_bps {
            return None;
        }
        self.delay_target_bps = init_start;
        let combined = if self.delay_target_bps < self.loss_target_bps {
            self.delay_target_bps
        } else {
            self.loss_target_bps
        };
        self.target_bps = clamp_u32(combined as f64, self.min_bps, self.max_bps);
        self.last_notified_bps = self.target_bps;
        Some(self.target_bps)
    }

    fn sent_estimator_update(&mut self, send_time_us: i64, sent_bytes: u32) {
        if sent_bytes == 0 {
            return;
        }
        if self.sent_rate_count > 0
            && send_time_us >= self.sent_bucket_start_us
            && send_time_us.wrapping_sub(self.sent_bucket_start_us) < SENT_BUCKET_US
        {
            let last = (self.sent_rate_head + ACK_WINDOW - 1) % ACK_WINDOW;
            let s = &mut self.sent_rate_ring[last];
            s.bytes = s.bytes.wrapping_add(sent_bytes);
            s.time_us = send_time_us;
            return;
        }
        self.sent_rate_ring[self.sent_rate_head].time_us = send_time_us;
        self.sent_rate_ring[self.sent_rate_head].bytes = sent_bytes;
        self.sent_rate_head = (self.sent_rate_head + 1) % ACK_WINDOW;
        if self.sent_rate_count < ACK_WINDOW {
            self.sent_rate_count += 1;
        }
        self.sent_bucket_start_us = send_time_us;
        rate_window_estimate(
            &self.sent_rate_ring,
            self.sent_rate_count,
            send_time_us,
            ACK_WINDOW_US,
            true,
            &mut self.sent_bps,
        );
    }

    fn is_idle_alr(&self) -> bool {
        self.sent_bps > 0.0
            && self.sent_bps < 500_000.0
            && self.sent_bps < 0.5 * (self.delay_target_bps as f64)
            && self.sent_bps < 0.5 * (self.target_bps as f64)
    }

    fn is_semi_idle_healthy(&self) -> bool {
        self.sent_bps > 0.0
            && self.sent_bps < 2_500_000.0
            && self.sent_bps < 0.20 * (self.delay_target_bps as f64)
            && self.acked_bps >= 0.50 * self.sent_bps
            && self.last_loss_rate < 0.02
    }

    fn fb_bitmap_test(&self, seq: u16) -> bool {
        let idx = (seq as u32 & FB_MASK) as usize;
        (self.fb_reported[idx >> 6] & (1u64 << (idx & 63))) != 0
    }

    fn fb_bitmap_set(&mut self, seq: u16) {
        let idx = (seq as u32 & FB_MASK) as usize;
        self.fb_reported[idx >> 6] |= 1u64 << (idx & 63);
    }

    fn fb_bitmap_clear(&mut self, seq: u16) {
        let idx = (seq as u32 & FB_MASK) as usize;
        self.fb_reported[idx >> 6] &= !(1u64 << (idx & 63));
    }

    /// Records a sent packet carrying a TWCC sequence number.
    pub fn on_packet_sent(
        &mut self,
        twcc_seq: u16,
        send_time_us: i64,
        size_bytes: u16,
        is_rtx: bool,
    ) {
        let slot = &mut self.sent_ring[(twcc_seq as u32 & PKT_MASK) as usize];
        slot.twcc_seq = twcc_seq;
        slot.size_bytes = size_bytes;
        slot.valid = true;
        slot.is_rtx = is_rtx;
        slot.reported = 0;
        slot.send_time_us = send_time_us;
        self.fb_bitmap_clear(twcc_seq);
        if !self.has_sent_seq || (twcc_seq.wrapping_sub(self.last_sent_seq) as i16) > 0 {
            self.has_sent_seq = true;
            self.last_sent_seq = twcc_seq;
        }
        self.sent_estimator_update(send_time_us, size_bytes as u32);
    }

    fn trendline_linear_fit(&self) -> f64 {
        if self.trend_count < 2 {
            return 0.0;
        }
        let mut sum_x = 0.0;
        let mut sum_y = 0.0;
        for p in &self.trend_hist[..self.trend_count] {
            sum_x += p.arrival_ms;
            sum_y += p.smoothed_delay_ms;
        }
        let x_avg = sum_x / (self.trend_count as f64);
        let y_avg = sum_y / (self.trend_count as f64);
        let mut num = 0.0;
        let mut den = 0.0;
        for p in &self.trend_hist[..self.trend_count] {
            let dx = p.arrival_ms - x_avg;
            let dy = p.smoothed_delay_ms - y_avg;
            num += dx * dy;
            den += dx * dx;
        }
        if den <= 1e-9 {
            return 0.0;
        }
        num / den
    }

    fn trendline_update(&mut self, recv_time_ms: f64, delay_delta_ms: f64) {
        if !self.has_first_arrival {
            self.has_first_arrival = true;
            self.first_arrival_ms = recv_time_ms;
            self.last_trend_arrival_ms = recv_time_ms;
        }

        let mut delta_t_ms = recv_time_ms - self.last_trend_arrival_ms;
        if delta_t_ms < 0.0 {
            delta_t_ms = 0.0;
        }
        if delta_t_ms > 500.0 {
            delta_t_ms = 500.0;
        }
        self.last_trend_arrival_ms = recv_time_ms;

        self.num_deltas = self.num_deltas.wrapping_add(1);
        if self.num_deltas > 1000 {
            self.num_deltas = 1000;
        }

        self.accumulated_delay_ms += delay_delta_ms;
        self.smoothed_delay_ms = TREND_SMOOTH * self.smoothed_delay_ms
            + (1.0 - TREND_SMOOTH) * self.accumulated_delay_ms;

        let rel_arrival_ms = recv_time_ms - self.first_arrival_ms;
        self.trend_hist[self.trend_head].arrival_ms = rel_arrival_ms;
        self.trend_hist[self.trend_head].smoothed_delay_ms = self.smoothed_delay_ms;
        self.trend_head = (self.trend_head + 1) % TREND_WINDOW;
        if self.trend_count < TREND_WINDOW {
            self.trend_count += 1;
        }

        let mut trend = 0.0;
        if self.trend_count >= 5 {
            trend = self.trendline_linear_fit();
        }

        let min_deltas = if self.num_deltas < 60 {
            self.num_deltas as f64
        } else {
            60.0
        };
        let modified_trend = min_deltas * trend * TREND_GAIN;

        if modified_trend > self.threshold_ms {
            if self.overuse_time_ms < 0.0 {
                self.overuse_time_ms = delta_t_ms * 0.5;
            } else {
                self.overuse_time_ms += delta_t_ms;
            }
            self.overuse_counter = self.overuse_counter.wrapping_add(1);
            if self.overuse_time_ms > OVERUSE_TIME_MS
                && self.overuse_counter > 1
                && modified_trend >= self.prev_modified_trend
            {
                self.overuse_time_ms = 0.0;
                self.overuse_counter = 0;
                self.bw_state = BwUsage::Overuse;
            }
        } else if modified_trend < -self.threshold_ms {
            self.overuse_time_ms = -1.0;
            self.overuse_counter = 0;
            self.bw_state = BwUsage::Underuse;
        } else {
            self.overuse_time_ms = -1.0;
            self.overuse_counter = 0;
            self.bw_state = BwUsage::Normal;
        }

        let abs_trend = modified_trend.abs();
        if abs_trend <= self.threshold_ms + 15.0 {
            let thresh_dt_ms = if delta_t_ms > MAX_THRESH_DT_MS {
                MAX_THRESH_DT_MS
            } else {
                delta_t_ms
            };
            if abs_trend < self.threshold_ms {
                self.threshold_ms -= K_DOWN * self.threshold_ms * thresh_dt_ms;
            } else {
                self.threshold_ms += K_UP * (abs_trend - self.threshold_ms) * thresh_dt_ms;
            }
            if self.threshold_ms < MIN_THRESH_MS {
                self.threshold_ms = MIN_THRESH_MS;
            }
            if self.threshold_ms > MAX_THRESH_MS {
                self.threshold_ms = MAX_THRESH_MS;
            }
        }

        self.prev_modified_trend = modified_trend;
    }

    fn burst_add_packet(&mut self, send_us: i64, recv_us: i64) {
        if !self.cur_burst.valid {
            self.cur_burst = Burst {
                valid: true,
                first_send_us: send_us,
                last_send_us: send_us,
                first_recv_us: recv_us,
                last_recv_us: recv_us,
            };
            return;
        }

        if send_us < self.cur_burst.first_send_us {
            // Reordered send timestamp; ignored for burst grouping.
            return;
        }

        if send_us.wrapping_sub(self.cur_burst.first_send_us) <= BURST_GROUP_US
            && recv_us.wrapping_sub(self.cur_burst.first_recv_us) <= BURST_MAX_RECV_US
        {
            if send_us >= self.cur_burst.last_send_us {
                self.cur_burst.last_send_us = send_us;
                self.cur_burst.last_recv_us = recv_us;
            }
            return;
        }

        // Complete the current burst and compute its inter-arrival delta against the previous one.
        if self.prev_burst.valid {
            let send_delta_ms = (self
                .cur_burst
                .last_send_us
                .wrapping_sub(self.prev_burst.last_send_us)
                as f64)
                / 1000.0;
            let recv_delta_ms = (self
                .cur_burst
                .last_recv_us
                .wrapping_sub(self.prev_burst.last_recv_us)
                as f64)
                / 1000.0;
            if send_delta_ms >= 0.0
                && send_delta_ms < 1000.0
                && (send_delta_ms > 0.0 || recv_delta_ms > 5.0)
                && recv_delta_ms > -1000.0
                && recv_delta_ms < 2000.0
            {
                let delay_delta_ms = recv_delta_ms - send_delta_ms;
                let recv_time_ms = (self.cur_burst.last_recv_us as f64) / 1000.0;
                self.trendline_update(recv_time_ms, delay_delta_ms);
            }
        }

        self.prev_burst = self.cur_burst;
        self.cur_burst = Burst {
            valid: true,
            first_send_us: send_us,
            last_send_us: send_us,
            first_recv_us: recv_us,
            last_recv_us: recv_us,
        };
    }

    fn ack_estimator_update(&mut self, now_us: i64, acked_bytes: u32) {
        if acked_bytes == 0 {
            return;
        }
        self.ack_ring[self.ack_head].time_us = now_us;
        self.ack_ring[self.ack_head].bytes = acked_bytes;
        self.ack_head = (self.ack_head + 1) % ACK_WINDOW;
        if self.ack_count < ACK_WINDOW {
            self.ack_count += 1;
        }
        rate_window_estimate(
            &self.ack_ring,
            self.ack_count,
            now_us,
            ACK_WINDOW_US,
            true,
            &mut self.acked_bps,
        );
        rate_window_estimate(
            &self.ack_ring,
            self.ack_count,
            now_us,
            FAST_ACK_WINDOW_US,
            false,
            &mut self.fast_acked_bps,
        );
    }

    fn owd_update(&mut self, now_us: i64, fb_min_owd_us: i64) {
        if !self.has_owd {
            self.has_owd = true;
            self.owd_win_cur_us = fb_min_owd_us;
            self.owd_win_prev_us = fb_min_owd_us;
            self.owd_anchor_us = fb_min_owd_us;
            self.owd_win_start_us = now_us;
            self.last_owd_change_us = now_us;
            self.qdelay_ms = 0.0;
            return;
        }
        if now_us.wrapping_sub(self.owd_win_start_us) >= OWD_WIN_US {
            self.owd_win_prev_us = self.owd_win_cur_us;
            self.owd_win_cur_us = fb_min_owd_us;
            self.owd_win_start_us = now_us;
        } else if fb_min_owd_us < self.owd_win_cur_us {
            self.owd_win_cur_us = fb_min_owd_us;
        }
        let base_us = if self.owd_win_cur_us < self.owd_win_prev_us {
            self.owd_win_cur_us
        } else {
            self.owd_win_prev_us
        };
        let mut new_q = (fb_min_owd_us.wrapping_sub(base_us) as f64) / 1000.0;
        if new_q < 0.0 {
            new_q = 0.0;
        }
        let mut anchor_diff = fb_min_owd_us.wrapping_sub(self.owd_anchor_us);
        if anchor_diff < 0 {
            anchor_diff = anchor_diff.wrapping_neg();
        }
        if anchor_diff >= 3000 {
            self.owd_anchor_us = fb_min_owd_us;
            self.last_owd_change_us = now_us;
        } else if new_q > 50.0 && now_us.wrapping_sub(self.last_owd_change_us) >= 600_000 {
            self.owd_win_cur_us = fb_min_owd_us;
            self.owd_win_prev_us = fb_min_owd_us;
            self.owd_anchor_us = fb_min_owd_us;
            self.owd_win_start_us = now_us;
            self.qdelay_high_since_us = 0;
            new_q = 0.0;
        }
        if new_q > 95.0 {
            if self.qdelay_high_since_us == 0 {
                self.qdelay_high_since_us = now_us;
            }
        } else if new_q <= 75.0 {
            self.qdelay_high_since_us = 0;
        }
        self.qdelay_ms = new_q;
    }

    fn is_severe_mismatch(&self) -> bool {
        self.qdelay_ms > 75.0
            && self.fast_acked_bps > 0.0
            && self.sent_bps >= 2_500_000.0
            && self.fast_acked_bps < 0.55 * self.sent_bps
            && (self.acked_bps <= 0.0 || self.acked_bps < 0.72 * self.sent_bps)
    }

    fn wan_factor(&self) -> f64 {
        let rtt_ms = if self.min_rtt_ms > 0.0 {
            self.min_rtt_ms
        } else {
            self.rtt_ms
        };
        if rtt_ms <= 20.0 {
            return 0.0;
        }
        if rtt_ms >= 80.0 {
            return 1.0;
        }
        (rtt_ms - 20.0) / 60.0
    }

    fn aimd_update(&mut self, now_us: i64) {
        if self.last_rate_update_us == 0 {
            self.last_rate_update_us = now_us;
        }
        let mut dt_sec = (now_us.wrapping_sub(self.last_rate_update_us) as f64) / 1e6;
        if dt_sec < 0.0 {
            dt_sec = 0.0;
        }
        if dt_sec > 1.0 {
            dt_sec = 1.0;
        }
        let wan_t = self.wan_factor();

        let idle_alr = self.is_idle_alr();
        if idle_alr {
            self.was_idle_alr = true;
            self.burst_ramp_until_us = 0;
        } else if self.was_idle_alr && self.sent_bps >= 0.40 * (self.delay_target_bps as f64) {
            self.was_idle_alr = false;
            self.idle_exit_us = now_us;
            if !self.had_overuse
                && self.last_loss_rate == 0.0
                && self.qdelay_ms < 20.0
                && wan_t < 0.35
            {
                self.burst_ramp_until_us = now_us.wrapping_add(1_000_000);
            }
        }
        let recent_idle = self.idle_exit_us > 0
            && now_us.wrapping_sub(self.idle_exit_us) < 250_000
            && self.qdelay_ms <= 135.0;
        let owd_active = self.has_owd && now_us.wrapping_sub(self.last_owd_change_us) < 500_000;
        let sustained_qdelay = owd_active
            && self.qdelay_high_since_us > 0
            && now_us.wrapping_sub(self.qdelay_high_since_us) >= 1_000_000;
        let semi_idle = self.is_semi_idle_healthy() && !sustained_qdelay;
        let rate_mismatch = owd_active && !recent_idle && self.is_severe_mismatch();
        if self.bw_state != BwUsage::Overuse
            && !idle_alr
            && owd_active
            && ((!semi_idle && self.qdelay_ms > 95.0) || rate_mismatch)
        {
            self.bw_state = BwUsage::Overuse;
        }

        if self.bw_state == BwUsage::Overuse {
            self.bw_state = BwUsage::Normal;
            if idle_alr {
                self.last_rate_update_us = now_us;
                return;
            }
            let isolated_overuse =
                self.last_overuse_us == 0 || now_us.wrapping_sub(self.last_overuse_us) >= 1_000_000;
            self.last_overuse_us = now_us;
            if isolated_overuse && semi_idle {
                self.last_rate_update_us = now_us;
                return;
            }
            self.rate_state = RateState::Decrease;
            self.had_overuse = true;
            self.burst_ramp_until_us = 0;
            let mut ref_bps = if self.acked_bps > 0.0 {
                self.acked_bps
            } else {
                self.delay_target_bps as f64
            };
            let high_queue = !semi_idle && owd_active && self.qdelay_ms > 75.0;
            if rate_mismatch && self.fast_acked_bps > 0.0 && self.fast_acked_bps < ref_bps {
                ref_bps = self.fast_acked_bps;
            } else if high_queue && self.fast_acked_bps > 0.0 && self.fast_acked_bps < ref_bps {
                let floor_ref = 0.60 * ref_bps;
                ref_bps = if self.fast_acked_bps > floor_ref {
                    self.fast_acked_bps
                } else {
                    floor_ref
                };
            }
            let since_dec_us = if self.last_decrease_us > 0 {
                now_us.wrapping_sub(self.last_decrease_us)
            } else {
                1_000_000
            };
            let post_cut_feedback = !self.has_fb_max_send
                || self.last_decrease_us == 0
                || self.fb_max_send_us >= self.last_decrease_us;
            let urgent_cut = rate_mismatch
                && since_dec_us >= 120_000
                && 0.80 * ref_bps < 0.70 * (self.delay_target_bps as f64);
            if (since_dec_us >= 220_000 && post_cut_feedback)
                || since_dec_us >= 450_000
                || urgent_cut
            {
                let sustained_overuse = since_dec_us < 1_000_000;
                let app_limited = !rate_mismatch
                    && !high_queue
                    && self.sent_bps > 0.0
                    && self.sent_bps < 0.75 * (self.delay_target_bps as f64)
                    && (self.acked_bps <= 0.0 || self.acked_bps >= 0.50 * self.sent_bps)
                    && ((!sustained_overuse
                        && (self.qdelay_ms <= 75.0 || semi_idle)
                        && self.last_loss_rate < 0.06)
                        || (self.qdelay_ms <= 75.0
                            && self.last_loss_rate < 0.05
                            && self.acked_bps >= 0.70 * self.sent_bps));
                let mut candidate;
                if app_limited {
                    candidate = 0.80 * (self.delay_target_bps as f64);
                } else {
                    candidate = 0.80 * ref_bps;
                    if !rate_mismatch
                        && self.qdelay_ms <= 95.0
                        && self.last_loss_rate < 0.05
                        && (recent_idle
                            || (self.sent_bps > 0.0 && self.acked_bps < 0.35 * self.sent_bps))
                    {
                        let step_floor = 0.75 * (self.delay_target_bps as f64);
                        if candidate < step_floor {
                            candidate = step_floor;
                        }
                    }
                    if self.target_bps < self.delay_target_bps && !rate_mismatch {
                        let step_floor = 0.75 * (self.delay_target_bps as f64);
                        if candidate < step_floor {
                            candidate = step_floor;
                        }
                    }
                    if candidate > 0.80 * (self.delay_target_bps as f64) {
                        candidate = 0.80 * (self.delay_target_bps as f64);
                    }
                }
                self.delay_target_bps = clamp_u32(candidate, self.min_bps, self.max_bps);
                self.last_decrease_us = now_us;
                self.last_rate_update_us = now_us;
            }
        } else if self.bw_state == BwUsage::Underuse
            || (!idle_alr && owd_active && self.qdelay_ms > 75.0)
        {
            self.rate_state = RateState::Hold;
            self.last_rate_update_us = now_us;
        } else {
            // Normal.
            let hold_us: i64 = if self.qdelay_ms < 25.0 && self.last_loss_rate < 0.05 {
                250_000
            } else {
                400_000
            };
            if self.rate_state == RateState::Decrease
                && self.last_decrease_us > 0
                && now_us.wrapping_sub(self.last_decrease_us) < hold_us
            {
                self.last_rate_update_us = now_us;
                return;
            }
            if self.rate_state == RateState::Hold || self.rate_state == RateState::Decrease {
                self.rate_state = RateState::Increase;
            }
            let reset_us: i64 = if self.qdelay_ms < 15.0 && self.last_loss_rate < 0.02 {
                1_500_000
            } else {
                4_000_000
            };
            if self.had_overuse
                && self.last_decrease_us > 0
                && now_us > self.last_decrease_us.wrapping_add(reset_us)
                && self.last_loss_rate < 0.05
            {
                self.had_overuse = false;
            }
            if dt_sec >= 0.02 {
                let near_max_us: i64 = if self.qdelay_ms < 25.0 && self.last_loss_rate < 0.05 {
                    350_000
                } else {
                    750_000
                };
                let near_max = self.had_overuse
                    && self.last_decrease_us > 0
                    && now_us.wrapping_sub(self.last_decrease_us) < near_max_us;
                let mut next_bps;
                if near_max {
                    next_bps = (self.delay_target_bps as f64) + 60000.0 * dt_sec;
                } else {
                    let clean_growth = if self.delay_target_bps >= 10_000_000 {
                        1.50 - 0.15 * wan_t
                    } else {
                        1.50
                    };
                    let mut growth_per_sec = if !self.had_overuse {
                        clean_growth
                    } else if self.qdelay_ms < 15.0
                        && self.last_loss_rate < 0.05
                        && self.delay_target_bps < 3_000_000
                    {
                        2.0
                    } else if self.qdelay_ms < 20.0 && self.last_loss_rate < 0.05 {
                        1.65
                    } else {
                        1.45
                    };
                    if !self.had_overuse
                        && self.burst_ramp_until_us > now_us
                        && self.last_loss_rate == 0.0
                        && self.qdelay_ms < 20.0
                        && self.delay_target_bps < 16_000_000
                    {
                        growth_per_sec = 2.0;
                    }
                    let mult = growth_per_sec.powf(dt_sec);
                    next_bps = (self.delay_target_bps as f64) * mult + 120000.0 * dt_sec;
                }

                if self.acked_bps > 0.0 {
                    let mut clean_cap =
                        (4.0 - 2.25 * wan_t) * self.acked_bps + (2_000_000.0 - 1_000_000.0 * wan_t);
                    let mut low_rate_cap = 4.0 * self.acked_bps + 2_000_000.0;
                    if low_rate_cap > 12_000_000.0 {
                        low_rate_cap = 12_000_000.0;
                    }
                    if clean_cap < low_rate_cap {
                        clean_cap = low_rate_cap;
                    }
                    let app_cap = if !self.had_overuse && self.last_loss_rate < 0.05 {
                        clean_cap
                    } else if self.last_loss_rate < 0.06 {
                        let post_cap = 2.25 * self.acked_bps + 1_000_000.0;
                        if post_cap < clean_cap {
                            post_cap
                        } else {
                            clean_cap
                        }
                    } else {
                        1.50 * self.acked_bps + 500_000.0
                    };
                    if next_bps > app_cap {
                        next_bps = if app_cap > (self.delay_target_bps as f64) {
                            app_cap
                        } else {
                            self.delay_target_bps as f64
                        };
                    }
                }
                self.delay_target_bps = clamp_u32(next_bps, self.min_bps, self.max_bps);
                self.last_rate_update_us = now_us;
            }
        }
    }

    fn loss_controller_update(&mut self, now_us: i64, recv_cnt: u32, lost_cnt: u32) {
        if self.loss_win_start_us == 0 {
            self.loss_win_start_us = now_us;
        }
        self.loss_win_recv = self.loss_win_recv.wrapping_add(recv_cnt);
        self.loss_win_lost = self.loss_win_lost.wrapping_add(lost_cnt);

        let total = self.loss_win_recv.wrapping_add(self.loss_win_lost);
        let elapsed_us = now_us.wrapping_sub(self.loss_win_start_us);
        let ready = total >= 100
            || (total >= 20 && elapsed_us >= 250_000)
            || (total >= 20 && self.loss_win_lost >= 10)
            || elapsed_us >= 500_000;
        if !ready {
            return;
        }

        if total > 0 {
            let loss_rate = (self.loss_win_lost as f64) / (total as f64);
            let sparse_sample = total < 15 || self.loss_win_lost < 3;
            let is_idle_alr = self.is_idle_alr();
            if !sparse_sample || loss_rate < 0.02 {
                self.last_loss_rate = loss_rate;
            }
            if loss_rate > 0.10 && !sparse_sample && !is_idle_alr {
                let since_any_dec = if self.last_decrease_us > 0 {
                    now_us.wrapping_sub(self.last_decrease_us)
                } else {
                    1_000_000
                };
                if (self.last_loss_decrease_us == 0
                    || now_us.wrapping_sub(self.last_loss_decrease_us) >= 350_000)
                    && since_any_dec >= 250_000
                {
                    let mut factor = 1.0 - 0.5 * loss_rate;
                    if factor < 0.72 {
                        factor = 0.72;
                    }
                    let base = if self.qdelay_ms > 100.0
                        && self.acked_bps > 0.0
                        && self.acked_bps < (self.target_bps as f64)
                    {
                        self.acked_bps
                    } else {
                        self.target_bps as f64
                    };
                    self.loss_target_bps = clamp_u32(base * factor, self.min_bps, self.max_bps);
                    if self.loss_target_bps < self.delay_target_bps {
                        self.delay_target_bps = self.loss_target_bps;
                    }
                    self.had_overuse = true;
                    self.rate_state = RateState::Decrease;
                    self.last_decrease_us = now_us;
                    self.last_loss_decrease_us = now_us;
                }
            } else if loss_rate < 0.02 {
                self.loss_target_bps = self.max_bps;
            } else if loss_rate <= 0.08
                && self.loss_target_bps < self.max_bps
                && self.qdelay_ms < 85.0
            {
                let recovered = (self.loss_target_bps as f64) * 1.35 + 500_000.0;
                self.loss_target_bps = clamp_u32(recovered, self.min_bps, self.max_bps);
            }
        }

        self.loss_win_recv = 0;
        self.loss_win_lost = 0;
        self.loss_win_start_us = now_us;
    }

    /// Processes an RTCP TWCC feedback packet (PT 205, FMT 15) received at `now_us`.
    ///
    /// Returns `Ok(Some(target_bps))` when the encoder should be told the new target,
    /// `Ok(None)` when not, and an error (with no state change) on a malformed packet.
    pub fn on_twcc_feedback(&mut self, pkt: &[u8], now_us: i64) -> Result<Option<u32>, BweError> {
        let len = pkt.len();
        if len < 20 {
            return Err(BweError::TooShort);
        }
        let v = pkt[0] >> 6;
        let pad = (pkt[0] >> 5) & 1;
        let fmt = pkt[0] & 0x1F;
        let pt = pkt[1];
        if v != 2 || pt != 205 || fmt != 15 {
            return Err(BweError::NotTwcc);
        }

        let mut payload_end = len;
        if pad != 0 {
            let pad_len = pkt[len - 1];
            if pad_len == 0 || (pad_len as usize) > len - 20 {
                return Err(BweError::BadPadding);
            }
            payload_end = len - pad_len as usize;
        }

        let base_seq = rd_be16(pkt, 12);
        let pkt_count = rd_be16(pkt, 14);
        if pkt_count == 0 || pkt_count as u32 > PKT_RING {
            return Err(BweError::BadStatusCount);
        }

        // Validate every status chunk and the delta byte budget before touching any state.
        let mut statuses = [0u8; PKT_RING as usize];
        let mut decoded: u16 = 0;
        let mut off: usize = 20;
        let mut needed_delta_bytes: usize = 0;

        while decoded < pkt_count {
            if off + 2 > payload_end {
                return Err(BweError::Truncated);
            }
            let chunk = rd_be16(pkt, off);
            off += 2;

            if (chunk & 0x8000) == 0 {
                // Run-length chunk.
                let sym = ((chunk >> 13) & 0x03) as u8;
                let mut run = chunk & 0x1FFF;
                if run == 0 {
                    return Err(BweError::ZeroRun);
                }
                let rem = pkt_count - decoded;
                if run > rem {
                    run = rem;
                }
                for _ in 0..run {
                    statuses[decoded as usize] = sym;
                    decoded += 1;
                }
                if sym == 1 {
                    needed_delta_bytes += run as usize;
                } else if sym == 2 {
                    needed_delta_bytes += run as usize * 2;
                }
            } else if (chunk & 0x4000) == 0 {
                // Status vector chunk: 14 one-bit symbols.
                let mut bit: i32 = 13;
                while bit >= 0 && decoded < pkt_count {
                    let sym = ((chunk >> bit) & 1) as u8;
                    statuses[decoded as usize] = sym;
                    decoded += 1;
                    if sym == 1 {
                        needed_delta_bytes += 1;
                    }
                    bit -= 1;
                }
            } else {
                // Status vector chunk: 7 two-bit symbols.
                let mut shift: i32 = 12;
                while shift >= 0 && decoded < pkt_count {
                    let sym = ((chunk >> shift) & 0x03) as u8;
                    statuses[decoded as usize] = sym;
                    decoded += 1;
                    if sym == 1 {
                        needed_delta_bytes += 1;
                    } else if sym == 2 {
                        needed_delta_bytes += 2;
                    }
                    shift -= 2;
                }
            }
        }

        if needed_delta_bytes > payload_end - off {
            return Err(BweError::Truncated);
        }

        // Validation passed: commit the reference time and per-packet updates.
        let ref_24: u32 = ((pkt[16] as u32) << 16) | ((pkt[17] as u32) << 8) | (pkt[18] as u32);
        if !self.has_ref_time {
            self.has_ref_time = true;
            self.last_ref_time_24 = ref_24 as i32;
            self.ref_time_base_us = 0;
        } else {
            let diff_u = ref_24.wrapping_sub(self.last_ref_time_24 as u32) & 0xFF_FFFF;
            let diff_s = if diff_u & 0x80_0000 != 0 {
                (diff_u | 0xFF00_0000) as i32
            } else {
                diff_u as i32
            };
            self.ref_time_base_us = self
                .ref_time_base_us
                .wrapping_add((diff_s as i64).wrapping_mul(64000));
            self.last_ref_time_24 = ref_24 as i32;
        }

        // Decode receive deltas and feed the delay, ack and loss estimators.
        let mut recv_time_us = self.ref_time_base_us;
        let mut fb_last_owd_us: i64 = 0;
        let mut has_fb_owd = false;
        let mut fb_max_send_us: i64 = 0;
        let mut has_fb_max_send = false;
        let mut acked_bytes: u32 = 0;
        let mut recv_cnt: u32 = 0;
        let mut lost_cnt: u32 = 0;

        for i in 0..pkt_count {
            let st = statuses[i as usize];
            let mut pkt_recv_us: i64 = 0;
            if st == 1 {
                let d = pkt[off];
                off += 1;
                recv_time_us = recv_time_us.wrapping_add(d as i64 * 250);
                pkt_recv_us = recv_time_us;
            } else if st == 2 {
                let d = rd_be16(pkt, off) as i16;
                off += 2;
                recv_time_us = recv_time_us.wrapping_add(d as i64 * 250);
                pkt_recv_us = recv_time_us;
            }

            let seq = base_seq.wrapping_add(i);
            let idx = (seq as u32 & PKT_MASK) as usize;
            let sent = self.sent_ring[idx];
            if !sent.valid || sent.twcc_seq != seq {
                if sent.valid && self.has_sent_seq {
                    let age = self.last_sent_seq.wrapping_sub(seq);
                    let is_recent = (age as i16) >= 0 && (age as u32) < FB_WIN;
                    if is_recent && !self.fb_bitmap_test(seq) {
                        self.fb_bitmap_set(seq);
                        if st == 0 {
                            lost_cnt = lost_cnt.wrapping_add(1);
                        } else {
                            recv_cnt = recv_cnt.wrapping_add(1);
                        }
                    }
                }
                continue;
            }

            if st == 1 || st == 2 {
                if sent.reported != 2 {
                    self.sent_ring[idx].reported = 2;
                    self.fb_bitmap_set(seq);
                    acked_bytes = acked_bytes.wrapping_add(sent.size_bytes as u32);
                    recv_cnt = recv_cnt.wrapping_add(1);
                    let owd_us = pkt_recv_us.wrapping_sub(sent.send_time_us);
                    fb_last_owd_us = owd_us;
                    has_fb_owd = true;
                    if !has_fb_max_send || sent.send_time_us > fb_max_send_us {
                        fb_max_send_us = sent.send_time_us;
                        has_fb_max_send = true;
                    }
                    self.burst_add_packet(sent.send_time_us, pkt_recv_us);
                }
            } else if st == 3 {
                // Received without a delta: counted as received and acknowledged.
                if sent.reported != 2 {
                    self.sent_ring[idx].reported = 2;
                    self.fb_bitmap_set(seq);
                    acked_bytes = acked_bytes.wrapping_add(sent.size_bytes as u32);
                    recv_cnt = recv_cnt.wrapping_add(1);
                }
            } else if sent.reported == 0 {
                self.sent_ring[idx].reported = 1;
                self.fb_bitmap_set(seq);
                lost_cnt = lost_cnt.wrapping_add(1);
            }
        }

        if has_fb_owd {
            self.owd_update(now_us, fb_last_owd_us);
        }
        if has_fb_max_send {
            self.fb_max_send_us = fb_max_send_us;
            self.has_fb_max_send = true;
        }
        self.ack_estimator_update(now_us, acked_bytes);
        self.aimd_update(now_us);
        self.loss_controller_update(now_us, recv_cnt, lost_cnt);

        let mut combined = if self.delay_target_bps < self.loss_target_bps {
            self.delay_target_bps
        } else {
            self.loss_target_bps
        };
        let sustained_qdelay = self.has_owd
            && now_us.wrapping_sub(self.last_owd_change_us) < 500_000
            && self.qdelay_high_since_us > 0
            && now_us.wrapping_sub(self.qdelay_high_since_us) >= 1_000_000;
        if !self.is_idle_alr()
            && (!self.is_semi_idle_healthy() || sustained_qdelay)
            && self.had_overuse
            && now_us.wrapping_sub(self.last_owd_change_us) < 500_000
            && (self.qdelay_ms > 130.0 || self.is_severe_mismatch())
        {
            let drain_factor = if self.qdelay_ms > 150.0 { 0.35 } else { 0.55 };
            let mut drain_ref = if self.acked_bps > 0.0 {
                self.acked_bps
            } else {
                combined as f64
            };
            if self.fast_acked_bps > 0.0
                && self.fast_acked_bps < drain_ref
                && self.sent_bps >= 2_500_000.0
                && self.fast_acked_bps < 0.38 * self.sent_bps
            {
                drain_ref = self.fast_acked_bps;
            }
            let mut drain_bps = clamp_u32(drain_ref * drain_factor, self.min_bps, self.max_bps);
            let drain_floor = clamp_u32(
                0.55 * (self.delay_target_bps as f64),
                self.min_bps,
                self.max_bps,
            );
            if drain_bps < drain_floor {
                drain_bps = drain_floor;
            }
            if drain_bps < combined {
                combined = drain_bps;
            }
        }
        self.target_bps = clamp_u32(combined as f64, self.min_bps, self.max_bps);

        // Notify when the target moves by 5% or more, or every 200 ms while it differs.
        let prev = self.last_notified_bps;
        let diff = self.target_bps.abs_diff(prev);
        let significant = prev == 0 || diff.wrapping_mul(20) >= prev;
        let periodic = self.target_bps != prev
            && (self.last_notify_us == 0 || now_us.wrapping_sub(self.last_notify_us) >= 200_000);

        if significant || periodic {
            self.last_notified_bps = self.target_bps;
            self.last_notify_us = now_us;
            return Ok(Some(self.target_bps));
        }
        Ok(None)
    }
}
