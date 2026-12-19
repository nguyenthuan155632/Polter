//! Ramp-up and recovery scenarios on the network simulator, each run with probing off and on.
//!
//! `cargo test --release --test ramp -- --nocapture` prints the table of measured times.

mod common;

use common::sim::{Sim, SimNet};
use polter_bwe::Bwe;

const FPS: i32 = 60;

/// What one scenario run measured.
#[derive(Clone, Copy, Debug, Default)]
struct Run {
    /// Seconds from the start (or from the event) until the target reached the goal, or
    /// `f64::INFINITY` when it never did.
    reach_s: f64,
    /// Target at the end of the run, bits per second.
    end_bps: u32,
    /// Highest bottleneck queue seen, ms.
    peak_queue_ms: f64,
    /// Padding bytes sent over the run.
    padding: u64,
    /// Padding bytes sent before the event of the scenario (or over the first 10 s).
    padding_early: u64,
    /// Clusters that raised the estimate / did not.
    raised: u32,
    unraised: u32,
    /// Lowest target after the event.
    low_bps: u32,
}

fn net(cap_bps: f64, one_way_ms: f64, demand_bps: f64) -> SimNet {
    SimNet {
        cap_bps,
        prop_one_way_ms: one_way_ms,
        queue_max_ms: 1500.0,
        demand_bps,
        vbr_fill: 0.75,
        ..SimNet::default()
    }
}

fn sim(seed: u64, floor_bps: u32, ceiling_bps: u32, probing: bool) -> Sim {
    let mut s = Sim::new(seed, FPS);
    s.bwe = Bwe::new(floor_bps, ceiling_bps);
    s.probing = probing;
    s
}

/// Runs `secs` of simulated time; `shape(t, net)` may change the network at time `t`
/// (seconds). Returns the measurements, with `reach_s` counted from `from_s`.
fn drive(
    s: &mut Sim,
    base: SimNet,
    secs: f64,
    from_s: f64,
    goal_bps: u32,
    shape: &dyn Fn(f64, &mut SimNet),
) -> Run {
    let mut n = base;
    let frames = (secs * FPS as f64) as i64;
    let mut r = Run {
        reach_s: f64::INFINITY,
        low_bps: u32::MAX,
        ..Run::default()
    };
    for f in 0..frames {
        let t = f as f64 / FPS as f64;
        shape(t, &mut n);
        let smp = s.step_frame(&n);
        if smp.queue_ms > r.peak_queue_ms {
            r.peak_queue_ms = smp.queue_ms;
        }
        if t < from_s.max(10.0) && t < from_s + 10.0 {
            r.padding_early += smp.padding_bytes as u64;
        }
        if t >= from_s {
            if smp.target_bps < r.low_bps {
                r.low_bps = smp.target_bps;
            }
            if r.reach_s.is_infinite() && smp.target_bps >= goal_bps {
                r.reach_s = t - from_s;
            }
        }
    }
    r.end_bps = s.bwe.allowed_bps;
    r.padding = s.padding_total;
    r.raised = s.bwe.probe.raised_count;
    r.unraised = s.bwe.probe.unraised_count;
    r
}

/// Clean link: time from the start to `goal_bps`.
fn clean(cap_bps: f64, ceiling_bps: u32, one_way_ms: f64, goal_bps: u32, probing: bool) -> Run {
    let mut s = sim(7, 300_000, ceiling_bps, probing);
    if one_way_ms < 10.0 {
        let _ = s.bwe.on_initial_rtt(2.0 * one_way_ms);
    }
    drive(
        &mut s,
        net(cap_bps, one_way_ms, 40e6),
        20.0,
        0.0,
        goal_bps,
        &|_, _| {},
    )
}

/// Steady on 50 Mbps, a 3 s dip to 2 Mbps at 15 s, then 50 Mbps again: time from the end
/// of the dip back to 20 Mbps.
fn dip(probing: bool) -> Run {
    let mut s = sim(11, 300_000, 25_000_000, probing);
    drive(
        &mut s,
        net(50e6, 20.0, 40e6),
        40.0,
        18.0,
        20_000_000,
        &|t, n| n.cap_bps = if (15.0..18.0).contains(&t) { 2e6 } else { 50e6 },
    )
}

/// 10 s of a still screen (200 kbps), then motion: time from the motion to 20 Mbps.
fn idle_then_motion(probing: bool) -> Run {
    let mut s = sim(13, 300_000, 25_000_000, probing);
    drive(
        &mut s,
        net(50e6, 20.0, 200e3),
        25.0,
        10.0,
        20_000_000,
        &|t, n| n.demand_bps = if t < 10.0 { 200e3 } else { 40e6 },
    )
}

/// 8 Mbps while active for 10 s, then a still screen for 10 s while the link grows to
/// 50 Mbps, then motion: time from the motion to 20 Mbps.
fn grown_while_still(probing: bool) -> Run {
    let mut s = sim(47, 300_000, 25_000_000, probing);
    drive(
        &mut s,
        net(8e6, 20.0, 40e6),
        35.0,
        20.0,
        20_000_000,
        &|t, n| {
            n.cap_bps = if t < 10.0 { 8e6 } else { 50e6 };
            n.demand_bps = if (10.0..20.0).contains(&t) {
                200e3
            } else {
                40e6
            };
        },
    )
}

/// 50 Mbps with 2% random loss: time from the start to 20 Mbps.
fn lossy(probing: bool) -> Run {
    let mut s = sim(17, 300_000, 25_000_000, probing);
    let mut n = net(50e6, 20.0, 40e6);
    n.loss_rate = 0.02;
    drive(&mut s, n, 30.0, 0.0, 20_000_000, &|_, _| {})
}

/// 50 Mbps; 42 Mbps of cross traffic from 15 s to 30 s: start ramp time to 20 Mbps, and the
/// queue and target while the cross traffic runs.
fn cross(probing: bool) -> (Run, Run) {
    let mut s = sim(19, 300_000, 25_000_000, probing);
    let start = drive(
        &mut s,
        net(50e6, 20.0, 40e6),
        15.0,
        0.0,
        20_000_000,
        &|_, _| {},
    );
    let mut n = net(50e6, 20.0, 40e6);
    n.cross_bps = 42e6;
    let during = drive(&mut s, n, 15.0, 5.0, 0, &|_, _| {});
    (start, during)
}

fn secs(v: f64) -> String {
    if v.is_finite() {
        format!("{:6.2} s", v)
    } else {
        "  never ".to_string()
    }
}

fn row(name: &str, off: &Run, on: &Run) {
    println!(
        "{:<42} {}  {}   end {:5.1}/{:5.1} M  q {:5.0}/{:5.0} ms  pad {:7} B  ok/no {}/{}",
        name,
        secs(off.reach_s),
        secs(on.reach_s),
        off.end_bps as f64 / 1e6,
        on.end_bps as f64 / 1e6,
        off.peak_queue_ms,
        on.peak_queue_ms,
        on.padding,
        on.raised,
        on.unraised
    );
}

#[test]
fn ramp_table() {
    println!(
        "{:<42} {:>8}  {:>8}",
        "scenario (reach time: probing off, on)", "off", "on"
    );
    let both = |f: &dyn Fn(bool) -> Run| (f(false), f(true));

    let (a, b) = both(&|p| clean(50e6, 25_000_000, 20.0, 20_000_000, p));
    row("50 Mbps, 40 ms RTT, cap 25: start -> 20 M", &a, &b);
    assert!(b.reach_s < a.reach_s);
    assert!(b.reach_s <= 1.0, "50 Mbps start ramp took {} s", b.reach_s);

    let (a, b) = both(&|p| clean(50e6, 50_000_000, 20.0, 40_000_000, p));
    row("50 Mbps, 40 ms RTT, cap 50: start -> 40 M", &a, &b);
    assert!(b.reach_s < a.reach_s);

    let (a, b) = both(&|p| clean(50e6, 25_000_000, 2.0, 20_000_000, p));
    row("50 Mbps, 4 ms RTT (LAN start): -> 20 M", &a, &b);
    assert!(b.reach_s <= a.reach_s);

    let (a, b) = both(&|p| clean(10e6, 25_000_000, 20.0, 7_000_000, p));
    row("10 Mbps, 40 ms RTT: start -> 7 M", &a, &b);
    assert!(b.reach_s < a.reach_s);
    assert!(b.peak_queue_ms <= a.peak_queue_ms + 50.0);

    let (a, b) = both(&|p| clean(3e6, 25_000_000, 20.0, 2_000_000, p));
    row("3 Mbps, 40 ms RTT: start -> 2 M", &a, &b);
    assert!(
        b.raised == 0,
        "a probe raised the estimate on a 3 Mbps link"
    );
    assert!(b.end_bps <= 3_000_000);
    assert!(b.peak_queue_ms <= a.peak_queue_ms + 100.0);

    let (a, b) = both(&lossy);
    row("50 Mbps, 2% loss: start -> 20 M", &a, &b);
    assert!(b.reach_s < a.reach_s);

    let (a, b) = both(&dip);
    row("50 Mbps, 3 s dip to 2 M: recover -> 20 M", &a, &b);
    assert!(b.reach_s < a.reach_s);

    let (a, b) = both(&idle_then_motion);
    row("10 s still screen, then motion -> 20 M", &a, &b);
    assert!(b.reach_s <= a.reach_s);

    let (a, b) = both(&grown_while_still);
    row("8 M active, still while link -> 50 M, motion", &a, &b);
    assert!(b.reach_s < a.reach_s);

    let ((a, ac), (b, bc)) = (cross(false), cross(true));
    row("50 Mbps, cross traffic later: start -> 20 M", &a, &b);
    row("  then 42 M cross traffic (last 10 s)", &ac, &bc);
    assert!(b.reach_s < a.reach_s);
    assert!(bc.end_bps <= 16_000_000, "estimate ignores cross traffic");
    assert!(bc.peak_queue_ms < ac.peak_queue_ms + 100.0);
}

/// Viewer Saver mode caps at 3 Mbps, below the 4 Mbps start: nothing is ever probed.
#[test]
fn low_cap_never_probes() {
    let mut s = sim(23, 300_000, 3_000_000, true);
    let r = drive(
        &mut s,
        net(50e6, 20.0, 40e6),
        30.0,
        0.0,
        3_000_000,
        &|_, _| {},
    );
    assert_eq!(r.padding, 0);
    assert_eq!(r.end_bps, 3_000_000);

    // A dip below the cap is probed back to the cap at most.
    let mut s = sim(29, 300_000, 3_000_000, true);
    let r = drive(
        &mut s,
        net(50e6, 20.0, 40e6),
        30.0,
        0.0,
        3_000_000,
        &|t, n| n.cap_bps = if (5.0..8.0).contains(&t) { 1e6 } else { 50e6 },
    );
    assert!(s.bwe.probe.cluster.target_bps <= 3_000_000);
    assert!(r.end_bps <= 3_000_000);
}

/// A fixed benchmark rate (floor = ceiling) never probes.
#[test]
fn fixed_rate_never_probes() {
    let mut s = sim(31, 6_000_000, 6_000_000, true);
    let r = drive(
        &mut s,
        net(50e6, 20.0, 40e6),
        20.0,
        0.0,
        6_000_000,
        &|_, _| {},
    );
    assert_eq!(r.padding, 0);
    assert_eq!(r.end_bps, 6_000_000);
}

/// Padding spent at the start of a session and per minute afterwards.
#[test]
fn padding_overhead() {
    // Active session on 50 Mbps, ceiling 25 Mbps.
    let mut s = sim(37, 300_000, 25_000_000, true);
    let r = drive(&mut s, net(50e6, 20.0, 40e6), 70.0, 0.0, 0, &|_, _| {});
    let start = r.padding_early;
    let steady = r.padding - start;
    println!(
        "active 50 Mbps: start {} B, then {} B over 60 s",
        start, steady
    );

    // Alternating still screen and motion every 10 s on 50 Mbps.
    let mut s = sim(41, 300_000, 25_000_000, true);
    let r = drive(&mut s, net(50e6, 20.0, 40e6), 70.0, 0.0, 0, &|t, n| {
        n.demand_bps = if ((t / 10.0) as i64) % 2 == 0 {
            40e6
        } else {
            200e3
        };
    });
    let alt_steady = r.padding - r.padding_early;
    println!(
        "alternating still/motion: start {} B, then {} B over 60 s",
        r.padding_early, alt_steady
    );

    // A link that keeps dipping: 3 s at 2 Mbps every 10 s; the second minute is counted.
    let mut s = sim(43, 300_000, 25_000_000, true);
    let _ = drive(&mut s, net(50e6, 20.0, 40e6), 60.0, 0.0, 0, &|t, n| {
        n.cap_bps = if t >= 10.0 && (t % 10.0) < 3.0 {
            2e6
        } else {
            50e6
        };
    });
    let before = s.padding_total;
    let _ = drive(&mut s, net(50e6, 20.0, 40e6), 60.0, 0.0, 0, &|t, n| {
        n.cap_bps = if (t % 10.0) < 3.0 { 2e6 } else { 50e6 };
    });
    let dip_steady = s.padding_total - before;
    println!("dipping link, second minute: {} B", dip_steady);

    assert!(start <= 300_000);
    assert!(steady <= 210_000);
    assert!(alt_steady <= 210_000);
    // The budget refills at 200 kB a minute.
    assert!(dip_steady <= 210_000);
}
