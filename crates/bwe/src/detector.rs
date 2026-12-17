//! Delay-gradient detector: packets are grouped by send time, the inter-group delay variation
//! is accumulated and smoothed, and the slope of a short linear regression is compared with an
//! adaptive threshold.

use crate::{BwUsage, SLOPE_POINTS};

/// Packets sent within this span form one group.
const GROUP_SPAN_MICROS: i64 = 5000;
/// A group also ends when its arrivals spread further than this.
const GROUP_ARRIVAL_SPAN_MICROS: i64 = 35000;
const SLOPE_GAIN: f64 = 4.0;
const DRIFT_SMOOTHING: f64 = 0.9;
const K_UP: f64 = 0.0087;
const K_DOWN: f64 = 0.00018;
const THRESHOLD_FLOOR_MILLIS: f64 = 6.0;
const THRESHOLD_CEILING_MILLIS: f64 = 600.0;
const ADAPT_STEP_CAP_MILLIS: f64 = 100.0;
/// Time the slope must stay above the threshold before congestion is signalled.
const OVER_HOLD_MILLIS: f64 = 85.0;

/// A group of packets sent within 5 ms, used for inter-arrival deltas.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PacketGroup {
    /// Group holds at least one packet.
    pub valid: bool,
    /// Send time of the first packet.
    pub first_sent_micros: i64,
    /// Send time of the latest packet.
    pub last_sent_micros: i64,
    /// Receive time of the first packet.
    pub first_arrival_micros: i64,
    /// Receive time of the latest packet.
    pub last_arrival_micros: i64,
}

impl PacketGroup {
    fn starting_with(sent_micros: i64, arrival_micros: i64) -> Self {
        PacketGroup {
            valid: true,
            first_sent_micros: sent_micros,
            last_sent_micros: sent_micros,
            first_arrival_micros: arrival_micros,
            last_arrival_micros: arrival_micros,
        }
    }
}

/// One point of the slope regression.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SlopePoint {
    /// Arrival time relative to the first arrival, in ms.
    pub arrival_millis: f64,
    /// Smoothed accumulated delay, in ms.
    pub delay_millis: f64,
}

/// State of the delay-gradient detector.
#[derive(Debug, Clone, PartialEq)]
pub struct DelayDetector {
    /// Previous completed group.
    pub closed: PacketGroup,
    /// Group being accumulated.
    pub open: PacketGroup,
    /// Accumulated inter-group delay variation, ms.
    pub drift_millis: f64,
    /// Exponentially smoothed accumulated delay, ms.
    pub smoothed_millis: f64,
    /// Arrival time of the first delta, ms.
    pub origin_millis: f64,
    /// `origin_millis` is set.
    pub has_origin: bool,
    /// Arrival time of the last delta, ms.
    pub last_arrival_millis: f64,
    /// Gain-scaled slope of the previous delta.
    pub prev_scaled_slope: f64,
    /// Adaptive threshold, ms.
    pub threshold_millis: f64,
    /// Time spent above the threshold, ms (-1 when not above it).
    pub over_millis: f64,
    /// Consecutive deltas above the threshold.
    pub over_count: i32,
    /// Number of deltas seen, capped at 1000.
    pub samples_seen: u32,
    /// Regression points (ring of `SLOPE_POINTS`).
    pub points: [SlopePoint; SLOPE_POINTS],
    /// Number of valid regression points.
    pub filled: usize,
    /// Next regression slot to write.
    pub cursor: usize,
    /// Current verdict.
    pub verdict: BwUsage,
}

impl Default for DelayDetector {
    fn default() -> Self {
        DelayDetector {
            closed: PacketGroup::default(),
            open: PacketGroup::default(),
            drift_millis: 0.0,
            smoothed_millis: 0.0,
            origin_millis: 0.0,
            has_origin: false,
            last_arrival_millis: 0.0,
            prev_scaled_slope: 0.0,
            threshold_millis: 12.5,
            over_millis: 0.0,
            over_count: 0,
            samples_seen: 0,
            points: [SlopePoint::default(); SLOPE_POINTS],
            filled: 0,
            cursor: 0,
            verdict: BwUsage::Normal,
        }
    }
}

impl DelayDetector {
    /// Least-squares slope of smoothed delay over arrival time; 0 with fewer than two points.
    fn fitted_slope(&self) -> f64 {
        if self.filled < 2 {
            return 0.0;
        }
        let mut x_total = 0.0;
        let mut y_total = 0.0;
        for p in &self.points[..self.filled] {
            x_total += p.arrival_millis;
            y_total += p.delay_millis;
        }
        let x_mean = x_total / (self.filled as f64);
        let y_mean = y_total / (self.filled as f64);
        let mut num = 0.0;
        let mut den = 0.0;
        for p in &self.points[..self.filled] {
            let dx = p.arrival_millis - x_mean;
            let dy = p.delay_millis - y_mean;
            num += dx * dy;
            den += dx * dx;
        }
        if den <= 1e-9 {
            return 0.0;
        }
        num / den
    }

    /// Adds one inter-group delta, refits the slope and updates the verdict and threshold.
    fn feed(&mut self, arrival_at_millis: f64, drift_step_millis: f64) {
        if !self.has_origin {
            self.has_origin = true;
            self.origin_millis = arrival_at_millis;
            self.last_arrival_millis = arrival_at_millis;
        }

        let mut gap_millis = arrival_at_millis - self.last_arrival_millis;
        if gap_millis < 0.0 {
            gap_millis = 0.0;
        }
        if gap_millis > 500.0 {
            gap_millis = 500.0;
        }
        self.last_arrival_millis = arrival_at_millis;

        self.samples_seen = self.samples_seen.wrapping_add(1);
        if self.samples_seen > 1000 {
            self.samples_seen = 1000;
        }

        self.drift_millis += drift_step_millis;
        self.smoothed_millis =
            DRIFT_SMOOTHING * self.smoothed_millis + (1.0 - DRIFT_SMOOTHING) * self.drift_millis;

        let offset_millis = arrival_at_millis - self.origin_millis;
        self.points[self.cursor].arrival_millis = offset_millis;
        self.points[self.cursor].delay_millis = self.smoothed_millis;
        self.cursor = (self.cursor + 1) % SLOPE_POINTS;
        if self.filled < SLOPE_POINTS {
            self.filled += 1;
        }

        let mut trend = 0.0;
        if self.filled >= 5 {
            trend = self.fitted_slope();
        }

        let sample_weight = if self.samples_seen < 60 {
            self.samples_seen as f64
        } else {
            60.0
        };
        let scaled_slope = sample_weight * trend * SLOPE_GAIN;

        if scaled_slope > self.threshold_millis {
            if self.over_millis < 0.0 {
                self.over_millis = gap_millis * 0.5;
            } else {
                self.over_millis += gap_millis;
            }
            self.over_count = self.over_count.wrapping_add(1);
            if self.over_millis > OVER_HOLD_MILLIS
                && self.over_count > 1
                && scaled_slope >= self.prev_scaled_slope
            {
                self.over_millis = 0.0;
                self.over_count = 0;
                self.verdict = BwUsage::Overuse;
            }
        } else if scaled_slope < -self.threshold_millis {
            self.over_millis = -1.0;
            self.over_count = 0;
            self.verdict = BwUsage::Underuse;
        } else {
            self.over_millis = -1.0;
            self.over_count = 0;
            self.verdict = BwUsage::Normal;
        }

        let slope_magnitude = scaled_slope.abs();
        if slope_magnitude <= self.threshold_millis + 15.0 {
            let adapt_millis = if gap_millis > ADAPT_STEP_CAP_MILLIS {
                ADAPT_STEP_CAP_MILLIS
            } else {
                gap_millis
            };
            if slope_magnitude < self.threshold_millis {
                self.threshold_millis -= K_DOWN * self.threshold_millis * adapt_millis;
            } else {
                self.threshold_millis +=
                    K_UP * (slope_magnitude - self.threshold_millis) * adapt_millis;
            }
            if self.threshold_millis < THRESHOLD_FLOOR_MILLIS {
                self.threshold_millis = THRESHOLD_FLOOR_MILLIS;
            }
            if self.threshold_millis > THRESHOLD_CEILING_MILLIS {
                self.threshold_millis = THRESHOLD_CEILING_MILLIS;
            }
        }

        self.prev_scaled_slope = scaled_slope;
    }

    /// Adds an acknowledged packet; when it starts a new group, the group just closed is
    /// compared with the one before it.
    pub(crate) fn add_packet(&mut self, sent_micros: i64, arrival_micros: i64) {
        if !self.open.valid {
            self.open = PacketGroup::starting_with(sent_micros, arrival_micros);
            return;
        }

        if sent_micros < self.open.first_sent_micros {
            // Reordered send timestamp; ignored for grouping.
            return;
        }

        if sent_micros.wrapping_sub(self.open.first_sent_micros) <= GROUP_SPAN_MICROS
            && arrival_micros.wrapping_sub(self.open.first_arrival_micros)
                <= GROUP_ARRIVAL_SPAN_MICROS
        {
            if sent_micros >= self.open.last_sent_micros {
                self.open.last_sent_micros = sent_micros;
                self.open.last_arrival_micros = arrival_micros;
            }
            return;
        }

        // Close the open group and compute its inter-arrival delta against the previous one.
        if self.closed.valid {
            let send_gap_millis = (self
                .open
                .last_sent_micros
                .wrapping_sub(self.closed.last_sent_micros)
                as f64)
                / 1000.0;
            let arrival_gap_millis = (self
                .open
                .last_arrival_micros
                .wrapping_sub(self.closed.last_arrival_micros)
                as f64)
                / 1000.0;
            if send_gap_millis >= 0.0
                && send_gap_millis < 1000.0
                && (send_gap_millis > 0.0 || arrival_gap_millis > 5.0)
                && arrival_gap_millis > -1000.0
                && arrival_gap_millis < 2000.0
            {
                let drift_step_millis = arrival_gap_millis - send_gap_millis;
                let arrival_at_millis = (self.open.last_arrival_micros as f64) / 1000.0;
                self.feed(arrival_at_millis, drift_step_millis);
            }
        }

        self.closed = self.open;
        self.open = PacketGroup::starting_with(sent_micros, arrival_micros);
    }
}
