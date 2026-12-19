//! Forward error correction policy, free of I/O: the protection controller (how many FEC
//! packets per media packet, from the estimator's loss figures), the window planner (which
//! media packets each burst of FEC packets protects) and the overhead meter (the share of
//! video bytes that is FEC, which the encoder target must leave room for).

use polter_rtp::ULPFEC_MAX_MEDIA;

/// Smoothed loss at or above which protection switches on.
const LOSS_ON: f64 = 0.01;
/// Smoothed loss below which protection switches off again.
const LOSS_OFF: f64 = 0.005;
/// Round-trip time (ms) from which protection may switch on; below it NACK repairs a loss
/// sooner than waiting for the FEC of a later frame would.
const RTT_ON_MILLIS: f64 = 30.0;
/// Round-trip time (ms) below which protection switches off again.
const RTT_OFF_MILLIS: f64 = 20.0;
/// Protection switches on only with the estimate this far above the floor...
const FLOOR_ON_FACTOR: f64 = 1.5;
/// ...and off again at or below this far above it: at the floor FEC would starve the picture.
const FLOOR_OFF_FACTOR: f64 = 1.2;
/// Time constant of the loss smoothing (us).
const LOSS_TIME_CONSTANT_MICROS: f64 = 1_000_000.0;
/// FEC packets per media packet for each unit of loss.
const LOSS_GAIN: f64 = 2.0;
/// Lowest delta-frame protection while switched on.
const DELTA_MIN: f64 = 0.05;
/// Highest delta-frame protection.
const DELTA_MAX: f64 = 0.35;
/// Key frames get this much more protection than delta frames...
const KEY_GAIN: f64 = 1.5;
/// ...at least this much...
const KEY_MIN: f64 = 0.15;
/// ...and at most this much.
const KEY_MAX: f64 = 0.5;
/// Rates are rounded up to this step, so small loss changes do not churn the plan.
const RATE_STEP: f64 = 0.05;
/// Most frames one FEC window spans before its FEC packets go out.
pub(crate) const MAX_WINDOW_FRAMES: usize = 3;

/// FEC packets per media packet for delta and key frames; 0 means no protection.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct Protection {
    /// Rate for windows of delta frames.
    pub(crate) delta: f64,
    /// Rate for windows holding a key frame.
    pub(crate) key: f64,
}

impl Protection {
    /// No protection.
    pub(crate) const OFF: Protection = Protection {
        delta: 0.0,
        key: 0.0,
    };

    /// True when no FEC is sent.
    pub(crate) fn is_off(&self) -> bool {
        self.delta <= 0.0 && self.key <= 0.0
    }

    /// Packs both rates in permille into one word (delta high, key low).
    pub(crate) fn pack(&self) -> u32 {
        let permille = |r: f64| (r.clamp(0.0, 1.0) * 1000.0).round() as u32;
        (permille(self.delta) << 16) | permille(self.key)
    }

    /// Inverse of `pack`.
    pub(crate) fn unpack(word: u32) -> Protection {
        Protection {
            delta: f64::from(word >> 16) / 1000.0,
            key: f64::from(word & 0xFFFF) / 1000.0,
        }
    }
}

/// Chooses the protection from the estimator's loss ratio, the round-trip time and the
/// bandwidth estimate, with hysteresis on every switch.
#[derive(Debug, Clone, Default)]
pub(crate) struct ProtectionController {
    /// Exponentially smoothed loss ratio.
    pub(crate) smoothed_loss: f64,
    sampled_micros: i64,
    /// Protection is switched on.
    pub(crate) active: bool,
}

fn round_up_to_step(rate: f64) -> f64 {
    (rate / RATE_STEP - 1e-9).ceil() * RATE_STEP
}

impl ProtectionController {
    /// Takes the latest loss ratio of the estimator (`loss_ratio`, 0..=1), the round-trip
    /// time (`rtt_millis`, 0 while unknown), the current estimate and its floor; returns the
    /// protection to apply.
    pub(crate) fn update(
        &mut self,
        loss_ratio: f64,
        rtt_millis: f64,
        allowed_bps: u32,
        floor_bps: u32,
        now_micros: i64,
    ) -> Protection {
        let loss = if loss_ratio.is_finite() {
            loss_ratio.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if self.sampled_micros == 0 {
            self.smoothed_loss = loss;
        } else {
            let elapsed = now_micros
                .saturating_sub(self.sampled_micros)
                .clamp(0, 5_000_000);
            let alpha = 1.0 - (-(elapsed as f64) / LOSS_TIME_CONSTANT_MICROS).exp();
            self.smoothed_loss += alpha * (loss - self.smoothed_loss);
        }
        self.sampled_micros = now_micros.max(1);

        let rtt = if rtt_millis.is_finite() {
            rtt_millis
        } else {
            0.0
        };
        let estimate = f64::from(allowed_bps);
        let floor = f64::from(floor_bps);
        if self.active {
            if self.smoothed_loss < LOSS_OFF
                || rtt < RTT_OFF_MILLIS
                || estimate <= floor * FLOOR_OFF_FACTOR
            {
                self.active = false;
            }
        } else if self.smoothed_loss >= LOSS_ON
            && rtt >= RTT_ON_MILLIS
            && estimate > floor * FLOOR_ON_FACTOR
        {
            self.active = true;
        }
        if !self.active {
            return Protection::OFF;
        }
        let delta = round_up_to_step((LOSS_GAIN * self.smoothed_loss).clamp(DELTA_MIN, DELTA_MAX));
        let key = round_up_to_step((delta * KEY_GAIN).clamp(KEY_MIN, KEY_MAX));
        Protection { delta, key }
    }
}

/// A run of consecutive media packets closed for protection, followed by `fec_count` FEC
/// packets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FecWindow {
    /// Sequence number of the first media packet (the ULPFEC sequence number base).
    pub(crate) seq_base: u16,
    /// Media packets in the window (1..=48).
    pub(crate) media_count: usize,
    /// FEC packets protecting them (1..=media_count).
    pub(crate) fec_count: usize,
}

/// Gathers the packets of consecutive frames into FEC windows: a window closes with a key
/// frame, once it has earned at least one FEC packet, after `MAX_WINDOW_FRAMES` frames or
/// before it would pass 48 packets. A frame larger than 48 packets is split in even chunks.
#[derive(Debug, Clone, Default)]
pub(crate) struct FecPlanner {
    seq_base: u16,
    media_count: usize,
    frames: usize,
    holds_key: bool,
}

fn fec_count_for(media_count: usize, rate: f64) -> usize {
    ((media_count as f64 * rate).round() as usize).clamp(1, media_count)
}

impl FecPlanner {
    /// Forgets the open window (its packets go unprotected).
    pub(crate) fn reset(&mut self) {
        self.media_count = 0;
        self.frames = 0;
        self.holds_key = false;
    }

    fn close(&mut self, protection: Protection, out: &mut Vec<FecWindow>) {
        if self.media_count > 0 {
            let rate = if self.holds_key {
                protection.key
            } else {
                protection.delta
            };
            out.push(FecWindow {
                seq_base: self.seq_base,
                media_count: self.media_count,
                fec_count: fec_count_for(self.media_count, rate),
            });
        }
        self.reset();
    }

    /// Adds a frame packetized as `packets` packets from `first_seq` on; appends to `out`
    /// every window that closed, in order. With protection off nothing is planned.
    pub(crate) fn add_frame(
        &mut self,
        first_seq: u16,
        packets: usize,
        is_key: bool,
        protection: Protection,
        out: &mut Vec<FecWindow>,
    ) {
        if protection.is_off() {
            self.reset();
            return;
        }
        if packets == 0 {
            return;
        }
        let contiguous = first_seq == self.seq_base.wrapping_add(self.media_count as u16);
        if self.media_count > 0 && (!contiguous || self.media_count + packets > ULPFEC_MAX_MEDIA) {
            self.close(protection, out);
        }
        if packets > ULPFEC_MAX_MEDIA {
            let chunks = packets.div_ceil(ULPFEC_MAX_MEDIA);
            let mut seq = first_seq;
            for c in 0..chunks {
                let size = packets / chunks + usize::from(c < packets % chunks);
                self.seq_base = seq;
                self.media_count = size;
                self.holds_key = is_key;
                self.frames = 1;
                self.close(protection, out);
                seq = seq.wrapping_add(size as u16);
            }
            return;
        }
        if self.media_count == 0 {
            self.seq_base = first_seq;
        }
        self.media_count += packets;
        self.frames += 1;
        self.holds_key |= is_key;
        let rate = if self.holds_key {
            protection.key
        } else {
            protection.delta
        };
        if self.holds_key
            || self.media_count as f64 * rate >= 1.0
            || self.frames >= MAX_WINDOW_FRAMES
        {
            self.close(protection, out);
        }
    }
}

/// Share of the video bytes on the wire that is FEC, measured over periods of at least
/// half a second and smoothed.
#[derive(Debug, Clone, Default)]
pub(crate) struct OverheadMeter {
    media_bytes: u64,
    fec_bytes: u64,
    period_began_micros: i64,
    /// Smoothed FEC share of the video bytes (0..1).
    pub(crate) share: f64,
}

/// Shortest measuring period (us).
const OVERHEAD_PERIOD_MICROS: i64 = 500_000;

impl OverheadMeter {
    /// Counts a sent video packet.
    pub(crate) fn on_sent(&mut self, wire_bytes: usize, is_fec: bool) {
        if is_fec {
            self.fec_bytes += wire_bytes as u64;
        } else {
            self.media_bytes += wire_bytes as u64;
        }
    }

    /// Closes the period once it is long enough and returns the smoothed share. With
    /// protection off and no FEC sent in the period the share drops to 0 at once.
    pub(crate) fn refresh(&mut self, now_micros: i64, protection_off: bool) -> f64 {
        if self.period_began_micros == 0 {
            self.period_began_micros = now_micros.max(1);
            return self.share;
        }
        if now_micros.saturating_sub(self.period_began_micros) < OVERHEAD_PERIOD_MICROS {
            return self.share;
        }
        let total = self.media_bytes + self.fec_bytes;
        if protection_off && self.fec_bytes == 0 {
            self.share = 0.0;
        } else if total > 0 {
            let measured = self.fec_bytes as f64 / total as f64;
            self.share = if self.share == 0.0 {
                measured
            } else {
                0.5 * self.share + 0.5 * measured
            };
        }
        self.media_bytes = 0;
        self.fec_bytes = 0;
        self.period_began_micros = now_micros.max(1);
        self.share
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLOOR: u32 = 300_000;

    fn settle(c: &mut ProtectionController, loss: f64, rtt: f64, bps: u32) -> Protection {
        let mut p = Protection::OFF;
        for i in 1..=100 {
            p = c.update(loss, rtt, bps, FLOOR, i * 100_000 + 1_000_000_000);
        }
        p
    }

    #[test]
    fn no_fec_below_one_percent_loss() {
        let mut c = ProtectionController::default();
        assert!(settle(&mut c, 0.0, 80.0, 5_000_000).is_off());
        assert!(settle(&mut c, 0.009, 80.0, 5_000_000).is_off());
        assert!(!c.active);
    }

    #[test]
    fn rate_follows_twice_the_loss_and_caps() {
        let mut c = ProtectionController::default();
        let p = settle(&mut c, 0.02, 80.0, 5_000_000);
        assert!(c.active);
        assert!((p.delta - 0.05).abs() < 1e-9, "{p:?}");
        assert!((p.key - 0.15).abs() < 1e-9, "{p:?}");
        let p = settle(&mut c, 0.05, 80.0, 5_000_000);
        assert!((p.delta - 0.10).abs() < 1e-9, "{p:?}");
        assert!((p.key - 0.15).abs() < 1e-9, "{p:?}");
        let p = settle(&mut c, 0.10, 80.0, 5_000_000);
        assert!((p.delta - 0.20).abs() < 1e-9, "{p:?}");
        assert!((p.key - 0.30).abs() < 1e-9, "{p:?}");
        let p = settle(&mut c, 0.60, 80.0, 5_000_000);
        assert!((p.delta - 0.35).abs() < 1e-9, "{p:?}");
        assert!(
            (p.key - 0.55).abs() < 1e-9 || (p.key - 0.5).abs() < 1e-9,
            "{p:?}"
        );
        assert!(p.key <= 0.55 && p.key > p.delta);
    }

    #[test]
    fn key_frames_get_more_than_delta_frames() {
        let mut c = ProtectionController::default();
        for loss in [0.01, 0.03, 0.07, 0.12, 0.2] {
            let p = settle(&mut c, loss, 100.0, 8_000_000);
            assert!(p.key > p.delta, "{loss}: {p:?}");
        }
    }

    #[test]
    fn hysteresis_on_loss() {
        let mut c = ProtectionController::default();
        assert!(!settle(&mut c, 0.015, 80.0, 5_000_000).is_off());
        // Between the off and on thresholds protection stays as it was.
        assert!(!settle(&mut c, 0.007, 80.0, 5_000_000).is_off());
        assert!(settle(&mut c, 0.002, 80.0, 5_000_000).is_off());
        assert!(settle(&mut c, 0.007, 80.0, 5_000_000).is_off());
    }

    #[test]
    fn smoothing_ignores_a_single_lossy_window() {
        let mut c = ProtectionController::default();
        settle(&mut c, 0.0, 80.0, 5_000_000);
        let base = 1_000_000_000 + 101 * 100_000;
        assert!(c.update(0.2, 80.0, 5_000_000, FLOOR, base).is_off() || c.smoothed_loss < 0.03);
        assert!(c.smoothed_loss < 0.03, "{}", c.smoothed_loss);
    }

    #[test]
    fn low_rtt_prefers_nack() {
        let mut c = ProtectionController::default();
        assert!(settle(&mut c, 0.05, 10.0, 5_000_000).is_off());
        assert!(settle(&mut c, 0.05, 0.0, 5_000_000).is_off(), "unknown RTT");
        assert!(!settle(&mut c, 0.05, 40.0, 5_000_000).is_off());
        // Hysteresis: 25 ms keeps it on, 15 ms turns it off.
        assert!(!settle(&mut c, 0.05, 25.0, 5_000_000).is_off());
        assert!(settle(&mut c, 0.05, 15.0, 5_000_000).is_off());
        assert!(settle(&mut c, 0.05, 25.0, 5_000_000).is_off());
    }

    #[test]
    fn nothing_at_the_bitrate_floor() {
        let mut c = ProtectionController::default();
        assert!(settle(&mut c, 0.05, 80.0, FLOOR).is_off());
        assert!(settle(&mut c, 0.05, 80.0, 420_000).is_off());
        assert!(!settle(&mut c, 0.05, 80.0, 500_000).is_off());
        assert!(!settle(&mut c, 0.05, 80.0, 400_000).is_off(), "hysteresis");
        assert!(settle(&mut c, 0.05, 80.0, 350_000).is_off());
    }

    #[test]
    fn nonsense_inputs_mean_off() {
        let mut c = ProtectionController::default();
        assert!(settle(&mut c, f64::NAN, f64::NAN, 5_000_000).is_off());
        assert!(settle(&mut c, -1.0, 80.0, 5_000_000).is_off());
    }

    #[test]
    fn protection_packs_in_one_word() {
        let p = Protection {
            delta: 0.15,
            key: 0.3,
        };
        assert_eq!(Protection::unpack(p.pack()), p);
        assert_eq!(Protection::unpack(Protection::OFF.pack()), Protection::OFF);
    }

    const RATE: Protection = Protection {
        delta: 0.1,
        key: 0.2,
    };

    #[test]
    fn windows_close_when_one_fec_packet_is_earned() {
        let mut p = FecPlanner::default();
        let mut out = Vec::new();
        p.add_frame(100, 4, false, RATE, &mut out);
        assert!(out.is_empty());
        p.add_frame(104, 4, false, RATE, &mut out);
        assert!(out.is_empty());
        // 10 packets at 10% earn one FEC packet.
        p.add_frame(108, 2, false, RATE, &mut out);
        assert_eq!(
            out,
            vec![FecWindow {
                seq_base: 100,
                media_count: 10,
                fec_count: 1
            }]
        );
        // A big delta frame: 40 packets, 4 FEC packets.
        out.clear();
        p.add_frame(111, 40, false, RATE, &mut out);
        assert_eq!(
            out,
            vec![FecWindow {
                seq_base: 111,
                media_count: 40,
                fec_count: 4
            }]
        );
    }

    #[test]
    fn small_frames_close_after_three() {
        let mut p = FecPlanner::default();
        let mut out = Vec::new();
        p.add_frame(65534, 1, false, RATE, &mut out);
        p.add_frame(65535, 1, false, RATE, &mut out);
        assert!(out.is_empty());
        p.add_frame(0, 1, false, RATE, &mut out);
        assert_eq!(
            out,
            vec![FecWindow {
                seq_base: 65534,
                media_count: 3,
                fec_count: 1
            }]
        );
    }

    #[test]
    fn key_frames_close_at_once_with_the_key_rate() {
        let mut p = FecPlanner::default();
        let mut out = Vec::new();
        p.add_frame(10, 2, false, RATE, &mut out);
        p.add_frame(12, 20, true, RATE, &mut out);
        assert_eq!(
            out,
            vec![FecWindow {
                seq_base: 10,
                media_count: 22,
                fec_count: 4
            }]
        );
    }

    #[test]
    fn large_frames_split_in_even_chunks() {
        let mut p = FecPlanner::default();
        let mut out = Vec::new();
        p.add_frame(1000, 3, false, RATE, &mut out);
        p.add_frame(1003, 100, true, RATE, &mut out);
        // The open window closes first, then 100 packets become 34 + 33 + 33.
        assert_eq!(
            out,
            vec![
                FecWindow {
                    seq_base: 1000,
                    media_count: 3,
                    fec_count: 1
                },
                FecWindow {
                    seq_base: 1003,
                    media_count: 34,
                    fec_count: 7
                },
                FecWindow {
                    seq_base: 1037,
                    media_count: 33,
                    fec_count: 7
                },
                FecWindow {
                    seq_base: 1070,
                    media_count: 33,
                    fec_count: 7
                },
            ]
        );
        for w in &out {
            assert!(w.media_count <= ULPFEC_MAX_MEDIA);
            let union = (0..w.fec_count).fold(0u64, |m, j| {
                m | polter_rtp::interleaved_mask(w.media_count, j, w.fec_count)
            });
            assert_eq!(union, (1u64 << w.media_count) - 1, "every packet protected");
        }
    }

    #[test]
    fn window_never_passes_48_packets() {
        let mut p = FecPlanner::default();
        let mut out = Vec::new();
        let low = Protection {
            delta: 0.01,
            key: 0.2,
        };
        p.add_frame(0, 30, false, low, &mut out);
        assert!(out.is_empty());
        p.add_frame(30, 30, false, low, &mut out);
        assert_eq!(
            out,
            vec![FecWindow {
                seq_base: 0,
                media_count: 30,
                fec_count: 1
            }]
        );
    }

    #[test]
    fn a_gap_or_protection_off_drops_the_open_window() {
        let mut p = FecPlanner::default();
        let mut out = Vec::new();
        p.add_frame(0, 2, false, RATE, &mut out);
        // Not contiguous (FEC packets or a failed frame in between): close what is open.
        p.add_frame(5, 2, false, RATE, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].media_count, 2);
        out.clear();
        p.add_frame(7, 2, false, Protection::OFF, &mut out);
        p.add_frame(9, 2, false, RATE, &mut out);
        p.add_frame(11, 2, false, RATE, &mut out);
        assert!(out.is_empty());
        p.add_frame(13, 2, false, RATE, &mut out);
        assert_eq!(out[0].seq_base, 9);
    }

    #[test]
    fn overhead_share_is_measured_and_drops_when_off() {
        let mut m = OverheadMeter::default();
        assert_eq!(m.refresh(1_000_000, false), 0.0);
        m.on_sent(9000, false);
        m.on_sent(1000, true);
        assert_eq!(m.refresh(1_200_000, false), 0.0, "period not over");
        assert!((m.refresh(1_600_000, false) - 0.1).abs() < 1e-9);
        m.on_sent(7000, false);
        m.on_sent(3000, true);
        assert!((m.refresh(2_200_000, false) - 0.2).abs() < 1e-9);
        m.on_sent(10_000, false);
        assert_eq!(m.refresh(2_800_000, true), 0.0);
    }
}
