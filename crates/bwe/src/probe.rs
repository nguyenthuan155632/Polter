//! Bandwidth probing: short clusters of padding sent at a multiple of the estimate, the rate
//! the cluster was delivered at measured from transport-wide feedback, and the delay-based
//! rate raised to a fraction of that rate when the path carried the cluster without queuing
//! or loss.
//!
//! The estimator only decides; the caller asks [`Bwe::padding_due`] how many padding bytes it
//! may send now and reports each padding packet with [`Bwe::on_padding_sent`]. Every packet
//! sent while a cluster is open, media included, belongs to the cluster.

use crate::{bounded_rate, lower_of, BwUsage, Bwe, RatePhase};

/// Length of the sending part of a cluster.
const CLUSTER_MICROS: i64 = 30_000;
/// Fewest acknowledged packets a cluster needs to be judged.
const MIN_CLUSTER_PACKETS: u32 = 8;
/// Fraction of the measured rate the estimate is raised to.
const PROBE_TRUST: f64 = 0.85;
/// A cluster still not fully reported this long after it closed is judged on what arrived.
const REPORT_TIMEOUT_MICROS: i64 = 1_000_000;
/// Most queuing a cluster may build (arrival spread beyond send spread) and still count.
const MAX_BUILDUP_MICROS: i64 = 25_000;
/// Highest share of a cluster that may be lost for it to count.
const MAX_CLUSTER_LOSS: f64 = 0.10;
/// Multiple of the estimate the first cluster of a session is sent at.
const INITIAL_GAIN: f64 = 3.0;
/// Multiple of the estimate every later cluster is sent at.
const STEP_GAIN: f64 = 2.0;
/// Clusters in one run (the first included) while each finds the path unconstrained.
const RUN_LENGTH: u8 = 6;
/// A cluster is only worth sending above this multiple of the estimate.
const MIN_GAIN: f64 = 1.2;
/// Quiet time after a congestion or loss cut before probing.
const QUIET_AFTER_CUT_MICROS: i64 = 1_000_000;
/// Gap between clusters that do not continue a run.
const MIN_GAP_MICROS: i64 = 1_000_000;
/// An estimate below this share of the recent delivered peak counts as a dip worth probing
/// out of.
const DIP_SHARE: f64 = 0.66;
/// Delivering media at this share of the peak re-arms the dip recovery.
const REARM_SHARE: f64 = 0.9;
/// A peak older than this is forgotten.
const PEAK_MEMORY_MICROS: i64 = 30_000_000;
/// Application-limited time after which the first motion is probed for.
const LONG_IDLE_MICROS: i64 = 3_000_000;
/// Largest padding budget, bytes.
const BUDGET_CAP_BYTES: f64 = 400_000.0;
/// The padding budget never exceeds this many seconds at the ceiling rate.
const BUDGET_CEILING_SECS: f64 = 0.25;
/// Seconds it takes the padding budget to refill from empty.
const BUDGET_REFILL_SECS: f64 = 120.0;
/// Share of the estimate assumed to drain the queue a cluster leaves behind.
const DRAIN_SHARE: f64 = 0.25;
/// Longest a cluster shields the rate from congestion cuts after it ends.
const MAX_SHIELD_MICROS: i64 = 1_000_000;
/// Smallest padding allowance handed out, bytes.
const MIN_PADDING_BYTES: f64 = 100.0;

/// Where the prober stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProbePhase {
    /// No cluster is open.
    #[default]
    Idle = 0,
    /// A cluster is sending.
    Sending = 1,
    /// A cluster has been sent and awaits its feedback.
    Awaiting = 2,
}

/// Why a cluster was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProbeReason {
    /// No cluster sent yet.
    #[default]
    None = 0,
    /// Start of the session.
    Initial = 1,
    /// Continuation of a run whose last cluster found the path unconstrained.
    Step = 2,
    /// Recovery after the estimate dipped well below its recent peak.
    Recovery = 3,
    /// The sender resumed after a long application-limited period.
    Motion = 4,
}

/// How the last judged cluster went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProbeOutcome {
    /// No cluster judged yet.
    #[default]
    None = 0,
    /// The estimate was raised.
    Raised = 1,
    /// The cluster was delivered cleanly but did not beat the estimate.
    NoGain = 2,
    /// Queuing, loss, too few packets or a congestion cut: the result was discarded.
    Failed = 3,
}

/// One probe cluster: what was sent and what feedback has reported so far.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ProbeCluster {
    /// Total send rate the cluster aims at, bits per second.
    pub target_bps: u32,
    /// Combined estimate when the cluster began, bits per second.
    pub base_bps: u32,
    /// Start of the sending part.
    pub began_micros: i64,
    /// End of the sending part.
    pub ends_micros: i64,
    /// At least one packet belongs to the cluster.
    pub has_packets: bool,
    /// Transport-wide sequence number of the first packet.
    pub first_seqno: u16,
    /// Transport-wide sequence number of the last packet.
    pub last_seqno: u16,
    /// Packets sent.
    pub packets: u32,
    /// Bytes sent, media and padding.
    pub sent_bytes: u32,
    /// Padding bytes sent.
    pub padding_bytes: u32,
    /// Send time of the first packet.
    pub first_sent_micros: i64,
    /// Send time of the last packet.
    pub last_sent_micros: i64,
    /// Size of the last packet.
    pub last_sent_bytes: u32,
    /// Packets feedback has reported, received or lost.
    pub resolved: u32,
    /// Packets reported received.
    pub received: u32,
    /// Packets reported lost.
    pub lost: u32,
    /// Bytes of the packets received with an arrival time.
    pub received_bytes: u32,
    /// An arrival time has been seen.
    pub has_arrival: bool,
    /// Earliest arrival time.
    pub first_arrival_micros: i64,
    /// Size of the packet that arrived first.
    pub first_arrival_bytes: u32,
    /// Latest arrival time.
    pub last_arrival_micros: i64,
}

impl ProbeCluster {
    fn contains(&self, seqno: u16) -> bool {
        self.has_packets
            && seqno.wrapping_sub(self.first_seqno)
                <= self.last_seqno.wrapping_sub(self.first_seqno)
    }
}

/// State of the bandwidth prober.
#[derive(Debug, Clone, PartialEq)]
pub struct Prober {
    /// Probing is allowed (it never runs while the floor meets the ceiling).
    pub enabled: bool,
    /// Phase of the current cluster.
    pub phase: ProbePhase,
    /// Why the current or last cluster was sent.
    pub reason: ProbeReason,
    /// The current or last cluster.
    pub cluster: ProbeCluster,
    /// The session-start run has been started.
    pub initial_done: bool,
    /// Clusters left in the current run.
    pub run_left: u8,
    /// Target of the next cluster of the run, 0 when the run is over.
    pub next_target_bps: u32,
    /// Padding bytes that may still be sent.
    pub budget_bytes: f64,
    /// Time the budget was last refilled, 0 before the first refill.
    pub budget_micros: i64,
    /// Highest rate media was recently delivered at, bits per second.
    pub peak_bps: u32,
    /// Last time the delivered rate stood at `peak_bps`.
    pub peak_micros: i64,
    /// Media was delivered near the peak since the last recovery probe, so a dip below it
    /// may be probed out of.
    pub recovery_armed: bool,
    /// Start of the current application-limited period, 0 when not idle.
    pub idle_since_micros: i64,
    /// The sender left a long application-limited period and a probe is owed.
    pub motion_owed: bool,
    /// End of the last cluster's sending part, 0 before the first.
    pub last_cluster_micros: i64,
    /// Result of the last judged cluster.
    pub outcome: ProbeOutcome,
    /// Delivered rate measured by the last judged cluster, bits per second (0 if none).
    pub measured_bps: u32,
    /// Clusters that raised the estimate.
    pub raised_count: u32,
    /// Clusters judged without raising the estimate.
    pub unraised_count: u32,
    /// Padding bytes sent over the session.
    pub padding_total: u64,
    /// Congestion signals from packets sent between the start of the last cluster and this
    /// send time are taken as the cluster's own queue and do not cut the rate (0 if none).
    pub shield_until_micros: i64,
}

impl Default for Prober {
    fn default() -> Self {
        Prober {
            enabled: true,
            phase: ProbePhase::Idle,
            reason: ProbeReason::None,
            cluster: ProbeCluster::default(),
            initial_done: false,
            run_left: 0,
            next_target_bps: 0,
            budget_bytes: 0.0,
            budget_micros: 0,
            peak_bps: 0,
            peak_micros: 0,
            recovery_armed: false,
            idle_since_micros: 0,
            motion_owed: false,
            last_cluster_micros: 0,
            outcome: ProbeOutcome::None,
            measured_bps: 0,
            raised_count: 0,
            unraised_count: 0,
            padding_total: 0,
            shield_until_micros: 0,
        }
    }
}

impl Bwe {
    /// Allows or forbids bandwidth probing (allowed by default). Probing never runs while the
    /// floor meets the ceiling, e.g. at a fixed benchmark rate.
    pub fn set_probing(&mut self, enabled: bool) {
        self.probe.enabled = enabled;
        if !enabled && self.probe.phase == ProbePhase::Sending {
            self.close_cluster();
        }
    }

    /// True while a probe cluster is sending: the caller should ask [`Bwe::padding_due`]
    /// again within a millisecond or two.
    pub fn is_probing(&self) -> bool {
        self.probe.phase == ProbePhase::Sending
    }

    /// Padding bytes the caller may send at `now_micros` for a bandwidth probe; 0 when no
    /// cluster is due. May start a cluster. The caller sends padding packets until the
    /// allowance is used up (the last packet may overshoot it) and reports each with
    /// [`Bwe::on_padding_sent`].
    pub fn padding_due(&mut self, now_micros: i64) -> u32 {
        if !self.probe.enabled || self.floor_bps >= self.ceiling_bps {
            if self.probe.phase == ProbePhase::Sending {
                self.close_cluster();
            }
            return 0;
        }
        self.refill_budget(now_micros);
        self.watch_idle(now_micros);
        match self.probe.phase {
            ProbePhase::Sending => {
                if now_micros >= self.probe.cluster.ends_micros {
                    self.close_cluster();
                    return 0;
                }
            }
            ProbePhase::Awaiting => {
                if now_micros.wrapping_sub(self.probe.cluster.ends_micros) > REPORT_TIMEOUT_MICROS {
                    self.judge_cluster(now_micros);
                }
                return 0;
            }
            ProbePhase::Idle => {
                self.note_peak(now_micros);
                if !self.start_cluster(now_micros) {
                    return 0;
                }
            }
        }
        let c = &self.probe.cluster;
        let mut target_bps = c.target_bps;
        if target_bps > self.ceiling_bps {
            target_bps = self.ceiling_bps;
        }
        let elapsed_micros = now_micros.wrapping_sub(c.began_micros) + 1000;
        let owed =
            (target_bps as f64) / 8.0 * (elapsed_micros as f64) / 1e6 - (c.sent_bytes as f64);
        let mut due = owed;
        if due > self.probe.budget_bytes {
            due = self.probe.budget_bytes;
        }
        if due < MIN_PADDING_BYTES {
            if self.probe.budget_bytes < MIN_PADDING_BYTES {
                self.close_cluster();
            }
            return 0;
        }
        due as u32
    }

    /// Records a sent padding packet carrying a TWCC sequence number. Padding is seen by the
    /// probe and the delay detector but not by the delivered, outgoing and loss figures.
    pub fn on_padding_sent(&mut self, seqno: u16, sent_micros: i64, wire_bytes: u16) {
        self.log.record(crate::SentRecord {
            seqno,
            wire_bytes,
            valid: true,
            is_repair: true,
            is_padding: true,
            reported: 0,
            sent_micros,
        });
        self.probe.budget_bytes -= wire_bytes as f64;
        if self.probe.budget_bytes < 0.0 {
            self.probe.budget_bytes = 0.0;
        }
        self.probe.padding_total = self.probe.padding_total.wrapping_add(wire_bytes as u64);
        if self.probe.phase == ProbePhase::Sending {
            self.probe.cluster.padding_bytes = self
                .probe
                .cluster
                .padding_bytes
                .wrapping_add(wire_bytes as u32);
        }
        self.note_cluster_send(seqno, sent_micros, wire_bytes);
    }

    /// Adds a sent packet to the open cluster, closing it once its time is up.
    pub(crate) fn note_cluster_send(&mut self, seqno: u16, sent_micros: i64, wire_bytes: u16) {
        if self.probe.phase != ProbePhase::Sending {
            return;
        }
        if sent_micros >= self.probe.cluster.ends_micros {
            self.close_cluster();
            return;
        }
        let c = &mut self.probe.cluster;
        if !c.has_packets {
            c.has_packets = true;
            c.first_seqno = seqno;
            c.first_sent_micros = sent_micros;
        }
        c.last_seqno = seqno;
        c.last_sent_micros = sent_micros;
        c.last_sent_bytes = wire_bytes as u32;
        c.packets = c.packets.wrapping_add(1);
        c.sent_bytes = c.sent_bytes.wrapping_add(wire_bytes as u32);
    }

    /// Adds one newly reported packet to the cluster awaiting feedback. `arrival_micros` is
    /// `None` for a loss, `Some(None)` for a receipt without an arrival time.
    pub(crate) fn note_cluster_report(
        &mut self,
        seqno: u16,
        wire_bytes: u16,
        was_reported_lost: bool,
        arrival_micros: Option<Option<i64>>,
    ) {
        if self.probe.phase == ProbePhase::Idle || !self.probe.cluster.contains(seqno) {
            return;
        }
        let c = &mut self.probe.cluster;
        match arrival_micros {
            None => {
                c.resolved = c.resolved.wrapping_add(1);
                c.lost = c.lost.wrapping_add(1);
            }
            Some(arrival) => {
                if was_reported_lost {
                    c.lost = c.lost.wrapping_sub(1);
                } else {
                    c.resolved = c.resolved.wrapping_add(1);
                }
                c.received = c.received.wrapping_add(1);
                if let Some(at) = arrival {
                    let bytes = wire_bytes as u32;
                    c.received_bytes = c.received_bytes.wrapping_add(bytes);
                    if !c.has_arrival || at < c.first_arrival_micros {
                        c.first_arrival_micros = at;
                        c.first_arrival_bytes = bytes;
                    }
                    if !c.has_arrival || at > c.last_arrival_micros {
                        c.last_arrival_micros = at;
                    }
                    c.has_arrival = true;
                }
            }
        }
    }

    /// Judges the cluster awaiting feedback once every packet is reported (or the wait timed
    /// out). Called after the rate controllers ran for the report.
    pub(crate) fn settle_probe(&mut self, now_micros: i64) {
        if self.probe.phase != ProbePhase::Awaiting {
            return;
        }
        let c = &self.probe.cluster;
        if c.resolved < c.packets && now_micros.wrapping_sub(c.ends_micros) <= REPORT_TIMEOUT_MICROS
        {
            return;
        }
        self.judge_cluster(now_micros);
    }

    fn close_cluster(&mut self) {
        if self.probe.phase != ProbePhase::Sending {
            return;
        }
        if self.probe.cluster.has_packets {
            self.probe.phase = ProbePhase::Awaiting;
            let c = self.probe.cluster;
            self.shield_after(c.last_sent_micros, (c.padding_bytes as f64) * 8.0);
        } else {
            self.probe.phase = ProbePhase::Idle;
            self.probe.run_left = 0;
            self.probe.next_target_bps = 0;
        }
    }

    /// Shields the rate from congestion cuts caused by packets sent up to the time the
    /// queue `padding_bits` left at `sent_micros` should have drained.
    fn shield_after(&mut self, sent_micros: i64, padding_bits: f64) {
        let drain_bps = DRAIN_SHARE * (self.probe.cluster.base_bps as f64);
        let mut drain_micros = if drain_bps > 0.0 {
            padding_bits * 1e6 / drain_bps
        } else {
            MAX_SHIELD_MICROS as f64
        };
        if drain_micros > MAX_SHIELD_MICROS as f64 {
            drain_micros = MAX_SHIELD_MICROS as f64;
        }
        if drain_micros < 0.0 {
            drain_micros = 0.0;
        }
        self.probe.shield_until_micros = sent_micros.wrapping_add(drain_micros as i64);
    }

    /// True when the congestion signal of the current report may come from the queue of the
    /// last cluster rather than from the path.
    pub(crate) fn probe_shields_cut(&self) -> bool {
        self.probe.shield_until_micros > 0
            && self.has_acked_send
            && self.newest_acked_send_micros >= self.probe.cluster.began_micros
            && self.newest_acked_send_micros <= self.probe.shield_until_micros
    }

    fn refill_budget(&mut self, now_micros: i64) {
        let mut cap = (self.ceiling_bps as f64) / 8.0 * BUDGET_CEILING_SECS;
        if cap > BUDGET_CAP_BYTES {
            cap = BUDGET_CAP_BYTES;
        }
        if self.probe.budget_micros == 0 {
            self.probe.budget_micros = now_micros;
            self.probe.budget_bytes = cap;
            return;
        }
        let elapsed_micros = now_micros.wrapping_sub(self.probe.budget_micros);
        if elapsed_micros <= 0 {
            return;
        }
        self.probe.budget_micros = now_micros;
        self.probe.budget_bytes += cap * (elapsed_micros as f64) / (BUDGET_REFILL_SECS * 1e6);
        if self.probe.budget_bytes > cap {
            self.probe.budget_bytes = cap;
        }
    }

    /// Follows the application-limited state and owes a probe when a long one ends.
    fn watch_idle(&mut self, now_micros: i64) {
        if self.was_app_idle {
            if self.probe.idle_since_micros == 0 {
                self.probe.idle_since_micros = now_micros;
            }
            // A probe owed for motion that already stopped again is dropped.
            self.probe.motion_owed = false;
        } else if self.probe.idle_since_micros != 0 {
            if now_micros.wrapping_sub(self.probe.idle_since_micros) >= LONG_IDLE_MICROS {
                self.probe.motion_owed = true;
            }
            self.probe.idle_since_micros = 0;
        }
    }

    /// Remembers the highest rate media was recently delivered at, and re-arms the dip
    /// recovery whenever media is delivered near it.
    fn note_peak(&mut self, now_micros: i64) {
        let delivered_bps = bounded_rate(self.delivered_bps, 0, self.ceiling_bps);
        if delivered_bps >= self.probe.peak_bps
            || now_micros.wrapping_sub(self.probe.peak_micros) > PEAK_MEMORY_MICROS
        {
            self.probe.peak_bps = delivered_bps;
            self.probe.peak_micros = now_micros;
        }
        if (delivered_bps as f64) >= REARM_SHARE * (self.probe.peak_bps as f64) {
            self.probe.recovery_armed = true;
        }
    }

    /// True when nothing on the path argues against probing now.
    fn path_is_quiet(&self, now_micros: i64) -> bool {
        if !self.clock.started || !self.log.any_sent {
            return false;
        }
        if self.detector.verdict == BwUsage::Overuse || self.phase == RatePhase::Decrease {
            return false;
        }
        if self.cut_micros > 0 && now_micros.wrapping_sub(self.cut_micros) < QUIET_AFTER_CUT_MICROS
        {
            return false;
        }
        if self.loss.cut_micros > 0
            && now_micros.wrapping_sub(self.loss.cut_micros) < QUIET_AFTER_CUT_MICROS
        {
            return false;
        }
        if self.loss.ratio >= 0.05 {
            return false;
        }
        !(self.queue.is_live(now_micros) && self.queue.delay_millis >= 20.0)
    }

    /// Opens a cluster when one is due; returns whether it did.
    fn start_cluster(&mut self, now_micros: i64) -> bool {
        if !self.path_is_quiet(now_micros) {
            return false;
        }
        let base_bps = self.allowed_bps;
        let base = base_bps as f64;
        let (reason, wanted_bps) = if self.probe.run_left > 0 && self.probe.next_target_bps > 0 {
            (ProbeReason::Step, self.probe.next_target_bps as f64)
        } else {
            if self.probe.last_cluster_micros > 0
                && now_micros.wrapping_sub(self.probe.last_cluster_micros) < MIN_GAP_MICROS
            {
                return false;
            }
            if !self.probe.initial_done {
                (ProbeReason::Initial, base * INITIAL_GAIN)
            } else if self.probe.recovery_armed
                && self.probe.peak_bps > 0
                && base < DIP_SHARE * (self.probe.peak_bps as f64)
            {
                let mut wanted = base * INITIAL_GAIN;
                if wanted > self.probe.peak_bps as f64 {
                    wanted = self.probe.peak_bps as f64;
                }
                (ProbeReason::Recovery, wanted)
            } else if self.probe.motion_owed {
                (ProbeReason::Motion, base * STEP_GAIN)
            } else {
                return false;
            }
        };
        let target_bps = bounded_rate(wanted_bps, self.floor_bps, self.ceiling_bps);
        let worthwhile = (target_bps as f64) >= MIN_GAIN * base;
        let cluster_bytes = (target_bps as f64) / 8.0 * (CLUSTER_MICROS as f64) / 1e6;
        match reason {
            ProbeReason::Initial => self.probe.initial_done = true,
            ProbeReason::Recovery => self.probe.recovery_armed = false,
            ProbeReason::Motion => self.probe.motion_owed = false,
            _ => {}
        }
        if !worthwhile || cluster_bytes > self.probe.budget_bytes {
            self.probe.run_left = 0;
            self.probe.next_target_bps = 0;
            return false;
        }
        self.probe.run_left = if reason == ProbeReason::Step {
            self.probe.run_left - 1
        } else {
            RUN_LENGTH - 1
        };
        self.probe.next_target_bps = 0;
        self.probe.reason = reason;
        self.probe.phase = ProbePhase::Sending;
        self.probe.cluster = ProbeCluster {
            target_bps,
            base_bps,
            began_micros: now_micros,
            ends_micros: now_micros.wrapping_add(CLUSTER_MICROS),
            ..ProbeCluster::default()
        };
        self.probe.last_cluster_micros = now_micros.wrapping_add(CLUSTER_MICROS);
        let padding_bits = ((target_bps as f64) - base) * (CLUSTER_MICROS as f64) / 1e6;
        self.shield_after(now_micros.wrapping_add(CLUSTER_MICROS), padding_bits);
        true
    }

    /// Measures the delivered rate of the cluster and raises the delay-based rate when the
    /// path carried it without queuing, loss or a congestion cut.
    fn judge_cluster(&mut self, now_micros: i64) {
        let c = self.probe.cluster;
        self.probe.phase = ProbePhase::Idle;
        self.probe.next_target_bps = 0;
        self.probe.measured_bps = 0;

        let unreported = c.packets.saturating_sub(c.resolved);
        let lost = c.lost.wrapping_add(unreported);
        let send_span_micros = c.last_sent_micros.wrapping_sub(c.first_sent_micros);
        let arrival_span_micros = c.last_arrival_micros.wrapping_sub(c.first_arrival_micros);
        let cut_by_report = (self.cut_micros > 0 && self.cut_micros >= c.began_micros)
            || (self.loss.cut_micros > 0 && self.loss.cut_micros >= c.began_micros);
        let usable = c.received >= MIN_CLUSTER_PACKETS
            && c.has_arrival
            && arrival_span_micros >= 1000
            && c.received_bytes > c.first_arrival_bytes
            && (lost as f64) <= MAX_CLUSTER_LOSS * (c.packets as f64)
            && arrival_span_micros.wrapping_sub(send_span_micros) <= MAX_BUILDUP_MICROS
            && !cut_by_report
            && self.detector.verdict != BwUsage::Overuse;
        if !usable {
            self.probe.outcome = ProbeOutcome::Failed;
            self.probe.unraised_count = self.probe.unraised_count.wrapping_add(1);
            self.probe.run_left = 0;
            return;
        }

        let received_bps = ((c.received_bytes - c.first_arrival_bytes) as f64) * 8.0 * 1e6
            / (arrival_span_micros as f64);
        let mut measured_bps = received_bps;
        if send_span_micros >= 1000 && c.sent_bytes > c.last_sent_bytes {
            let sent_bps =
                ((c.sent_bytes - c.last_sent_bytes) as f64) * 8.0 * 1e6 / (send_span_micros as f64);
            if sent_bps < measured_bps {
                measured_bps = sent_bps;
            }
        }
        self.probe.measured_bps = bounded_rate(measured_bps, 0, u32::MAX);
        let raised_bps = bounded_rate(PROBE_TRUST * measured_bps, self.floor_bps, self.ceiling_bps);
        if raised_bps > self.delay_based_bps {
            self.delay_based_bps = raised_bps;
            self.phase = RatePhase::Increase;
            self.steered_micros = now_micros;
            self.probe.outcome = ProbeOutcome::Raised;
            self.probe.raised_count = self.probe.raised_count.wrapping_add(1);
        } else {
            self.probe.outcome = ProbeOutcome::NoGain;
            self.probe.unraised_count = self.probe.unraised_count.wrapping_add(1);
        }

        // The run goes on only while the path keeps up with what was asked of it.
        let combined = lower_of(self.delay_based_bps, self.loss_based_bps);
        if self.probe.outcome == ProbeOutcome::Raised
            && self.probe.run_left > 0
            && measured_bps >= 0.8 * (c.target_bps as f64)
            && combined < self.ceiling_bps
        {
            self.probe.next_target_bps = bounded_rate(
                STEP_GAIN * (combined as f64),
                self.floor_bps,
                self.ceiling_bps,
            );
        } else {
            self.probe.run_left = 0;
        }
        self.note_peak(now_micros);
    }
}
