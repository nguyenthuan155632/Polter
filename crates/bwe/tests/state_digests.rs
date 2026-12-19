//! Bit-exact estimator state over long generated workloads.
//!
//! Two generated workloads are run and the full estimator state is hashed (FNV-1a 64,
//! little-endian field bytes, doubles by bit pattern) after every call:
//! - the chaos simulator, seeds 1..=200, 45 s each (631 800 frames), once without probing
//!   and once with the simulator sending the probe padding the estimator asks for;
//! - 4000 random call sequences (packet sends, well-formed, truncated, mis-padded and
//!   corrupted TWCC feedback, RTT samples including 0/negative/NaN/inf, initial RTT,
//!   limit changes and time jumps), once as is and once with probe padding requested and
//!   sent at random points in between.
//!
//! The expected digests assume strict IEEE evaluation: every floating-point operation is
//! rounded on its own, with no fused multiply-add.

mod common;

use common::sim::{
    fps_for_seed, initial_net, pick_net_regime, pick_src_regime, rng_next, traj_rng, NetRegime,
    Sim, SrcRegime,
};
use polter_bwe::{Bwe, PacketGroup, RATE_SAMPLES, SLOPE_POINTS};

const TRAJ_HASH: u64 = 0x9402_42eb_87b1_4815;
const TRAJ_FRAMES: u64 = 631_800;
const PROBED_TRAJ_HASH: u64 = 0x4f73_f157_2f2f_88ca;
const PROBED_FUZZ_HASH: u64 = 0x9cd2_05f1_79b5_dc56;
const PROBED_FUZZ_COUNTS: (u64, u64, u64) = (298_981, 107_786, 79_942);
const FUZZ_HASH: u64 = 0x64b5_1126_b722_03cd;
const FUZZ_OPS: u64 = 239_362;
const FUZZ_FEEDBACKS: u64 = 107_712;
const FUZZ_ACCEPTED: u64 = 79_604;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

struct Hasher(u64);

impl Hasher {
    fn new() -> Self {
        Hasher(FNV_OFFSET)
    }
    fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.0 ^= x as u64;
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    fn u8(&mut self, v: u8) {
        self.bytes(&[v]);
    }
    fn b(&mut self, v: bool) {
        self.u8(v as u8);
    }
    fn u16(&mut self, v: u16) {
        self.bytes(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.bytes(&v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.bytes(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.bytes(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.bytes(&v.to_le_bytes());
    }
    fn f64(&mut self, v: f64) {
        self.bytes(&v.to_bits().to_le_bytes());
    }

    fn burst(&mut self, b: &PacketGroup) {
        self.b(b.valid);
        self.i64(b.first_sent_micros);
        self.i64(b.last_sent_micros);
        self.i64(b.first_arrival_micros);
        self.i64(b.last_arrival_micros);
    }

    fn scalars(&mut self, b: &Bwe) {
        self.u32(b.floor_bps);
        self.u32(b.ceiling_bps);
        self.u32(b.delay_based_bps);
        self.u32(b.loss_based_bps);
        self.u32(b.allowed_bps);
        self.u32(b.announced_bps);
        self.i64(b.announced_micros);
        self.u16(b.log.newest_seqno);
        self.b(b.log.any_sent);
        self.b(b.clock.started);
        self.i32(b.clock.last_raw);
        self.i64(b.clock.base_micros);
        self.burst(&b.detector.closed);
        self.burst(&b.detector.open);
        self.f64(b.detector.drift_millis);
        self.f64(b.detector.smoothed_millis);
        self.f64(b.detector.origin_millis);
        self.b(b.detector.has_origin);
        self.f64(b.detector.last_arrival_millis);
        self.f64(b.detector.prev_scaled_slope);
        self.f64(b.detector.threshold_millis);
        self.f64(b.detector.over_millis);
        self.i32(b.detector.over_count);
        self.u32(b.detector.samples_seen);
        for p in b.detector.points.iter().take(SLOPE_POINTS) {
            self.f64(p.arrival_millis);
            self.f64(p.delay_millis);
        }
        self.u64(b.detector.filled as u64);
        self.u64(b.detector.cursor as u64);
        self.u8(b.detector.verdict as u8);
        self.u8(b.phase as u8);
        self.i64(b.steered_micros);
        self.i64(b.congested_micros);
        self.i64(b.cut_micros);
        self.i64(b.newest_acked_send_micros);
        self.b(b.has_acked_send);
        self.b(b.cut_recently);
        self.b(b.was_app_idle);
        self.i64(b.idle_left_micros);
        self.i64(b.fast_ramp_until_micros);
        self.u64(b.delivered.cursor as u64);
        self.u64(b.delivered.filled as u64);
        self.f64(b.delivered_bps);
        self.f64(b.delivered_fast_bps);
        self.b(b.queue.tracking);
        self.i64(b.queue.low_now_micros);
        self.i64(b.queue.low_before_micros);
        self.i64(b.queue.window_began_micros);
        self.i64(b.queue.anchor_micros);
        self.i64(b.queue.shifted_micros);
        self.i64(b.queue.high_since_micros);
        self.f64(b.queue.delay_millis);
        self.u64(b.outgoing.cursor as u64);
        self.u64(b.outgoing.filled as u64);
        self.i64(b.outgoing_bucket_micros);
        self.f64(b.outgoing_bps);
        self.u32(b.loss.arrived);
        self.u32(b.loss.missing);
        self.i64(b.loss.window_began_micros);
        self.i64(b.loss.cut_micros);
        self.f64(b.loss.ratio);
        self.f64(b.path.latest_millis);
        self.f64(b.path.lowest_millis);
        self.f64(b.path.low_now_millis);
        self.f64(b.path.low_before_millis);
        self.i64(b.path.window_began_micros);
    }

    fn prober(&mut self, b: &Bwe) {
        let p = &b.probe;
        let c = &p.cluster;
        self.b(p.enabled);
        self.u8(p.phase as u8);
        self.u8(p.reason as u8);
        self.u32(c.target_bps);
        self.u32(c.base_bps);
        self.i64(c.began_micros);
        self.i64(c.ends_micros);
        self.b(c.has_packets);
        self.u16(c.first_seqno);
        self.u16(c.last_seqno);
        self.u32(c.packets);
        self.u32(c.sent_bytes);
        self.u32(c.padding_bytes);
        self.i64(c.first_sent_micros);
        self.i64(c.last_sent_micros);
        self.u32(c.last_sent_bytes);
        self.u32(c.resolved);
        self.u32(c.received);
        self.u32(c.lost);
        self.u32(c.received_bytes);
        self.b(c.has_arrival);
        self.i64(c.first_arrival_micros);
        self.u32(c.first_arrival_bytes);
        self.i64(c.last_arrival_micros);
        self.b(p.initial_done);
        self.u8(p.run_left);
        self.u32(p.next_target_bps);
        self.f64(p.budget_bytes);
        self.i64(p.budget_micros);
        self.u32(p.peak_bps);
        self.i64(p.peak_micros);
        self.b(p.recovery_armed);
        self.i64(p.idle_since_micros);
        self.b(p.motion_owed);
        self.i64(p.last_cluster_micros);
        self.u8(p.outcome as u8);
        self.u32(p.measured_bps);
        self.u32(p.raised_count);
        self.u32(p.unraised_count);
        self.u64(p.padding_total);
        self.i64(p.shield_until_micros);
    }

    fn full(&mut self, b: &Bwe) {
        self.scalars(b);
        for s in b.delivered.samples.iter().take(RATE_SAMPLES) {
            self.i64(s.at_micros);
            self.u32(s.bytes);
        }
        for s in b.outgoing.samples.iter().take(RATE_SAMPLES) {
            self.i64(s.at_micros);
            self.u32(s.bytes);
        }
        for s in b.log.slots.iter() {
            self.u16(s.seqno);
            self.u16(s.wire_bytes);
            self.b(s.valid);
            self.b(s.is_repair);
            self.u8(s.reported);
            self.i64(s.sent_micros);
        }
        for &w in b.log.counted.iter() {
            self.u64(w);
        }
    }
}

fn trace_traj(seed: u64, total_sec: f64, probing: bool) -> (u64, u64) {
    let fps = fps_for_seed(seed);
    let mut rng = traj_rng(seed);
    let mut sim = Sim::new(seed ^ 0xA5A5_A5A5, fps);
    sim.probing = probing;
    let mut net = initial_net();
    let mut cur_net = NetRegime::Clean;
    let mut _cur_src = SrcRegime::Active4k;
    let mut net_rem = 5.0;
    let mut src_rem = 5.0;
    let dt = (sim.frame_us as f64) / 1e6;
    let total_frames = (total_sec / dt) as i32;
    let mut h = Hasher::new();
    for _ in 0..total_frames {
        net_rem -= dt;
        if net_rem <= 0.0 {
            (cur_net, net_rem) = pick_net_regime(&mut rng, cur_net, &mut net);
        }
        src_rem -= dt;
        if src_rem <= 0.0 {
            (_cur_src, src_rem) = pick_src_regime(&mut rng, &mut net);
        }
        let _ = sim.step_frame(&net);
        h.scalars(&sim.bwe);
        if probing {
            h.prober(&sim.bwe);
        }
    }
    h.full(&sim.bwe);
    if probing {
        for s in sim.bwe.log.slots.iter() {
            h.b(s.is_padding);
        }
    }
    (h.0, total_frames as u64)
}

fn rnd(s: &mut u64, n: u32) -> u32 {
    (rng_next(s) % n as u64) as u32
}

fn pick_sym(st: &mut u64) -> u8 {
    let sr = rnd(st, 20);
    if sr < 11 {
        1
    } else if sr < 13 {
        2
    } else if sr < 19 {
        0
    } else {
        3
    }
}

#[derive(Default)]
struct FuzzStats {
    ops: u64,
    feedbacks: u64,
    accepted: u64,
}

fn fuzz_seq(k: u64, stats: &mut FuzzStats, pkt: &mut [u8], syms: &mut [u8], probing: bool) -> u64 {
    let mut st = k.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32_D192_ED03;
    let mut min_bps = 0u32;
    let mut max_bps = 0u32;
    if rnd(&mut st, 4) != 0 {
        min_bps = 100_000 + rnd(&mut st, 1_000_000);
    }
    if rnd(&mut st, 4) != 0 {
        max_bps = 500_000 + rnd(&mut st, 60_000_000);
    }
    let mut bwe = Bwe::new(min_bps, max_bps);
    let mut now: i64 = 1_000_000 + rnd(&mut st, 1_000_000) as i64;
    let mut next_seq = rnd(&mut st, 65536) as u16;
    let mut fb_seq = next_seq;
    let mut reft = rnd(&mut st, 1 << 24);
    let mut fb_cnt: u8 = 0;
    let nops = 20 + rnd(&mut st, 80);
    let mut h = Hasher::new();
    for _ in 0..nops {
        if probing && rnd(&mut st, 4) == 0 {
            // Probe padding as the caller sends it, at odd times and sizes.
            now += rnd(&mut st, 3000) as i64;
            let due = bwe.padding_due(now);
            let mut left = due;
            let mut sent = 0u32;
            while left > 0 && sent < 64 {
                let size: u16 = if rnd(&mut st, 16) == 0 {
                    rnd(&mut st, 65536) as u16
                } else {
                    (100 + rnd(&mut st, 1100)) as u16
                };
                bwe.on_padding_sent(next_seq, now, size);
                next_seq = next_seq.wrapping_add(1);
                left = left.saturating_sub(size as u32);
                sent += 1;
            }
            h.u8(7);
            h.u32(due);
            h.u32(sent);
            h.scalars(&bwe);
            h.prober(&bwe);
            stats.ops += 1;
        }
        let r = rnd(&mut st, 100);
        let mut rc: i32 = 0;
        let mut out: u32 = 0;
        let code: u8;
        if r < 40 {
            code = 1;
            let n = 1 + rnd(&mut st, 40);
            for _ in 0..n {
                now += rnd(&mut st, 2000) as i64;
                let size: u16 = if rnd(&mut st, 8) == 0 {
                    rnd(&mut st, 65536) as u16
                } else {
                    (200 + rnd(&mut st, 1100)) as u16
                };
                let rtx = rnd(&mut st, 10) == 0;
                bwe.on_packet_sent(next_seq, now, size, rtx);
                next_seq = next_seq.wrapping_add(1);
            }
        } else if r < 85 {
            code = 2;
            stats.feedbacks += 1;
            let mut base = fb_seq;
            if rnd(&mut st, 8) == 0 {
                base = base
                    .wrapping_add(rnd(&mut st, 200) as u16)
                    .wrapping_sub(100);
            }
            let span = next_seq.wrapping_sub(fb_seq);
            let count: u32 = if rnd(&mut st, 8) == 0 {
                rnd(&mut st, 5000)
            } else if span == 0 {
                1 + rnd(&mut st, 10)
            } else {
                1 + rnd(&mut st, if span < 4200 { span as u32 } else { 4200 })
            };
            if rnd(&mut st, 6) == 0 {
                reft = rnd(&mut st, 1 << 24);
            } else {
                reft = (reft + rnd(&mut st, 4)) & 0xFF_FFFF;
            }
            let mut pos = 0usize;
            let mut b0: u8 = 0x8F;
            if rnd(&mut st, 32) == 0 {
                b0 = rnd(&mut st, 256) as u8;
            }
            let want_pad = rnd(&mut st, 16) == 0;
            if want_pad {
                b0 |= 0x20;
            }
            let mut b1: u8 = 205;
            if rnd(&mut st, 32) == 0 {
                b1 = rnd(&mut st, 256) as u8;
            }
            pkt[0] = b0;
            pkt[1] = b1;
            pkt[2..12].fill(0);
            pos += 12;
            pkt[pos] = (base >> 8) as u8;
            pkt[pos + 1] = base as u8;
            pkt[pos + 2] = (count >> 8) as u8;
            pkt[pos + 3] = count as u8;
            pkt[pos + 4] = (reft >> 16) as u8;
            pkt[pos + 5] = (reft >> 8) as u8;
            pkt[pos + 6] = reft as u8;
            pkt[pos + 7] = fb_cnt;
            pos += 8;
            fb_cnt = fb_cnt.wrapping_add(1);
            let eff = count & 0xFFFF;
            let mut covered: u32 = 0;
            while covered < eff {
                let kind = rnd(&mut st, 3);
                let rem = eff - covered;
                if kind == 0 {
                    let lim = if rem < 8191 { rem } else { 8191 };
                    let mut run = 1 + rnd(&mut st, lim);
                    if rnd(&mut st, 50) == 0 {
                        run = 0;
                    }
                    let sym = pick_sym(&mut st);
                    let chunk = (((sym as u32) << 13) | run) as u16;
                    pkt[pos] = (chunk >> 8) as u8;
                    pkt[pos + 1] = chunk as u8;
                    pos += 2;
                    if run == 0 {
                        break;
                    }
                    for _ in 0..run {
                        syms[covered as usize] = sym;
                        covered += 1;
                    }
                } else if kind == 1 {
                    let mut chunk: u16 = 0x8000;
                    for bit in (0..=13).rev() {
                        let sym: u8 = if rnd(&mut st, 4) == 0 { 0 } else { 1 };
                        chunk |= (sym as u16) << bit;
                        if covered < eff {
                            syms[covered as usize] = sym;
                            covered += 1;
                        }
                    }
                    pkt[pos] = (chunk >> 8) as u8;
                    pkt[pos + 1] = chunk as u8;
                    pos += 2;
                } else {
                    let mut chunk: u16 = 0xC000;
                    let mut shift: i32 = 12;
                    while shift >= 0 {
                        let sym = pick_sym(&mut st);
                        chunk |= (sym as u16) << shift;
                        if covered < eff {
                            syms[covered as usize] = sym;
                            covered += 1;
                        }
                        shift -= 2;
                    }
                    pkt[pos] = (chunk >> 8) as u8;
                    pkt[pos + 1] = chunk as u8;
                    pos += 2;
                }
            }
            for &sym in syms.iter().take(covered as usize) {
                if sym == 1 {
                    pkt[pos] = rnd(&mut st, 256) as u8;
                    pos += 1;
                } else if sym == 2 {
                    let d: u16 = if rnd(&mut st, 4) == 0 {
                        rnd(&mut st, 65536) as u16
                    } else {
                        ((rnd(&mut st, 4001) as i32 - 2000) as i16) as u16
                    };
                    pkt[pos] = (d >> 8) as u8;
                    pkt[pos + 1] = d as u8;
                    pos += 2;
                }
            }
            while (pos & 3) != 0 {
                pkt[pos] = 0;
                pos += 1;
            }
            if want_pad {
                let p = 1 + rnd(&mut st, 8);
                for _ in 0..p {
                    pkt[pos] = 0;
                    pos += 1;
                }
                let mut last = p as u8;
                if rnd(&mut st, 8) == 0 {
                    last = rnd(&mut st, 256) as u8;
                }
                pkt[pos - 1] = last;
            }
            let mut len = pos;
            if rnd(&mut st, 10) == 0 {
                len = rnd(&mut st, pos as u32 + 1) as usize;
            }
            if rnd(&mut st, 10) == 0 && len > 0 {
                let at = rnd(&mut st, len as u32) as usize;
                let x = rnd(&mut st, 256) as u8;
                pkt[at] ^= x;
            }
            let rx_now = now + rnd(&mut st, 80000) as i64;
            rc = match bwe.on_twcc_feedback(&pkt[..len], rx_now) {
                Ok(Some(bps)) => {
                    out = bps;
                    1
                }
                Ok(None) => 0,
                Err(_) => -1,
            };
            if rc >= 0 {
                stats.accepted += 1;
            }
            now = rx_now;
            if rnd(&mut st, 4) != 0 {
                fb_seq = base.wrapping_add(count as u16);
            }
        } else if r < 92 {
            code = 3;
            let kind = rnd(&mut st, 12);
            let rtt = match kind {
                0 => 0.0,
                1 => -5.0,
                2 => f64::NAN,
                3 => f64::INFINITY,
                _ => rnd(&mut st, 300_000) as f64 / 1000.0,
            };
            now += rnd(&mut st, 1_000_000) as i64;
            bwe.on_rtt(rtt, now);
        } else if r < 96 {
            code = 4;
            let rtt = rnd(&mut st, 40000) as f64 / 1000.0;
            if let Some(bps) = bwe.on_initial_rtt(rtt) {
                rc = 1;
                out = bps;
            }
        } else if r < 98 {
            code = 5;
            let mut lo = 0u32;
            let mut hi = 0u32;
            if rnd(&mut st, 3) != 0 {
                lo = 100_000 + rnd(&mut st, 2_000_000);
            }
            if rnd(&mut st, 3) != 0 {
                hi = 300_000 + rnd(&mut st, 40_000_000);
            }
            bwe.set_limits(lo, hi);
        } else {
            code = 6;
            now += rnd(&mut st, 3_000_000) as i64;
        }
        h.u8(code);
        h.i32(rc);
        h.u32(out);
        h.scalars(&bwe);
    }
    h.full(&bwe);
    if probing {
        h.prober(&bwe);
        for s in bwe.log.slots.iter() {
            h.b(s.is_padding);
        }
    }
    stats.ops += nops as u64;
    h.0
}

#[test]
fn chaos_trajectories_known_digest() {
    let mut all = Hasher::new();
    let mut frames = 0u64;
    for seed in 1..=200u64 {
        let (h, n) = trace_traj(seed, 45.0, false);
        frames += n;
        all.u64(h);
    }
    assert_eq!(frames, TRAJ_FRAMES);
    assert_eq!(all.0, TRAJ_HASH, "trajectory digest {:#018x}", all.0);
}

#[test]
fn probed_chaos_trajectories_known_digest() {
    let mut all = Hasher::new();
    let mut frames = 0u64;
    for seed in 1..=200u64 {
        let (h, n) = trace_traj(seed, 45.0, true);
        frames += n;
        all.u64(h);
    }
    assert_eq!(frames, TRAJ_FRAMES);
    assert_eq!(
        all.0, PROBED_TRAJ_HASH,
        "probed trajectory digest {:#018x}",
        all.0
    );
}

#[test]
fn random_call_sequences_known_digest() {
    let mut all = Hasher::new();
    let mut stats = FuzzStats::default();
    let mut pkt = vec![0u8; 32768];
    let mut syms = vec![0u8; 8192];
    for k in 1..=4000u64 {
        let h = fuzz_seq(k, &mut stats, &mut pkt, &mut syms, false);
        all.u64(h);
    }
    assert_eq!(stats.ops, FUZZ_OPS);
    assert_eq!(stats.feedbacks, FUZZ_FEEDBACKS);
    assert_eq!(stats.accepted, FUZZ_ACCEPTED);
    assert_eq!(all.0, FUZZ_HASH, "fuzz digest {:#018x}", all.0);
}

#[test]
fn probed_random_call_sequences_known_digest() {
    let mut all = Hasher::new();
    let mut stats = FuzzStats::default();
    let mut pkt = vec![0u8; 32768];
    let mut syms = vec![0u8; 8192];
    for k in 1..=4000u64 {
        let h = fuzz_seq(k, &mut stats, &mut pkt, &mut syms, true);
        all.u64(h);
    }
    assert_eq!(
        (stats.ops, stats.feedbacks, stats.accepted),
        PROBED_FUZZ_COUNTS
    );
    assert_eq!(
        all.0, PROBED_FUZZ_HASH,
        "probed fuzz digest {:#018x}",
        all.0
    );
}
