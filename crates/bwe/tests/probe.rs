//! Probe controller: when clusters start, how big they are, and how their feedback is judged.

mod common;

use common::{build_twcc_header, finalize_twcc, wr_be16};
use polter_bwe::{BwUsage, Bwe, ProbeOutcome, ProbePhase, ProbeReason};

const ONE_WAY_US: i64 = 20_000;

/// Writes a TWCC report for `arrivals` (one per sequence number from `base`, `None` = lost)
/// using two-bit status vectors.
fn report(base: u16, arrivals: &[Option<i64>], fb_cnt: u8) -> Vec<u8> {
    let first = arrivals.iter().flatten().next().copied().unwrap_or(0);
    let ref_64ms = (first / 64000) as u32;
    let mut buf = vec![0u8; 64 + arrivals.len() * 3];
    let mut pos = build_twcc_header(&mut buf, base, arrivals.len() as u16, ref_64ms, fb_cnt);
    let mut cur = ref_64ms as i64 * 64000;
    let mut syms = Vec::new();
    let mut deltas: Vec<i16> = Vec::new();
    for a in arrivals {
        match a {
            Some(t) => {
                let d = ((t - cur) / 250) as i16;
                cur += d as i64 * 250;
                syms.push(if (0..=255).contains(&d) { 1u16 } else { 2u16 });
                deltas.push(d);
            }
            None => syms.push(0),
        }
    }
    for chunk in syms.chunks(7) {
        let mut word: u16 = 0xC000;
        for (k, s) in chunk.iter().enumerate() {
            word |= s << (12 - 2 * k);
        }
        wr_be16(&mut buf[pos..], word);
        pos += 2;
    }
    let mut di = 0;
    for s in &syms {
        if *s == 1 {
            buf[pos] = deltas[di] as u8;
            pos += 1;
            di += 1;
        } else if *s == 2 {
            wr_be16(&mut buf[pos..], deltas[di] as u16);
            pos += 2;
            di += 1;
        }
    }
    let len = finalize_twcc(&mut buf, pos);
    buf.truncate(len);
    buf
}

/// A sender with a log of what it sent, for building feedback.
struct Link {
    bwe: Bwe,
    seq: u16,
    sent: Vec<(u16, i64, u16)>,
    fb_cnt: u8,
    acked_to: usize,
}

impl Link {
    fn new(floor: u32, ceiling: u32) -> Self {
        Link {
            bwe: Bwe::new(floor, ceiling),
            seq: 1,
            sent: Vec::new(),
            fb_cnt: 0,
            acked_to: 0,
        }
    }

    fn media(&mut self, at: i64, bytes: u16) {
        self.bwe.on_packet_sent(self.seq, at, bytes, false);
        self.sent.push((self.seq, at, bytes));
        self.seq = self.seq.wrapping_add(1);
    }

    fn padding(&mut self, at: i64, bytes: u16) {
        self.bwe.on_padding_sent(self.seq, at, bytes);
        self.sent.push((self.seq, at, bytes));
        self.seq = self.seq.wrapping_add(1);
    }

    /// Reports every packet not yet reported, arriving at `arrive(index, send_time)`.
    fn ack(&mut self, now: i64, arrive: &dyn Fn(usize, i64) -> Option<i64>) -> Option<u32> {
        let pending = &self.sent[self.acked_to..];
        if pending.is_empty() {
            return None;
        }
        let base = pending[0].0;
        let arrivals: Vec<Option<i64>> = pending
            .iter()
            .enumerate()
            .map(|(i, &(_, t, _))| arrive(i, t))
            .collect();
        self.acked_to = self.sent.len();
        let pkt = report(base, &arrivals, self.fb_cnt);
        self.fb_cnt = self.fb_cnt.wrapping_add(1);
        self.bwe.on_twcc_feedback(&pkt, now).expect("valid report")
    }

    /// Sends a 50 ms frame of media at `rate_bps` from `at`, then acknowledges it cleanly.
    fn warm_up(&mut self, at: i64, frames: i64, rate_bps: f64) -> i64 {
        let mut t = at;
        for _ in 0..frames {
            let bytes = (rate_bps / 8.0 * 0.05) as i64;
            let n = (bytes / 1200).max(1);
            for k in 0..n {
                self.media(t + k * 500, 1200);
            }
            t += 50_000;
            let _ = self.ack(t, &|_, s| Some(s + ONE_WAY_US));
        }
        t
    }

    /// Sends whatever padding is due every millisecond for `micros`; returns the bytes sent.
    fn pad_for(&mut self, from: i64, micros: i64) -> u64 {
        let mut total = 0u64;
        let mut t = from;
        while t < from + micros {
            loop {
                let due = self.bwe.padding_due(t);
                if due == 0 {
                    break;
                }
                let sz = due.min(1200) as u16;
                self.padding(t, sz);
                total += sz as u64;
            }
            t += 1000;
        }
        total
    }
}

#[test]
fn nothing_is_probed_before_feedback() {
    let mut l = Link::new(300_000, 25_000_000);
    assert_eq!(l.bwe.padding_due(1_000_000), 0);
    l.media(1_000_000, 1200);
    assert_eq!(l.bwe.padding_due(1_001_000), 0);
    assert_eq!(l.bwe.probe.phase, ProbePhase::Idle);
}

#[test]
fn first_cluster_is_three_times_the_start_rate_and_clean_feedback_raises() {
    let mut l = Link::new(300_000, 25_000_000);
    let t = l.warm_up(1_000_000, 3, 2_000_000.0);
    let before = l.bwe.delay_based_bps;

    let due = l.bwe.padding_due(t);
    assert!(due > 0);
    assert!(l.bwe.is_probing());
    assert_eq!(l.bwe.probe.reason, ProbeReason::Initial);
    assert_eq!(l.bwe.probe.cluster.target_bps, 3 * before);

    let padded = l.pad_for(t, 40_000);
    // 12 Mbps for 30 ms is 45 kB.
    assert!((40_000..=50_000).contains(&padded), "{padded}");
    assert_eq!(l.bwe.probe.phase, ProbePhase::Awaiting);
    assert!(!l.bwe.is_probing());

    // A clean path delivers the cluster as sent.
    let notify = l.ack(t + 100_000, &|_, s| Some(s + ONE_WAY_US));
    assert_eq!(l.bwe.probe.outcome, ProbeOutcome::Raised);
    let measured = l.bwe.probe.measured_bps;
    assert!((11_000_000..=13_000_000).contains(&measured), "{measured}");
    assert!(l.bwe.delay_based_bps >= (0.84 * measured as f64) as u32);
    assert_eq!(notify, Some(l.bwe.allowed_bps));

    // The run goes on at twice the new estimate.
    assert_eq!(
        l.bwe.probe.next_target_bps,
        (2 * l.bwe.allowed_bps).min(25_000_000)
    );
    assert!(l.bwe.padding_due(t + 101_000) > 0);
    assert_eq!(l.bwe.probe.reason, ProbeReason::Step);
}

#[test]
fn queue_build_up_fails_without_lowering() {
    let mut l = Link::new(300_000, 25_000_000);
    let t = l.warm_up(1_000_000, 3, 2_000_000.0);
    let before = l.bwe.delay_based_bps;
    let _ = l.pad_for(t, 40_000);
    let first = l.acked_to;
    let n = (l.sent.len() - first) as i64;
    // Arrivals spread over twice the send span: about 30 ms of queue.
    let _ = l.ack(t + 150_000, &|i, _| {
        Some(t + ONE_WAY_US + (i as i64) * 60_000 / n)
    });
    assert_eq!(l.bwe.probe.outcome, ProbeOutcome::Failed);
    assert_eq!(l.bwe.probe.run_left, 0);
    assert!(l.bwe.delay_based_bps >= before);
    assert_eq!(l.bwe.padding_due(t + 151_000), 0);
}

#[test]
fn heavy_cluster_loss_fails_and_padding_loss_is_not_counted() {
    let mut l = Link::new(300_000, 25_000_000);
    let t = l.warm_up(1_000_000, 3, 2_000_000.0);
    let before = l.bwe.delay_based_bps;
    let _ = l.pad_for(t, 40_000);
    let _ = l.ack(t + 100_000, &|i, s| {
        if i % 4 == 0 {
            None
        } else {
            Some(s + ONE_WAY_US)
        }
    });
    assert_eq!(l.bwe.probe.outcome, ProbeOutcome::Failed);
    assert!(l.bwe.delay_based_bps >= before);
    // Only padding was lost: the loss controller saw none of it.
    assert_eq!(l.bwe.loss.missing, 0);
    assert_eq!(l.bwe.loss.ratio, 0.0);
}

#[test]
fn padding_stays_out_of_the_delivered_and_outgoing_rates() {
    let mut l = Link::new(300_000, 25_000_000);
    let t = l.warm_up(1_000_000, 6, 2_000_000.0);
    let outgoing = l.bwe.outgoing_bps;
    let _ = l.pad_for(t, 40_000);
    assert_eq!(l.bwe.outgoing_bps, outgoing);
    let _ = l.ack(t + 100_000, &|_, s| Some(s + ONE_WAY_US));
    assert!(l.bwe.delivered_bps < 3_000_000.0, "{}", l.bwe.delivered_bps);
    assert!(l.bwe.probe.padding_total > 40_000);
}

#[test]
fn never_probes_at_a_fixed_rate_or_when_disabled() {
    let mut l = Link::new(6_000_000, 6_000_000);
    let t = l.warm_up(1_000_000, 3, 2_000_000.0);
    assert_eq!(l.pad_for(t, 100_000), 0);

    let mut l = Link::new(300_000, 25_000_000);
    l.bwe.set_probing(false);
    let t = l.warm_up(1_000_000, 3, 2_000_000.0);
    assert_eq!(l.pad_for(t, 100_000), 0);
    l.bwe.init(300_000, 25_000_000);
    assert!(!l.bwe.probe.enabled);
}

#[test]
fn never_probes_above_the_ceiling() {
    // Below the start rate (Saver mode): no cluster at all.
    let mut l = Link::new(300_000, 3_000_000);
    let t = l.warm_up(1_000_000, 3, 2_000_000.0);
    assert_eq!(l.pad_for(t, 100_000), 0);
    assert!(l.bwe.probe.initial_done);

    // A ceiling between the start rate and three times it caps the cluster.
    let mut l = Link::new(300_000, 6_000_000);
    let t = l.warm_up(1_000_000, 3, 2_000_000.0);
    assert!(l.bwe.padding_due(t) > 0);
    assert_eq!(l.bwe.probe.cluster.target_bps, 6_000_000);
    let padded = l.pad_for(t, 40_000);
    assert!(padded <= 6_000_000 / 8 * 31 / 1000, "{padded}");
    let _ = l.ack(t + 100_000, &|_, s| Some(s + ONE_WAY_US));
    assert!(l.bwe.allowed_bps <= 6_000_000);

    // A ceiling lowered mid-cluster caps what is still due.
    let mut l = Link::new(300_000, 25_000_000);
    let t = l.warm_up(1_000_000, 3, 2_000_000.0);
    let early = l.pad_for(t, 10_000);
    l.bwe.set_limits(0, 4_500_000);
    let late = l.pad_for(t + 10_000, 30_000);
    assert!(early + late <= 12_000_000 / 8 * 11 / 1000 + 4_500_000 / 8 * 21 / 1000);
}

#[test]
fn no_probe_during_overuse_or_right_after_a_cut() {
    let mut l = Link::new(300_000, 25_000_000);
    let t = l.warm_up(1_000_000, 3, 2_000_000.0);
    l.bwe.detector.verdict = BwUsage::Overuse;
    assert_eq!(l.bwe.padding_due(t), 0);
    l.bwe.detector.verdict = BwUsage::Normal;

    l.bwe.cut_micros = t - 500_000;
    assert_eq!(l.bwe.padding_due(t), 0);
    l.bwe.cut_micros = 0;

    l.bwe.loss.cut_micros = t - 200_000;
    assert_eq!(l.bwe.padding_due(t), 0);
    l.bwe.loss.cut_micros = 0;

    l.bwe.loss.ratio = 0.08;
    assert_eq!(l.bwe.padding_due(t), 0);
    l.bwe.loss.ratio = 0.0;

    assert!(l.bwe.padding_due(t) > 0);
}

#[test]
fn the_budget_bounds_padding() {
    let mut l = Link::new(300_000, 25_000_000);
    let t = l.warm_up(1_000_000, 3, 2_000_000.0);
    let _ = l.bwe.padding_due(t);
    l.bwe.probe.budget_bytes = 10_000.0;
    let padded = l.pad_for(t, 40_000);
    assert!(padded <= 10_000 + 1200, "{padded}");
    // A cluster is not started without the budget for all of it.
    let _ = l.ack(t + 100_000, &|_, s| Some(s + ONE_WAY_US));
    l.bwe.probe.phase = ProbePhase::Idle;
    l.bwe.probe.motion_owed = true;
    l.bwe.probe.budget_bytes = 1000.0;
    assert_eq!(l.bwe.padding_due(t + 2_000_000), 0);
}

#[test]
fn congestion_from_the_cluster_queue_holds_instead_of_cutting() {
    let mut l = Link::new(300_000, 25_000_000);
    let t = l.warm_up(1_000_000, 10, 3_000_000.0);
    let before = l.bwe.delay_based_bps;
    let _ = l.pad_for(t, 40_000);
    assert!(l.bwe.probe.shield_until_micros > t + 30_000);
    // The cluster's own packets queue up to 120 ms, which counts as congestion.
    let n = (l.sent.len() - l.acked_to) as i64;
    let _ = l.ack(t + 200_000, &|i, s| {
        Some(s + ONE_WAY_US + (i as i64) * 120_000 / n)
    });
    assert!(l.bwe.delay_based_bps >= before);
    assert_eq!(l.bwe.probe.outcome, ProbeOutcome::Failed);

    // The same report without the shield cuts.
    let mut l = Link::new(300_000, 25_000_000);
    let t = l.warm_up(1_000_000, 10, 3_000_000.0);
    let before = l.bwe.delay_based_bps;
    let _ = l.pad_for(t, 40_000);
    l.bwe.probe.shield_until_micros = 0;
    let n = (l.sent.len() - l.acked_to) as i64;
    let _ = l.ack(t + 200_000, &|i, s| {
        Some(s + ONE_WAY_US + (i as i64) * 120_000 / n)
    });
    assert!(l.bwe.delay_based_bps < before);
}

#[test]
fn dip_recovery_and_motion_after_idle_are_probed() {
    // Recovery: the estimate fell well below the delivered peak and the path is quiet again.
    let mut l = Link::new(300_000, 25_000_000);
    let t = l.warm_up(1_000_000, 40, 12_000_000.0);
    l.bwe.probe.initial_done = true;
    l.bwe.probe.run_left = 0;
    l.bwe.probe.phase = ProbePhase::Idle;
    let _ = l.bwe.padding_due(t);
    assert!(l.bwe.probe.recovery_armed);
    let peak = l.bwe.probe.peak_bps;
    assert!(peak >= 9_000_000, "{peak}");
    l.bwe.delay_based_bps = 2_000_000;
    l.bwe.allowed_bps = 2_000_000;
    l.bwe.probe.last_cluster_micros = 0;
    assert!(l.bwe.padding_due(t + 1000) > 0);
    assert_eq!(l.bwe.probe.reason, ProbeReason::Recovery);
    assert_eq!(l.bwe.probe.cluster.target_bps, 6_000_000);
    assert!(!l.bwe.probe.recovery_armed);

    // Motion: the sender comes back after more than 3 s application-limited.
    let mut l = Link::new(300_000, 25_000_000);
    let t = l.warm_up(1_000_000, 3, 2_000_000.0);
    l.bwe.probe.initial_done = true;
    l.bwe.was_app_idle = true;
    assert_eq!(l.bwe.padding_due(t), 0);
    l.bwe.was_app_idle = false;
    assert!(l.bwe.padding_due(t + 4_000_000) > 0);
    assert_eq!(l.bwe.probe.reason, ProbeReason::Motion);
    assert_eq!(l.bwe.probe.cluster.target_bps, 2 * l.bwe.allowed_bps);
}

#[test]
fn an_unreported_cluster_is_abandoned() {
    let mut l = Link::new(300_000, 25_000_000);
    let t = l.warm_up(1_000_000, 3, 2_000_000.0);
    let before = l.bwe.delay_based_bps;
    let _ = l.pad_for(t, 40_000);
    assert_eq!(l.bwe.probe.phase, ProbePhase::Awaiting);
    assert_eq!(l.bwe.padding_due(t + 500_000), 0);
    assert_eq!(l.bwe.probe.phase, ProbePhase::Awaiting);
    assert_eq!(l.bwe.padding_due(t + 1_100_000), 0);
    assert_eq!(l.bwe.probe.phase, ProbePhase::Idle);
    assert_eq!(l.bwe.probe.outcome, ProbeOutcome::Failed);
    assert_eq!(l.bwe.delay_based_bps, before);
}
