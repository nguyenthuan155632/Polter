//! Congestion-aware token-bucket pacer for bulk HTTP file transfers.
//!
//! The clock functions (`congest`, `recover`, `reserve`) are pure; [`TransferPacer`] wraps them
//! with a lock, a session count and a clock source. A zero cap means unlimited.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Bitrate drop, in percent, that counts as a congestion signal.
pub const BITRATE_DROP_PERCENT: i64 = 5;
/// Cap set by the first congestion signal, in bytes per second.
pub const INITIAL_BYTES_PER_SEC: u64 = 2048 * 1024;
/// Floor of the cap, in bytes per second.
pub const MIN_BYTES_PER_SEC: u64 = 512 * 1024;
/// Cap at or above which recovery releases to unlimited, in bytes per second.
pub const MAX_BYTES_PER_SEC: u64 = 32768 * 1024;
/// Minimum time between two cap decreases.
pub const COOLDOWN_NS: u64 = 500_000_000;
/// Calm time after the last congestion before recovery starts.
pub const RECOVERY_DELAY_NS: u64 = 2_000_000_000;
/// Interval of one 1.5x recovery step.
pub const RECOVERY_STEP_NS: u64 = 1_000_000_000;
/// Largest burst the bucket lets accumulate.
pub const MAX_BURST_NS: u64 = 20_000_000;
/// Waits shorter than this are skipped.
pub const MIN_WAIT_NS: u64 = 1_000_000;
/// Longest single sleep of a paced transfer.
pub const MAX_WAIT_NS: u64 = 250_000_000;
/// Slice in which a cancellable wait checks its cancel flag.
pub const ABORT_SLICE_NS: u64 = 50_000_000;

/// Pacer clock state: last congestion, last cap adjustment and next free slot, in nanoseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PacerClock {
    /// Time of the last congestion signal.
    pub last_congestion_ns: u64,
    /// Time of the last cap change.
    pub last_adjust_ns: u64,
    /// End of the last reserved slot.
    pub next_allowed_ns: u64,
}

/// True when `current` is at least [`BITRATE_DROP_PERCENT`] below a positive `previous`.
pub fn bitrate_dropped(previous: i64, current: i64) -> bool {
    previous > 0 && current.wrapping_mul(100) <= previous.wrapping_mul(100 - BITRATE_DROP_PERCENT)
}

/// Applies a congestion signal at `now` and returns the new cap.
pub fn congest(clock: &mut PacerClock, cap: u64, now: u64) -> u64 {
    clock.last_congestion_ns = now;
    if cap != 0 && (now < clock.last_adjust_ns || now - clock.last_adjust_ns < COOLDOWN_NS) {
        return cap;
    }
    clock.last_adjust_ns = now;
    if cap == 0 {
        return INITIAL_BYTES_PER_SEC;
    }
    if cap / 2 < MIN_BYTES_PER_SEC {
        MIN_BYTES_PER_SEC
    } else {
        cap / 2
    }
}

/// Raises the cap by 1.5x per calm recovery step; returns 0 (unlimited) once it reaches the max.
pub fn recover(clock: &mut PacerClock, mut cap: u64, now: u64) -> u64 {
    let start = clock.last_congestion_ns.wrapping_add(RECOVERY_DELAY_NS);
    if now < start {
        return cap;
    }
    let mut base = start.wrapping_sub(RECOVERY_STEP_NS);
    if clock.last_adjust_ns > base {
        base = clock.last_adjust_ns;
    }
    if now < base {
        return cap;
    }
    let steps = (now - base) / RECOVERY_STEP_NS;
    if steps == 0 {
        return cap;
    }
    for _ in 0..steps {
        cap = cap.wrapping_add(cap / 2);
        if cap >= MAX_BYTES_PER_SEC {
            return 0;
        }
    }
    clock.last_adjust_ns = base.wrapping_add(steps.wrapping_mul(RECOVERY_STEP_NS));
    cap
}

/// Reserves a slot for `bytes` and returns its deadline, or 0 when no wait is needed.
pub fn reserve(clock: &mut PacerClock, cap: &mut u64, now: u64, bytes: u64) -> u64 {
    if bytes == 0 || *cap == 0 {
        return 0;
    }
    *cap = recover(clock, *cap, now);
    if *cap == 0 {
        clock.next_allowed_ns = 0;
        return 0;
    }
    let slot = if bytes > u64::MAX / 1_000_000_000 {
        MAX_WAIT_NS
    } else {
        bytes * 1_000_000_000 / *cap
    };
    let floor_ns = now.saturating_sub(MAX_BURST_NS);
    let base = if clock.next_allowed_ns > floor_ns {
        clock.next_allowed_ns
    } else {
        floor_ns
    };
    clock.next_allowed_ns = base.wrapping_add(slot);
    if clock.next_allowed_ns > now {
        clock.next_allowed_ns
    } else {
        0
    }
}

/// Returned by [`TransferPacer::pace`] when its cancel flag was raised during a wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

#[derive(Default)]
struct State {
    active_sessions: i64,
    cap_bytes_per_sec: u64,
    clock: PacerClock,
}

/// Shared pacer: yields transfer bandwidth to media sessions that report congestion.
pub struct TransferPacer {
    now_ns: Box<dyn Fn() -> u64 + Send + Sync>,
    state: Mutex<State>,
}

extern "C" {
    fn clock_gettime_nsec_np(clock_id: u32) -> u64;
}

const CLOCK_UPTIME_RAW: u32 = 8;

/// Monotonic uptime in nanoseconds, excluding sleep (the clock of `DispatchTime.now()`).
pub fn uptime_ns() -> u64 {
    // SAFETY: clock_gettime_nsec_np takes a clock id by value and touches no memory.
    unsafe { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) }
}

impl Default for TransferPacer {
    fn default() -> Self {
        Self::new()
    }
}

impl TransferPacer {
    /// Cap set by the first congestion signal.
    pub const INITIAL_YIELD_CAP_BYTES_PER_SEC: u64 = INITIAL_BYTES_PER_SEC;
    /// Floor of the cap.
    pub const MIN_YIELD_CAP_BYTES_PER_SEC: u64 = MIN_BYTES_PER_SEC;
    /// Minimum time between two cap decreases.
    pub const DECREASE_COOLDOWN_NS: u64 = COOLDOWN_NS;
    /// Interval of one recovery step.
    pub const RECOVERY_STEP_INTERVAL_NS: u64 = RECOVERY_STEP_NS;
    /// Longest single wait.
    pub const MAX_SINGLE_WAIT_NS: u64 = MAX_WAIT_NS;

    /// Pacer on the system uptime clock.
    pub fn new() -> Self {
        Self::with_clock(uptime_ns)
    }

    /// Pacer on a caller-supplied nanosecond clock.
    pub fn with_clock(now_ns: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        Self {
            now_ns: Box::new(now_ns),
            state: Mutex::new(State::default()),
        }
    }

    /// Process-wide pacer shared by the HTTP servers and the media sessions.
    pub fn shared() -> Arc<TransferPacer> {
        static SHARED: OnceLock<Arc<TransferPacer>> = OnceLock::new();
        SHARED
            .get_or_init(|| Arc::new(TransferPacer::new()))
            .clone()
    }

    fn with_state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let mut guard = match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        f(&mut guard)
    }

    /// Current cap in bytes per second; 0 means unlimited.
    pub fn current_cap_bytes_per_sec(&self) -> u64 {
        self.with_state(|s| s.cap_bytes_per_sec)
    }

    /// Counts one more active media session.
    pub fn session_started(&self) {
        self.with_state(|s| s.active_sessions += 1);
    }

    /// Counts one session less; the last one resets the pacer to unlimited.
    pub fn session_ended(&self) {
        self.with_state(|s| {
            if s.active_sessions > 0 {
                s.active_sessions -= 1;
            }
            if s.active_sessions == 0 {
                s.cap_bytes_per_sec = 0;
                s.clock = PacerClock::default();
            }
        });
    }

    /// Reports congestion from a media session; ignored while no session is active.
    pub fn note_congestion(&self) {
        let now = (self.now_ns)();
        self.with_state(|s| {
            if s.active_sessions <= 0 {
                return;
            }
            s.cap_bytes_per_sec = congest(&mut s.clock, s.cap_bytes_per_sec, now);
        });
    }

    /// Reserves a slot for `bytes` and returns its deadline, or 0 when no wait is needed.
    pub fn reserve_deadline_ns(&self, bytes: usize) -> u64 {
        if bytes == 0 {
            return 0;
        }
        self.with_state(|s| {
            if s.cap_bytes_per_sec == 0 {
                return 0;
            }
            let now = (self.now_ns)();
            reserve(&mut s.clock, &mut s.cap_bytes_per_sec, now, bytes as u64)
        })
    }

    /// Reserves a slot for `bytes` and returns how long to wait for it.
    pub fn reserve_delay_ns(&self, bytes: usize) -> u64 {
        let target = self.reserve_deadline_ns(bytes);
        if target == 0 {
            return 0;
        }
        let now = (self.now_ns)();
        target.saturating_sub(now)
    }

    /// Blocks until `bytes` may be transferred; fails early when `cancel` is raised.
    pub fn pace(&self, bytes: usize, cancel: Option<&AtomicBool>) -> Result<(), Cancelled> {
        let target = self.reserve_deadline_ns(bytes);
        if target == 0 {
            return Ok(());
        }
        loop {
            let now = (self.now_ns)();
            if now >= target || self.current_cap_bytes_per_sec() == 0 {
                return Ok(());
            }
            let wait_ns = MAX_WAIT_NS.min(target - now);
            if wait_ns < MIN_WAIT_NS {
                return Ok(());
            }
            sleep_cancellable(wait_ns, cancel)?;
        }
    }
}

fn sleep_cancellable(wait_ns: u64, cancel: Option<&AtomicBool>) -> Result<(), Cancelled> {
    let Some(flag) = cancel else {
        std::thread::sleep(Duration::from_nanos(wait_ns));
        return Ok(());
    };
    let mut left = wait_ns;
    while left > 0 {
        if flag.load(Ordering::Acquire) {
            return Err(Cancelled);
        }
        let slice = left.min(ABORT_SLICE_NS);
        std::thread::sleep(Duration::from_nanos(slice));
        left -= slice;
    }
    if flag.load(Ordering::Acquire) {
        return Err(Cancelled);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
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

        assert_eq!(pacer.current_cap_bytes_per_sec(), 0);
        assert_eq!(pacer.reserve_delay_ns(65536), 0);
        pacer.note_congestion();
        assert_eq!(pacer.current_cap_bytes_per_sec(), 0);
        assert_eq!(pacer.reserve_delay_ns(65536), 0);

        pacer.session_started();
        assert_eq!(pacer.current_cap_bytes_per_sec(), 0);
        assert_eq!(pacer.reserve_delay_ns(65536), 0);

        pacer.note_congestion();
        assert_eq!(
            pacer.current_cap_bytes_per_sec(),
            TransferPacer::INITIAL_YIELD_CAP_BYTES_PER_SEC
        );

        advance(100_000_000);
        pacer.note_congestion();
        assert_eq!(
            pacer.current_cap_bytes_per_sec(),
            TransferPacer::INITIAL_YIELD_CAP_BYTES_PER_SEC
        );
        advance(399_000_000);
        pacer.note_congestion();
        assert_eq!(
            pacer.current_cap_bytes_per_sec(),
            TransferPacer::INITIAL_YIELD_CAP_BYTES_PER_SEC
        );

        advance(1_000_000);
        pacer.note_congestion();
        assert_eq!(pacer.current_cap_bytes_per_sec(), 1024 * 1024);

        advance(500_000_000);
        pacer.note_congestion();
        assert_eq!(
            pacer.current_cap_bytes_per_sec(),
            TransferPacer::MIN_YIELD_CAP_BYTES_PER_SEC
        );

        advance(500_000_000);
        pacer.note_congestion();
        assert_eq!(
            pacer.current_cap_bytes_per_sec(),
            TransferPacer::MIN_YIELD_CAP_BYTES_PER_SEC
        );

        let d1 = pacer.reserve_delay_ns(65536);
        let d2 = pacer.reserve_delay_ns(65536);
        let d3 = pacer.reserve_delay_ns(65536);
        assert!(d1 > 0);
        assert!(d2 > d1);
        assert!(d3 > TransferPacer::MAX_SINGLE_WAIT_NS);

        advance(1_900_000_000);
        let _ = pacer.reserve_delay_ns(1);
        assert_eq!(
            pacer.current_cap_bytes_per_sec(),
            TransferPacer::MIN_YIELD_CAP_BYTES_PER_SEC
        );

        advance(100_000_000);
        let _ = pacer.reserve_delay_ns(1);
        assert_eq!(
            pacer.current_cap_bytes_per_sec(),
            (TransferPacer::MIN_YIELD_CAP_BYTES_PER_SEC * 3) / 2
        );

        let mut previous_cap = pacer.current_cap_bytes_per_sec();
        let mut steps = 0;
        while pacer.current_cap_bytes_per_sec() > 0 && steps < 30 {
            advance(TransferPacer::RECOVERY_STEP_INTERVAL_NS);
            let delay = pacer.reserve_delay_ns(1);
            let next_cap = pacer.current_cap_bytes_per_sec();
            if next_cap == 0 {
                assert_eq!(delay, 0);
            } else {
                assert!(next_cap > previous_cap);
                previous_cap = next_cap;
            }
            steps += 1;
        }
        assert_eq!(pacer.current_cap_bytes_per_sec(), 0);
        assert_eq!(pacer.reserve_delay_ns(65536), 0);

        pacer.note_congestion();
        advance(500_000_000);
        pacer.note_congestion();
        advance(500_000_000);
        pacer.note_congestion();
        assert_eq!(
            pacer.current_cap_bytes_per_sec(),
            TransferPacer::MIN_YIELD_CAP_BYTES_PER_SEC
        );
        advance(60_000_000_000);
        assert_eq!(pacer.reserve_deadline_ns(65536), 0);
        assert_eq!(pacer.current_cap_bytes_per_sec(), 0);

        pacer.note_congestion();
        assert_eq!(
            pacer.current_cap_bytes_per_sec(),
            TransferPacer::INITIAL_YIELD_CAP_BYTES_PER_SEC
        );
        pacer.session_started();
        pacer.session_ended();
        assert_eq!(
            pacer.current_cap_bytes_per_sec(),
            TransferPacer::INITIAL_YIELD_CAP_BYTES_PER_SEC
        );
        pacer.session_ended();
        assert_eq!(pacer.current_cap_bytes_per_sec(), 0);
        assert_eq!(pacer.reserve_delay_ns(65536), 0);

        pacer.session_ended();
        pacer.note_congestion();
        assert_eq!(pacer.current_cap_bytes_per_sec(), 0);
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
        offset.fetch_add(TransferPacer::DECREASE_COOLDOWN_NS, Ordering::SeqCst);
        pacer.note_congestion();
        offset.fetch_add(TransferPacer::DECREASE_COOLDOWN_NS, Ordering::SeqCst);
        pacer.note_congestion();
        assert_eq!(
            pacer.current_cap_bytes_per_sec(),
            TransferPacer::MIN_YIELD_CAP_BYTES_PER_SEC
        );

        let streams = 8;
        let chunks_per_stream = 2;
        let chunk_bytes = 64 * 1024;
        let total_bytes = streams * chunks_per_stream * chunk_bytes;
        let start = Instant::now();
        let workers: Vec<_> = (0..streams)
            .map(|_| {
                let pacer = pacer.clone();
                std::thread::spawn(move || {
                    for _ in 0..chunks_per_stream {
                        pacer.pace(chunk_bytes, None).ok();
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().ok();
        }
        let elapsed = start.elapsed().as_secs_f64();
        let aggregate_kibs = (total_bytes as f64 / 1024.0) / elapsed.max(0.0001);
        assert!(elapsed > 1.6, "elapsed {elapsed}");
        assert!(aggregate_kibs < 650.0, "aggregate {aggregate_kibs}");
    }

    #[test]
    fn cancelled_pace_returns_quickly() {
        let pacer = TransferPacer::new();
        pacer.session_started();
        pacer.note_congestion();
        let _ = pacer.reserve_delay_ns(8 * 1024 * 1024);
        let flag = AtomicBool::new(true);
        let start = Instant::now();
        assert_eq!(pacer.pace(65536, Some(&flag)), Err(Cancelled));
        assert!(start.elapsed() < Duration::from_millis(100));
    }
}
