//! Rate control: the delay-based controller (multiplicative cuts on congestion, exponential
//! growth otherwise) and the loss-based controller, plus the load predicates both consult.

use crate::{bounded_rate, BwUsage, Bwe, RatePhase};

/// Load conditions sampled once per feedback report.
#[derive(Clone, Copy)]
struct Load {
    /// The application sends far less than it may.
    app_idle: bool,
    /// The application resumed sending within the last 250 ms.
    fresh_from_idle: bool,
    /// The queuing delay figure is fresh.
    queue_tracked: bool,
    /// Sending little, with deliveries and loss looking healthy and no stuck queue.
    lightly_loaded: bool,
    /// Deliveries fall far behind what is sent while the queue is high.
    delivery_gap: bool,
}

impl Bwe {
    pub(crate) fn is_app_idle(&self) -> bool {
        self.outgoing_bps > 0.0
            && self.outgoing_bps < 500_000.0
            && self.outgoing_bps < 0.5 * (self.delay_based_bps as f64)
            && self.outgoing_bps < 0.5 * (self.allowed_bps as f64)
    }

    pub(crate) fn is_semi_idle_healthy(&self) -> bool {
        self.outgoing_bps > 0.0
            && self.outgoing_bps < 2_500_000.0
            && self.outgoing_bps < 0.20 * (self.delay_based_bps as f64)
            && self.delivered_bps >= 0.50 * self.outgoing_bps
            && self.loss.ratio < 0.02
    }

    pub(crate) fn is_severe_mismatch(&self) -> bool {
        self.queue.delay_millis > 75.0
            && self.delivered_fast_bps > 0.0
            && self.outgoing_bps >= 2_500_000.0
            && self.delivered_fast_bps < 0.55 * self.outgoing_bps
            && (self.delivered_bps <= 0.0 || self.delivered_bps < 0.72 * self.outgoing_bps)
    }

    fn wan_factor(&self) -> f64 {
        let round_trip_millis = if self.path.lowest_millis > 0.0 {
            self.path.lowest_millis
        } else {
            self.path.latest_millis
        };
        if round_trip_millis <= 20.0 {
            return 0.0;
        }
        if round_trip_millis >= 80.0 {
            return 1.0;
        }
        (round_trip_millis - 20.0) / 60.0
    }

    /// Runs the delay-based controller for one feedback report.
    pub(crate) fn steer_delay_rate(&mut self, now_micros: i64) {
        if self.steered_micros == 0 {
            self.steered_micros = now_micros;
        }
        let mut step_secs = (now_micros.wrapping_sub(self.steered_micros) as f64) / 1e6;
        if step_secs < 0.0 {
            step_secs = 0.0;
        }
        if step_secs > 1.0 {
            step_secs = 1.0;
        }
        let wan_weight = self.wan_factor();

        let app_idle = self.is_app_idle();
        if app_idle {
            self.was_app_idle = true;
            self.fast_ramp_until_micros = 0;
        } else if self.was_app_idle && self.outgoing_bps >= 0.40 * (self.delay_based_bps as f64) {
            self.was_app_idle = false;
            self.idle_left_micros = now_micros;
            if !self.cut_recently
                && self.loss.ratio == 0.0
                && self.queue.delay_millis < 20.0
                && wan_weight < 0.35
            {
                self.fast_ramp_until_micros = now_micros.wrapping_add(1_000_000);
            }
        }
        let fresh_from_idle = self.idle_left_micros > 0
            && now_micros.wrapping_sub(self.idle_left_micros) < 250_000
            && self.queue.delay_millis <= 135.0;
        let queue_tracked = self.queue.is_live(now_micros);
        let queue_stuck_high = queue_tracked && self.queue.high_for_a_second(now_micros);
        let lightly_loaded = self.is_semi_idle_healthy() && !queue_stuck_high;
        let delivery_gap = queue_tracked && !fresh_from_idle && self.is_severe_mismatch();
        if self.detector.verdict != BwUsage::Overuse
            && !app_idle
            && queue_tracked
            && ((!lightly_loaded && self.queue.delay_millis > 95.0) || delivery_gap)
        {
            self.detector.verdict = BwUsage::Overuse;
        }

        let load = Load {
            app_idle,
            fresh_from_idle,
            queue_tracked,
            lightly_loaded,
            delivery_gap,
        };
        if self.detector.verdict == BwUsage::Overuse {
            self.detector.verdict = BwUsage::Normal;
            if self.probe_shields_cut() {
                // The queue is the probe's own: hold instead of cutting.
                self.phase = RatePhase::Hold;
                self.steered_micros = now_micros;
            } else {
                self.back_off(now_micros, &load);
            }
        } else if self.detector.verdict == BwUsage::Underuse
            || (!app_idle && queue_tracked && self.queue.delay_millis > 75.0)
        {
            self.phase = RatePhase::Hold;
            self.steered_micros = now_micros;
        } else {
            self.grow(now_micros, step_secs, wan_weight);
        }
    }

    /// Reacts to a congestion signal: cuts the delay-based rate towards the delivered rate,
    /// unless the sender is idle, the signal is a lone one under light load, or a cut was made
    /// too recently to have shown its effect.
    fn back_off(&mut self, now_micros: i64, load: &Load) {
        let Load {
            app_idle,
            fresh_from_idle,
            queue_tracked,
            lightly_loaded,
            delivery_gap,
        } = *load;
        if app_idle {
            self.steered_micros = now_micros;
            return;
        }
        let isolated_signal = self.congested_micros == 0
            || now_micros.wrapping_sub(self.congested_micros) >= 1_000_000;
        self.congested_micros = now_micros;
        if isolated_signal && lightly_loaded {
            self.steered_micros = now_micros;
            return;
        }
        self.phase = RatePhase::Decrease;
        self.cut_recently = true;
        self.fast_ramp_until_micros = 0;
        let mut basis_bps = if self.delivered_bps > 0.0 {
            self.delivered_bps
        } else {
            self.delay_based_bps as f64
        };
        let queue_is_high = !lightly_loaded && queue_tracked && self.queue.delay_millis > 75.0;
        if delivery_gap && self.delivered_fast_bps > 0.0 && self.delivered_fast_bps < basis_bps {
            basis_bps = self.delivered_fast_bps;
        } else if queue_is_high
            && self.delivered_fast_bps > 0.0
            && self.delivered_fast_bps < basis_bps
        {
            let basis_floor = 0.60 * basis_bps;
            basis_bps = if self.delivered_fast_bps > basis_floor {
                self.delivered_fast_bps
            } else {
                basis_floor
            };
        }
        let since_cut_micros = if self.cut_micros > 0 {
            now_micros.wrapping_sub(self.cut_micros)
        } else {
            1_000_000
        };
        let feedback_after_cut = !self.has_acked_send
            || self.cut_micros == 0
            || self.newest_acked_send_micros >= self.cut_micros;
        let cut_now = delivery_gap
            && since_cut_micros >= 120_000
            && 0.80 * basis_bps < 0.70 * (self.delay_based_bps as f64);
        if (since_cut_micros >= 220_000 && feedback_after_cut)
            || since_cut_micros >= 450_000
            || cut_now
        {
            let repeated_signal = since_cut_micros < 1_000_000;
            let sender_limited = !delivery_gap
                && !queue_is_high
                && self.outgoing_bps > 0.0
                && self.outgoing_bps < 0.75 * (self.delay_based_bps as f64)
                && (self.delivered_bps <= 0.0 || self.delivered_bps >= 0.50 * self.outgoing_bps)
                && ((!repeated_signal
                    && (self.queue.delay_millis <= 75.0 || lightly_loaded)
                    && self.loss.ratio < 0.06)
                    || (self.queue.delay_millis <= 75.0
                        && self.loss.ratio < 0.05
                        && self.delivered_bps >= 0.70 * self.outgoing_bps));
            let mut candidate;
            if sender_limited {
                candidate = 0.80 * (self.delay_based_bps as f64);
            } else {
                candidate = 0.80 * basis_bps;
                if !delivery_gap
                    && self.queue.delay_millis <= 95.0
                    && self.loss.ratio < 0.05
                    && (fresh_from_idle
                        || (self.outgoing_bps > 0.0
                            && self.delivered_bps < 0.35 * self.outgoing_bps))
                {
                    let gentle_floor = 0.75 * (self.delay_based_bps as f64);
                    if candidate < gentle_floor {
                        candidate = gentle_floor;
                    }
                }
                if self.allowed_bps < self.delay_based_bps && !delivery_gap {
                    let gentle_floor = 0.75 * (self.delay_based_bps as f64);
                    if candidate < gentle_floor {
                        candidate = gentle_floor;
                    }
                }
                if candidate > 0.80 * (self.delay_based_bps as f64) {
                    candidate = 0.80 * (self.delay_based_bps as f64);
                }
            }
            self.delay_based_bps = bounded_rate(candidate, self.floor_bps, self.ceiling_bps);
            self.cut_micros = now_micros;
            self.steered_micros = now_micros;
        }
    }

    /// Raises the delay-based rate while the path looks clear: holds briefly after a cut,
    /// then grows exponentially, capped by a multiple of the delivered rate.
    fn grow(&mut self, now_micros: i64, step_secs: f64, wan_weight: f64) {
        let hold_micros: i64 = if self.queue.delay_millis < 25.0 && self.loss.ratio < 0.05 {
            250_000
        } else {
            400_000
        };
        if self.phase == RatePhase::Decrease
            && self.cut_micros > 0
            && now_micros.wrapping_sub(self.cut_micros) < hold_micros
        {
            self.steered_micros = now_micros;
            return;
        }
        if self.phase == RatePhase::Hold || self.phase == RatePhase::Decrease {
            self.phase = RatePhase::Increase;
        }
        let reset_micros: i64 = if self.queue.delay_millis < 15.0 && self.loss.ratio < 0.02 {
            1_500_000
        } else {
            4_000_000
        };
        if self.cut_recently
            && self.cut_micros > 0
            && now_micros > self.cut_micros.wrapping_add(reset_micros)
            && self.loss.ratio < 0.05
        {
            self.cut_recently = false;
        }
        if step_secs >= 0.02 {
            let just_cut_micros: i64 = if self.queue.delay_millis < 25.0 && self.loss.ratio < 0.05 {
                350_000
            } else {
                750_000
            };
            let just_cut = self.cut_recently
                && self.cut_micros > 0
                && now_micros.wrapping_sub(self.cut_micros) < just_cut_micros;
            let mut raised_bps;
            if just_cut {
                raised_bps = (self.delay_based_bps as f64) + 60000.0 * step_secs;
            } else {
                let healthy_growth = if self.delay_based_bps >= 10_000_000 {
                    1.50 - 0.15 * wan_weight
                } else {
                    1.50
                };
                let mut growth_per_second = if !self.cut_recently {
                    healthy_growth
                } else if self.queue.delay_millis < 15.0
                    && self.loss.ratio < 0.05
                    && self.delay_based_bps < 3_000_000
                {
                    2.0
                } else if self.queue.delay_millis < 20.0 && self.loss.ratio < 0.05 {
                    1.65
                } else {
                    1.45
                };
                if !self.cut_recently
                    && self.fast_ramp_until_micros > now_micros
                    && self.loss.ratio == 0.0
                    && self.queue.delay_millis < 20.0
                    && self.delay_based_bps < 16_000_000
                {
                    growth_per_second = 2.0;
                }
                let mult = growth_per_second.powf(step_secs);
                raised_bps = (self.delay_based_bps as f64) * mult + 120000.0 * step_secs;
            }

            if self.delivered_bps > 0.0 {
                let mut healthy_cap = (4.0 - 2.25 * wan_weight) * self.delivered_bps
                    + (2_000_000.0 - 1_000_000.0 * wan_weight);
                let mut slow_link_cap = 4.0 * self.delivered_bps + 2_000_000.0;
                if slow_link_cap > 12_000_000.0 {
                    slow_link_cap = 12_000_000.0;
                }
                if healthy_cap < slow_link_cap {
                    healthy_cap = slow_link_cap;
                }
                let growth_cap = if !self.cut_recently && self.loss.ratio < 0.05 {
                    healthy_cap
                } else if self.loss.ratio < 0.06 {
                    let recovering_cap = 2.25 * self.delivered_bps + 1_000_000.0;
                    if recovering_cap < healthy_cap {
                        recovering_cap
                    } else {
                        healthy_cap
                    }
                } else {
                    1.50 * self.delivered_bps + 500_000.0
                };
                if raised_bps > growth_cap {
                    raised_bps = if growth_cap > (self.delay_based_bps as f64) {
                        growth_cap
                    } else {
                        self.delay_based_bps as f64
                    };
                }
            }
            self.delay_based_bps = bounded_rate(raised_bps, self.floor_bps, self.ceiling_bps);
            self.steered_micros = now_micros;
        }
    }

    /// Runs the loss-based controller with the packets a feedback report newly accounted for.
    pub(crate) fn steer_loss_rate(&mut self, now_micros: i64, arrived: u32, missing: u32) {
        if self.loss.window_began_micros == 0 {
            self.loss.window_began_micros = now_micros;
        }
        self.loss.arrived = self.loss.arrived.wrapping_add(arrived);
        self.loss.missing = self.loss.missing.wrapping_add(missing);

        let total = self.loss.arrived.wrapping_add(self.loss.missing);
        let elapsed_micros = now_micros.wrapping_sub(self.loss.window_began_micros);
        let ready = total >= 100
            || (total >= 20 && elapsed_micros >= 250_000)
            || (total >= 20 && self.loss.missing >= 10)
            || elapsed_micros >= 500_000;
        if !ready {
            return;
        }

        if total > 0 {
            let loss_ratio = (self.loss.missing as f64) / (total as f64);
            let too_few = total < 15 || self.loss.missing < 3;
            let is_app_idle = self.is_app_idle();
            if !too_few || loss_ratio < 0.02 {
                self.loss.ratio = loss_ratio;
            }
            if loss_ratio > 0.10 && !too_few && !is_app_idle {
                let since_any_cut = if self.cut_micros > 0 {
                    now_micros.wrapping_sub(self.cut_micros)
                } else {
                    1_000_000
                };
                if (self.loss.cut_micros == 0
                    || now_micros.wrapping_sub(self.loss.cut_micros) >= 350_000)
                    && since_any_cut >= 250_000
                {
                    let mut factor = 1.0 - 0.5 * loss_ratio;
                    if factor < 0.72 {
                        factor = 0.72;
                    }
                    let base = if self.queue.delay_millis > 100.0
                        && self.delivered_bps > 0.0
                        && self.delivered_bps < (self.allowed_bps as f64)
                    {
                        self.delivered_bps
                    } else {
                        self.allowed_bps as f64
                    };
                    self.loss_based_bps =
                        bounded_rate(base * factor, self.floor_bps, self.ceiling_bps);
                    if self.loss_based_bps < self.delay_based_bps {
                        self.delay_based_bps = self.loss_based_bps;
                    }
                    self.cut_recently = true;
                    self.phase = RatePhase::Decrease;
                    self.cut_micros = now_micros;
                    self.loss.cut_micros = now_micros;
                }
            } else if loss_ratio < 0.02 {
                self.loss_based_bps = self.ceiling_bps;
            } else if loss_ratio <= 0.08
                && self.loss_based_bps < self.ceiling_bps
                && self.queue.delay_millis < 85.0
            {
                let recovered = (self.loss_based_bps as f64) * 1.35 + 500_000.0;
                self.loss_based_bps = bounded_rate(recovered, self.floor_bps, self.ceiling_bps);
            }
        }

        self.loss.arrived = 0;
        self.loss.missing = 0;
        self.loss.window_began_micros = now_micros;
    }
}
