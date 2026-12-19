//! Randomised chaos trajectories: 200 seeds x 45 s across 30/60/120 fps, checking
//! utilisation, idle-collapse, queue-runaway, loss-backoff and liveness invariants.

mod common;

use common::sim::{
    fps_for_seed, initial_net, pick_net_regime, pick_src_regime, traj_rng, NetRegime, Sim,
    SrcRegime,
};

const DEFAULT_NUM_SEEDS: u64 = 200;
const DEFAULT_TRAJ_SEC: f64 = 45.0;

fn tag(prev_net: NetRegime, cur_net: NetRegime, prev_src: SrcRegime, cur_src: SrcRegime) -> String {
    format!(
        "[{}->{} / {}->{}]",
        prev_net.name(),
        cur_net.name(),
        prev_src.name(),
        cur_src.name()
    )
}

fn run_trajectory(seed: u64, total_sec: f64, probing: bool) -> bool {
    let fps = fps_for_seed(seed);
    let mut rng = traj_rng(seed);

    let mut sim = Sim::new(seed ^ 0xA5A5_A5A5, fps);
    sim.probing = probing;

    let mut net = initial_net();
    let mut cur_net = NetRegime::Clean;
    let mut prev_net = NetRegime::Clean;
    let mut cur_src = SrcRegime::Active4k;
    let mut prev_src = SrcRegime::Active4k;
    let mut net_rem = 5.0;
    let mut src_rem = 5.0;

    let mut clean_active_s = 0.0;
    let mut q_high_s = 0.0;
    let mut heavy_loss_s = 0.0;
    let mut heavy_loss_start_tgt: u32 = 0;
    let mut needs_liveness = false;
    let mut liveness_clean_s = 0.0;
    let mut uncongested_idle_s = 0.0;
    let mut uncongested_entry_tgt: u32 = 0;

    let dt = (sim.frame_us as f64) / 1e6;
    let total_frames = (total_sec / dt) as i32;

    for f in 0..total_frames {
        let t_s = f as f64 * dt;

        net_rem -= dt;
        if net_rem <= 0.0 {
            prev_net = cur_net;
            (cur_net, net_rem) = pick_net_regime(&mut rng, cur_net, &mut net);
            clean_active_s = 0.0;
            heavy_loss_s = 0.0;
            uncongested_idle_s = 0.0;
        }
        src_rem -= dt;
        if src_rem <= 0.0 {
            prev_src = cur_src;
            (cur_src, src_rem) = pick_src_regime(&mut rng, &mut net);
            uncongested_idle_s = 0.0;
        }

        let smp = sim.step_frame(&net);

        // Invariant 1a: utilisation, no starvation in clean active windows.
        let is_clean_active = !net.blackout
            && net.loss_rate < 0.02
            && net.wifi_jitter_period_ms == 0.0
            && net.cap_bps >= 12e6
            && net.demand_bps >= 10e6;
        if is_clean_active {
            clean_active_s += dt;
            let goal = 0.50
                * (if net.cap_bps < net.demand_bps {
                    net.cap_bps
                } else {
                    net.demand_bps
                });
            if clean_active_s >= 9.0 && (smp.target_bps as f64) < goal {
                eprintln!(
                    "[FAIL] seed={} fps={} t={:.2}s INV1_NO_STARVATION_UTIL {} tgt={:.2}M < goal={:.2}M after {:.1}s (cap={:.1}M dem={:.1}M fill={:.2})",
                    seed, fps, t_s, tag(prev_net, cur_net, prev_src, cur_src), smp.target_bps as f64 / 1e6, goal / 1e6, clean_active_s,
                    net.cap_bps / 1e6, net.demand_bps / 1e6, net.vbr_fill
                );
                return false;
            }
        } else {
            clean_active_s = 0.0;
        }

        // Invariant 1b: no uncongested idle/semi-idle starvation collapse.
        let is_uncongested_alr = !net.blackout
            && net.loss_rate < 0.02
            && smp.queue_ms < 25.0
            && net.cap_bps >= 15e6
            && (cur_src == SrcRegime::DeepIdle
                || (cur_src == SrcRegime::SemiIdle4k && cur_net == NetRegime::WifiJitter));
        if is_uncongested_alr {
            let prev_idle_s = uncongested_idle_s;
            uncongested_idle_s += dt;
            if prev_idle_s < 1.0 && uncongested_idle_s >= 1.0 {
                uncongested_entry_tgt = smp.target_bps;
            }
            if uncongested_idle_s >= 1.0
                && uncongested_entry_tgt >= 10_000_000
                && smp.target_bps < 3_500_000
            {
                eprintln!(
                    "[FAIL] seed={} fps={} t={:.2}s INV1_IDLE_COLLAPSE {} entry={:.2}M -> tgt={:.2}M (q={:.1}ms dem={:.2}M stall={:.0}ms)",
                    seed, fps, t_s, tag(prev_net, cur_net, prev_src, cur_src), uncongested_entry_tgt as f64 / 1e6,
                    smp.target_bps as f64 / 1e6, smp.queue_ms, net.demand_bps / 1e6,
                    net.wifi_jitter_stall_ms
                );
                return false;
            }
        } else {
            uncongested_idle_s = 0.0;
        }

        // Invariant 2a: no queue runaway.
        if !net.blackout && smp.queue_ms > 700.0 && smp.target_bps > 350_000 {
            q_high_s += dt;
            if q_high_s >= 4.0 {
                eprintln!(
                    "[FAIL] seed={} fps={} t={:.2}s INV2_QUEUE_RUNAWAY {} q={:.1}ms >700ms for {:.1}s (cap={:.2}M sent={:.2}M tgt={:.2}M)",
                    seed, fps, t_s, tag(prev_net, cur_net, prev_src, cur_src), smp.queue_ms, q_high_s, net.cap_bps / 1e6,
                    smp.sent_bps / 1e6, smp.target_bps as f64 / 1e6
                );
                return false;
            }
        } else {
            q_high_s = 0.0;
        }

        // Invariant 2b: loss-based congestion response.
        if !net.blackout && net.loss_rate >= 0.15 && smp.sent_bps >= 1.5e6 {
            if heavy_loss_s == 0.0 {
                heavy_loss_start_tgt = smp.target_bps;
            }
            heavy_loss_s += dt;
            if heavy_loss_s >= 3.5
                && heavy_loss_start_tgt >= 6_000_000
                && smp.target_bps > (0.85 * (heavy_loss_start_tgt as f64)) as u32
            {
                eprintln!(
                    "[FAIL] seed={} fps={} t={:.2}s INV2_NO_LOSS_BACKOFF {} loss={:.0}% for {:.1}s: {:.2}M -> {:.2}M (sent={:.2}M)",
                    seed, fps, t_s, tag(prev_net, cur_net, prev_src, cur_src), net.loss_rate * 100.0, heavy_loss_s,
                    heavy_loss_start_tgt as f64 / 1e6, smp.target_bps as f64 / 1e6,
                    smp.sent_bps / 1e6
                );
                return false;
            }
        } else {
            heavy_loss_s = 0.0;
        }

        // Invariant 3: liveness and recovery after blackout, heavy loss or a trough.
        if net.blackout || net.loss_rate >= 0.15 || smp.target_bps < 2_000_000 {
            needs_liveness = true;
            liveness_clean_s = 0.0;
        } else if needs_liveness && is_clean_active {
            liveness_clean_s += dt;
            let goal = 0.50
                * (if net.cap_bps < net.demand_bps {
                    net.cap_bps
                } else {
                    net.demand_bps
                });
            if (smp.target_bps as f64) >= goal {
                needs_liveness = false;
                liveness_clean_s = 0.0;
            } else if liveness_clean_s >= 10.0 {
                eprintln!(
                    "[FAIL] seed={} fps={} t={:.2}s INV3_NO_LIVENESS {} tgt={:.2}M < goal={:.2}M after {:.1}s clean",
                    seed, fps, t_s, tag(prev_net, cur_net, prev_src, cur_src), smp.target_bps as f64 / 1e6, goal / 1e6,
                    liveness_clean_s
                );
                return false;
            }
        } else {
            liveness_clean_s = 0.0;
        }
    }
    true
}

fn run_all(probing: bool) -> u64 {
    let num_seeds = DEFAULT_NUM_SEEDS;
    let mut failed = 0u64;
    for seed in 1..=num_seeds {
        if !run_trajectory(seed, DEFAULT_TRAJ_SEC, probing) {
            failed += 1;
        }
    }
    println!(
        "bwe_chaos (probing {}): {}/{} PASS ({:.1} sim-min across 30/60/120 fps)",
        if probing { "on" } else { "off" },
        num_seeds - failed,
        num_seeds,
        (num_seeds as f64 * DEFAULT_TRAJ_SEC) / 60.0
    );
    failed
}

#[test]
fn bwe_chaos_trajectories() {
    assert_eq!(run_all(false), 0);
}

#[test]
fn bwe_chaos_trajectories_with_probing() {
    assert_eq!(run_all(true), 0);
}
