//! Transport-wide-cc (TWCC) RTCP feedback parser and trendline delay-based bandwidth
//! estimator, with an acknowledged/sent bitrate estimator, a one-way queuing delay tracker,
//! an AIMD rate controller, a loss-based controller and a bandwidth prober.
//!
//! Sans-IO: every entry point takes the current time in microseconds as an argument.
#![deny(unsafe_op_in_unsafe_fn)]
#![forbid(unsafe_code)]
// Bounds are applied as separate comparisons, in a fixed order, so the results for NaN
// and signed-zero inputs are fully defined (`clamp` would panic or differ on them).
#![allow(clippy::manual_clamp, clippy::manual_range_contains)]

mod controller;
mod detector;
mod feedback;
mod meter;
mod probe;
mod queue;
mod send_log;

use core::fmt;

pub use detector::{DelayDetector, PacketGroup, SlopePoint};
pub use feedback::ReferenceClock;
pub use meter::{ByteSample, RateMeter};
pub use probe::{ProbeCluster, ProbeOutcome, ProbePhase, ProbeReason, Prober};
pub use queue::{PathDelay, QueueDelay};
pub use send_log::{SendLog, SentRecord};

/// Number of slots in the sent-packet ring (indexed by TWCC sequence number).
pub const LOG_SLOTS: u32 = 4096;
/// Mask applied to a TWCC sequence number to index the sent-packet ring.
pub const LOG_MASK: u32 = LOG_SLOTS - 1;
/// Number of sequence numbers covered by the "already reported" bitmap.
pub const COUNTED_SPAN: u32 = 16384;
/// Mask applied to a TWCC sequence number to index the "already reported" bitmap.
pub const COUNTED_MASK: u32 = COUNTED_SPAN - 1;
/// Number of points kept by the slope regression.
pub const SLOPE_POINTS: usize = 20;
/// Number of samples kept by the delivered and outgoing bitrate meters.
pub const RATE_SAMPLES: usize = 64;

const DEFAULT_FLOOR_BPS: u32 = 300_000;
const DEFAULT_CEILING_BPS: u32 = 25_000_000;
/// Window of the smoothed bitrate estimates.
const RATE_WINDOW_MICROS: i64 = 350_000;
/// Window of the quick delivered-bitrate estimate.
const FAST_RATE_WINDOW_MICROS: i64 = 120_000;
/// Sent bytes are pooled into buckets of this length before entering the outgoing meter.
const OUTGOING_BUCKET_MICROS: i64 = 20000;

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
pub enum RatePhase {
    /// Rate is allowed to grow.
    #[default]
    Increase = 0,
    /// Rate is held.
    Hold = 1,
    /// Rate was just cut.
    Decrease = 2,
}

/// Lower of the two controller rates.
pub(crate) fn lower_of(delay_based_bps: u32, loss_based_bps: u32) -> u32 {
    if delay_based_bps < loss_based_bps {
        delay_based_bps
    } else {
        loss_based_bps
    }
}

/// Bandwidth estimator state.
#[derive(Debug, Clone, PartialEq)]
pub struct Bwe {
    /// Lower bound of every rate, bits per second.
    pub floor_bps: u32,
    /// Upper bound of every rate, bits per second.
    pub ceiling_bps: u32,
    /// Rate of the delay-based controller, bits per second.
    pub delay_based_bps: u32,
    /// Rate of the loss-based controller, bits per second.
    pub loss_based_bps: u32,
    /// Combined rate handed to the encoder, bits per second.
    pub allowed_bps: u32,
    /// Last rate reported to the caller.
    pub announced_bps: u32,
    /// Time of the last report to the caller.
    pub announced_micros: i64,

    /// Sent packets awaiting feedback.
    pub log: SendLog,
    /// Reference time of the feedback stream.
    pub clock: ReferenceClock,
    /// Delay-gradient detector.
    pub detector: DelayDetector,

    /// Phase of the delay-based controller.
    pub phase: RatePhase,
    /// Time the delay-based controller last ran to completion.
    pub steered_micros: i64,
    /// Time of the last congestion signal.
    pub congested_micros: i64,
    /// Time of the last rate cut.
    pub cut_micros: i64,
    /// Highest send time acknowledged by the last feedback.
    pub newest_acked_send_micros: i64,
    /// `newest_acked_send_micros` is set.
    pub has_acked_send: bool,
    /// A congestion or loss cut happened recently.
    pub cut_recently: bool,
    /// Sender was application-limited at the last update.
    pub was_app_idle: bool,
    /// Time the sender left the application-limited state.
    pub idle_left_micros: i64,
    /// Fast ramp allowed until this time.
    pub fast_ramp_until_micros: i64,

    /// Bytes acknowledged per feedback report.
    pub delivered: RateMeter,
    /// Delivered bitrate over 350 ms (smoothed), bits per second.
    pub delivered_bps: f64,
    /// Delivered bitrate over 120 ms, bits per second.
    pub delivered_fast_bps: f64,

    /// One-way queuing delay tracker.
    pub queue: QueueDelay,

    /// Bytes sent, in 20 ms buckets.
    pub outgoing: RateMeter,
    /// Start of the current outgoing bucket.
    pub outgoing_bucket_micros: i64,
    /// Sent bitrate over 350 ms (smoothed), bits per second.
    pub outgoing_bps: f64,

    /// Loss accounting window.
    pub loss: LossWindow,
    /// Round-trip time tracker.
    pub path: PathDelay,

    /// Bandwidth prober.
    pub probe: Prober,
}

/// Packets accounted for since the loss controller last ran.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LossWindow {
    /// Packets received in the window.
    pub arrived: u32,
    /// Packets lost in the window.
    pub missing: u32,
    /// Start of the window.
    pub window_began_micros: i64,
    /// Time of the last loss-based cut.
    pub cut_micros: i64,
    /// Loss ratio of the last dense window.
    pub ratio: f64,
}

pub(crate) fn bounded_rate(v: f64, lo: u32, hi: u32) -> u32 {
    if v < lo as f64 {
        return lo;
    }
    if v > hi as f64 {
        return hi;
    }
    v as u32
}

impl Default for Bwe {
    fn default() -> Self {
        Bwe::new(0, 0)
    }
}

impl Bwe {
    /// Creates an estimator; a zero bound selects the default (300 kbps / 25 Mbps).
    pub fn new(floor_bps: u32, ceiling_bps: u32) -> Self {
        let floor_bps = if floor_bps > 0 {
            floor_bps
        } else {
            DEFAULT_FLOOR_BPS
        };
        let mut ceiling_bps = if ceiling_bps > 0 {
            ceiling_bps
        } else {
            DEFAULT_CEILING_BPS
        };
        if ceiling_bps < floor_bps {
            ceiling_bps = floor_bps;
        }
        let opening_bps = bounded_rate(4_000_000.0, floor_bps, ceiling_bps);
        Bwe {
            floor_bps,
            ceiling_bps,
            delay_based_bps: opening_bps,
            loss_based_bps: ceiling_bps,
            allowed_bps: opening_bps,
            announced_bps: opening_bps,
            announced_micros: 0,
            log: SendLog::default(),
            clock: ReferenceClock::default(),
            detector: DelayDetector::default(),
            phase: RatePhase::Increase,
            steered_micros: 0,
            congested_micros: 0,
            cut_micros: 0,
            newest_acked_send_micros: 0,
            has_acked_send: false,
            cut_recently: false,
            was_app_idle: false,
            idle_left_micros: 0,
            fast_ramp_until_micros: 0,
            delivered: RateMeter::default(),
            delivered_bps: 0.0,
            delivered_fast_bps: 0.0,
            queue: QueueDelay::default(),
            outgoing: RateMeter::default(),
            outgoing_bucket_micros: 0,
            outgoing_bps: 0.0,
            loss: LossWindow::default(),
            path: PathDelay::default(),
            probe: Prober::default(),
        }
    }

    /// Resets the estimator to its initial state, as `new` does (probing stays allowed or
    /// forbidden as it was).
    pub fn init(&mut self, floor_bps: u32, ceiling_bps: u32) {
        let probing = self.probe.enabled;
        *self = Bwe::new(floor_bps, ceiling_bps);
        self.probe.enabled = probing;
    }

    /// Changes the bitrate bounds (zero keeps a bound) and re-clamps every target.
    pub fn set_limits(&mut self, floor_bps: u32, ceiling_bps: u32) {
        if floor_bps > 0 {
            self.floor_bps = floor_bps;
        }
        if ceiling_bps > 0 {
            self.ceiling_bps = ceiling_bps;
        }
        if self.ceiling_bps < self.floor_bps {
            self.ceiling_bps = self.floor_bps;
        }
        self.delay_based_bps = bounded_rate(
            self.delay_based_bps as f64,
            self.floor_bps,
            self.ceiling_bps,
        );
        self.loss_based_bps =
            bounded_rate(self.loss_based_bps as f64, self.floor_bps, self.ceiling_bps);
        let combined = lower_of(self.delay_based_bps, self.loss_based_bps);
        self.allowed_bps = bounded_rate(combined as f64, self.floor_bps, self.ceiling_bps);
    }

    /// Feeds an RTT sample in ms; non-finite or non-positive samples are ignored.
    pub fn on_rtt(&mut self, round_trip_millis: f64, now_micros: i64) {
        self.path.observe(round_trip_millis, now_micros);
    }

    /// Raises the start rate on a short first RTT; returns the new target if it changed.
    pub fn on_initial_rtt(&mut self, round_trip_millis: f64) -> Option<u32> {
        if !round_trip_millis.is_finite() || round_trip_millis <= 0.0 {
            return None;
        }
        self.on_rtt(round_trip_millis, self.steered_micros);
        if round_trip_millis >= 20.0 {
            return None;
        }
        if self.cut_recently || self.detector.samples_seen != 0 {
            return None;
        }
        let opening_bps = if round_trip_millis < 15.0 {
            if self.ceiling_bps >= 30_000_000 {
                18_000_000.0
            } else {
                12_000_000.0
            }
        } else {
            10_000_000.0
        };
        let boosted_start = bounded_rate(opening_bps, self.floor_bps, self.ceiling_bps);
        if boosted_start <= self.delay_based_bps {
            return None;
        }
        self.delay_based_bps = boosted_start;
        let combined = lower_of(self.delay_based_bps, self.loss_based_bps);
        self.allowed_bps = bounded_rate(combined as f64, self.floor_bps, self.ceiling_bps);
        self.announced_bps = self.allowed_bps;
        Some(self.allowed_bps)
    }

    /// Records a sent packet carrying a TWCC sequence number.
    pub fn on_packet_sent(
        &mut self,
        seqno: u16,
        sent_micros: i64,
        wire_bytes: u16,
        is_repair: bool,
    ) {
        self.log.record(SentRecord {
            seqno,
            wire_bytes,
            valid: true,
            is_repair,
            is_padding: false,
            reported: 0,
            sent_micros,
        });
        self.note_outgoing(sent_micros, wire_bytes as u32);
        self.note_cluster_send(seqno, sent_micros, wire_bytes);
    }

    /// Adds sent bytes to the outgoing meter, pooling packets sent within 20 ms of the
    /// bucket start, and refreshes the outgoing bitrate when a new bucket opens.
    fn note_outgoing(&mut self, sent_micros: i64, sent_bytes: u32) {
        if sent_bytes == 0 {
            return;
        }
        if self.outgoing.filled > 0
            && sent_micros >= self.outgoing_bucket_micros
            && sent_micros.wrapping_sub(self.outgoing_bucket_micros) < OUTGOING_BUCKET_MICROS
        {
            let bucket = self.outgoing.newest_mut();
            bucket.bytes = bucket.bytes.wrapping_add(sent_bytes);
            bucket.at_micros = sent_micros;
            return;
        }
        self.outgoing.push(sent_micros, sent_bytes);
        self.outgoing_bucket_micros = sent_micros;
        self.outgoing_bps =
            self.outgoing
                .windowed_rate(sent_micros, RATE_WINDOW_MICROS, true, self.outgoing_bps);
    }

    /// Adds the bytes a feedback report acknowledged and refreshes both delivered bitrates.
    pub(crate) fn note_delivered(&mut self, now_micros: i64, delivered_bytes: u32) {
        if delivered_bytes == 0 {
            return;
        }
        self.delivered.push(now_micros, delivered_bytes);
        self.delivered_bps =
            self.delivered
                .windowed_rate(now_micros, RATE_WINDOW_MICROS, true, self.delivered_bps);
        self.delivered_fast_bps = self.delivered.windowed_rate(
            now_micros,
            FAST_RATE_WINDOW_MICROS,
            false,
            self.delivered_fast_bps,
        );
    }
}
