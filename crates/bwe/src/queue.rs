//! Slow-moving path measurements: the relative queuing delay derived from one-way transit
//! times, and the windowed minimum round-trip time.

/// Length of one transit-time minimum window.
const TRANSIT_WINDOW_MICROS: i64 = 10_000_000;

/// One-way queuing delay tracker.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct QueueDelay {
    /// Tracking started.
    pub tracking: bool,
    /// Minimum transit time in the current window, us.
    pub low_now_micros: i64,
    /// Minimum transit time in the previous window, us.
    pub low_before_micros: i64,
    /// Start of the current window.
    pub window_began_micros: i64,
    /// Transit-time anchor for route-change detection, us.
    pub anchor_micros: i64,
    /// Time the transit time last moved by 3 ms or more.
    pub shifted_micros: i64,
    /// Time the queuing delay first exceeded 95 ms (0 if not high).
    pub high_since_micros: i64,
    /// Relative queuing delay, ms.
    pub delay_millis: f64,
}

impl QueueDelay {
    /// Feeds the transit time of the last packet acknowledged by a feedback report.
    pub(crate) fn track(&mut self, now_micros: i64, transit_micros: i64) {
        if !self.tracking {
            self.tracking = true;
            self.low_now_micros = transit_micros;
            self.low_before_micros = transit_micros;
            self.anchor_micros = transit_micros;
            self.window_began_micros = now_micros;
            self.shifted_micros = now_micros;
            self.delay_millis = 0.0;
            return;
        }
        if now_micros.wrapping_sub(self.window_began_micros) >= TRANSIT_WINDOW_MICROS {
            self.low_before_micros = self.low_now_micros;
            self.low_now_micros = transit_micros;
            self.window_began_micros = now_micros;
        } else if transit_micros < self.low_now_micros {
            self.low_now_micros = transit_micros;
        }
        let base_micros = if self.low_now_micros < self.low_before_micros {
            self.low_now_micros
        } else {
            self.low_before_micros
        };
        let mut queue_millis = (transit_micros.wrapping_sub(base_micros) as f64) / 1000.0;
        if queue_millis < 0.0 {
            queue_millis = 0.0;
        }
        let mut anchor_shift = transit_micros.wrapping_sub(self.anchor_micros);
        if anchor_shift < 0 {
            anchor_shift = anchor_shift.wrapping_neg();
        }
        if anchor_shift >= 3000 {
            self.anchor_micros = transit_micros;
            self.shifted_micros = now_micros;
        } else if queue_millis > 50.0 && now_micros.wrapping_sub(self.shifted_micros) >= 600_000 {
            self.low_now_micros = transit_micros;
            self.low_before_micros = transit_micros;
            self.anchor_micros = transit_micros;
            self.window_began_micros = now_micros;
            self.high_since_micros = 0;
            queue_millis = 0.0;
        }
        if queue_millis > 95.0 {
            if self.high_since_micros == 0 {
                self.high_since_micros = now_micros;
            }
        } else if queue_millis <= 75.0 {
            self.high_since_micros = 0;
        }
        self.delay_millis = queue_millis;
    }

    /// True while transit times keep moving, i.e. the delay figure is fresh.
    pub(crate) fn is_live(&self, now_micros: i64) -> bool {
        self.tracking && now_micros.wrapping_sub(self.shifted_micros) < 500_000
    }

    /// True when the delay has been above 95 ms for a second or longer.
    pub(crate) fn high_for_a_second(&self, now_micros: i64) -> bool {
        self.high_since_micros > 0 && now_micros.wrapping_sub(self.high_since_micros) >= 1_000_000
    }
}

/// Round-trip time samples and their windowed minimum.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PathDelay {
    /// Latest sample, ms (0 if unmeasured).
    pub latest_millis: f64,
    /// Windowed minimum, ms (0 if unmeasured).
    pub lowest_millis: f64,
    /// Minimum in the current window, ms.
    pub low_now_millis: f64,
    /// Minimum in the previous window, ms.
    pub low_before_millis: f64,
    /// Start of the current window.
    pub window_began_micros: i64,
}

impl PathDelay {
    /// Feeds a sample in ms; non-finite or non-positive samples are ignored.
    pub(crate) fn observe(&mut self, round_trip_millis: f64, now_micros: i64) {
        if !round_trip_millis.is_finite() || round_trip_millis <= 0.0 {
            return;
        }
        self.latest_millis = round_trip_millis;
        if self.low_now_millis <= 0.0 {
            self.low_now_millis = round_trip_millis;
            self.low_before_millis = round_trip_millis;
            self.window_began_micros = now_micros;
        } else if now_micros > 0 && self.window_began_micros == 0 {
            self.window_began_micros = now_micros;
            if round_trip_millis < self.low_now_millis {
                self.low_now_millis = round_trip_millis;
            }
        } else if now_micros > self.window_began_micros
            && now_micros.wrapping_sub(self.window_began_micros) >= 5_000_000
        {
            if now_micros.wrapping_sub(self.window_began_micros) >= 10_000_000 {
                self.low_before_millis = round_trip_millis;
            } else {
                self.low_before_millis = self.low_now_millis;
            }
            self.low_now_millis = round_trip_millis;
            self.window_began_micros = now_micros;
        } else if round_trip_millis < self.low_now_millis {
            self.low_now_millis = round_trip_millis;
        }
        self.lowest_millis =
            if self.low_before_millis > 0.0 && self.low_before_millis < self.low_now_millis {
                self.low_before_millis
            } else {
                self.low_now_millis
            };
    }
}
