use super::*;
use std::sync::atomic::AtomicU64;
use std::time::Instant;

#[test]
fn clock_functions_follow_the_pacing_rules() {
    assert!(!bitrate_dropped(0, 0));
    assert!(!bitrate_dropped(100_000_000, 95_000_001));
    assert!(bitrate_dropped(100_000_000, 95_000_000));

    let mut clock = PacerClock::default();
    let start: u64 = 10_000_000_000;
    let second: u64 = 1_000_000_000;
    let chunk: u64 = 65536;
    let mut cap = congest(&mut clock, 0, start);
    assert_eq!(cap, 2 * 1024 * 1024);
    assert_eq!(congest(&mut clock, cap, start + second / 2 - 1), cap);
    cap = congest(&mut clock, cap, start + second / 2);
    assert_eq!(cap, 1024 * 1024);

    let last = start + second;
    cap = congest(&mut clock, cap, last);
    assert_eq!(cap, 512 * 1024);
    assert_eq!(
        reserve(&mut clock, &mut cap, last, chunk),
        last + 105_000_000
    );
    assert_eq!(
        reserve(&mut clock, &mut cap, last, chunk),
        last + 230_000_000
    );

    reserve(&mut clock, &mut cap, last + 2 * second - 1, chunk);
    assert_eq!(cap, 512 * 1024);
    reserve(&mut clock, &mut cap, last + 2 * second, chunk);
    assert_eq!(cap, 768 * 1024);
    assert_eq!(reserve(&mut clock, &mut cap, last + 60 * second, chunk), 0);
    assert_eq!(cap, 0);
}

#[test]
fn transfer_pacer_state_machine() {
    let clock = Arc::new(AtomicU64::new(10_000_000_000));
    let c = clock.clone();
    let pacer = TransferPacer::with_clock(move || c.load(Ordering::SeqCst));
    let advance = |ns: u64| {
        clock.fetch_add(ns, Ordering::SeqCst);
    };

    assert_eq!(pacer.ceiling(), 0);
    assert_eq!(pacer.wait_for(65536), 0);
    pacer.note_congestion();
    assert_eq!(pacer.ceiling(), 0);
    assert_eq!(pacer.wait_for(65536), 0);

    pacer.session_started();
    assert_eq!(pacer.ceiling(), 0);
    assert_eq!(pacer.wait_for(65536), 0);

    pacer.note_congestion();
    assert_eq!(pacer.ceiling(), TransferPacer::YIELD_START_BPS);

    advance(100_000_000);
    pacer.note_congestion();
    assert_eq!(pacer.ceiling(), TransferPacer::YIELD_START_BPS);
    advance(399_000_000);
    pacer.note_congestion();
    assert_eq!(pacer.ceiling(), TransferPacer::YIELD_START_BPS);

    advance(1_000_000);
    pacer.note_congestion();
    assert_eq!(pacer.ceiling(), 1024 * 1024);

    advance(500_000_000);
    pacer.note_congestion();
    assert_eq!(pacer.ceiling(), TransferPacer::LOWEST_CEILING_BPS);

    advance(500_000_000);
    pacer.note_congestion();
    assert_eq!(pacer.ceiling(), TransferPacer::LOWEST_CEILING_BPS);

    let d1 = pacer.wait_for(65536);
    let d2 = pacer.wait_for(65536);
    let d3 = pacer.wait_for(65536);
    assert!(d1 > 0);
    assert!(d2 > d1);
    assert!(d3 > TransferPacer::LONGEST_NAP_NS);

    advance(1_900_000_000);
    let _ = pacer.wait_for(1);
    assert_eq!(pacer.ceiling(), TransferPacer::LOWEST_CEILING_BPS);

    advance(100_000_000);
    let _ = pacer.wait_for(1);
    assert_eq!(pacer.ceiling(), (TransferPacer::LOWEST_CEILING_BPS * 3) / 2);

    let mut old_ceiling = pacer.ceiling();
    let mut steps = 0;
    while pacer.ceiling() > 0 && steps < 30 {
        advance(TransferPacer::YIELD_STEP_NS);
        let delay = pacer.wait_for(1);
        let raised_ceiling = pacer.ceiling();
        if raised_ceiling == 0 {
            assert_eq!(delay, 0);
        } else {
            assert!(raised_ceiling > old_ceiling);
            old_ceiling = raised_ceiling;
        }
        steps += 1;
    }
    assert_eq!(pacer.ceiling(), 0);
    assert_eq!(pacer.wait_for(65536), 0);

    pacer.note_congestion();
    advance(500_000_000);
    pacer.note_congestion();
    advance(500_000_000);
    pacer.note_congestion();
    assert_eq!(pacer.ceiling(), TransferPacer::LOWEST_CEILING_BPS);
    advance(60_000_000_000);
    assert_eq!(pacer.slot_deadline(65536), 0);
    assert_eq!(pacer.ceiling(), 0);

    pacer.note_congestion();
    assert_eq!(pacer.ceiling(), TransferPacer::YIELD_START_BPS);
    pacer.session_started();
    pacer.session_ended();
    assert_eq!(pacer.ceiling(), TransferPacer::YIELD_START_BPS);
    pacer.session_ended();
    assert_eq!(pacer.ceiling(), 0);
    assert_eq!(pacer.wait_for(65536), 0);

    pacer.session_ended();
    pacer.note_congestion();
    assert_eq!(pacer.ceiling(), 0);
}

#[test]
fn eight_concurrent_streams_respect_floor_cap() {
    let offset = Arc::new(AtomicU64::new(0));
    let o = offset.clone();
    let pacer = Arc::new(TransferPacer::with_clock(move || {
        uptime_ns().wrapping_add(o.load(Ordering::SeqCst))
    }));
    pacer.session_started();
    pacer.note_congestion();
    offset.fetch_add(TransferPacer::CUT_HOLD_NS, Ordering::SeqCst);
    pacer.note_congestion();
    offset.fetch_add(TransferPacer::CUT_HOLD_NS, Ordering::SeqCst);
    pacer.note_congestion();
    assert_eq!(pacer.ceiling(), TransferPacer::LOWEST_CEILING_BPS);

    let streams = 8;
    let pieces_each = 2;
    let piece_len = 64 * 1024;
    let bytes_overall = streams * pieces_each * piece_len;
    let start = Instant::now();
    let workers: Vec<_> = (0..streams)
        .map(|_| {
            let pacer = pacer.clone();
            std::thread::spawn(move || {
                for _ in 0..pieces_each {
                    pacer.pace(piece_len, None).ok();
                }
            })
        })
        .collect();
    for worker in workers {
        worker.join().ok();
    }
    let elapsed = start.elapsed().as_secs_f64();
    let combined_kib = (bytes_overall as f64 / 1024.0) / elapsed.max(0.0001);
    assert!(elapsed > 1.6, "elapsed {elapsed}");
    assert!(combined_kib < 650.0, "aggregate {combined_kib}");
}

#[test]
fn cancelled_pace_returns_quickly() {
    let pacer = TransferPacer::new();
    pacer.session_started();
    pacer.note_congestion();
    let _ = pacer.wait_for(8 * 1024 * 1024);
    let flag = AtomicBool::new(true);
    let start = Instant::now();
    assert_eq!(pacer.pace(65536, Some(&flag)), Err(Cancelled));
    assert!(start.elapsed() < Duration::from_millis(100));
}
