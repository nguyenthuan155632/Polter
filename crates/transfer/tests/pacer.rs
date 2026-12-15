//! The shared pacer as seen through this crate's re-export.

use std::sync::atomic::AtomicBool;
use std::time::Instant;

use polter_transfer::pacer::{congest, reserve, PacerClock, MAX_BURST_NS, MAX_WAIT_NS};
use polter_transfer::TransferPacer;

#[test]
fn congest_ignores_clock_going_backwards() {
    let mut clock = PacerClock::default();
    let cap = congest(&mut clock, 0, 5_000_000_000);
    assert_eq!(congest(&mut clock, cap, 4_000_000_000), cap);
    assert_eq!(clock.last_congestion_ns, 4_000_000_000);
}

#[test]
fn reserve_huge_byte_count_uses_max_wait_slot() {
    let mut clock = PacerClock::default();
    let mut cap = congest(&mut clock, 0, 1_000_000_000);
    let deadline = reserve(&mut clock, &mut cap, 1_000_000_000, u64::MAX);
    assert_eq!(deadline, 1_000_000_000 - MAX_BURST_NS + MAX_WAIT_NS);
}

#[test]
fn pace_returns_at_once_when_uncongested() {
    let pacer = TransferPacer::new();
    let start = Instant::now();
    let flag = AtomicBool::new(false);
    pacer.pace(1 << 20, Some(&flag)).unwrap();
    assert!(start.elapsed().as_millis() < 50);
}

#[test]
fn shared_pacer_is_the_http_crate_instance() {
    let a = TransferPacer::shared();
    let b = polter_http::TransferPacer::shared();
    assert!(std::sync::Arc::ptr_eq(&a, &b));
}
