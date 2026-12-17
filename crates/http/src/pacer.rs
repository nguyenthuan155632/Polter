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
pub const HALVING_HOLD_NS: u64 = 500_000_000;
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
    pub pressure_ns: u64,
    /// Time of the last cap change.
    pub ceiling_set_ns: u64,
    /// End of the last reserved slot.
    pub slot_free_ns: u64,
}

/// True when `current` is at least [`BITRATE_DROP_PERCENT`] below a positive `previous`.
pub fn bitrate_dropped(previous: i64, current: i64) -> bool {
    previous > 0 && current.wrapping_mul(100) <= previous.wrapping_mul(100 - BITRATE_DROP_PERCENT)
}

/// Applies a congestion signal at `now` and returns the new cap.
pub fn congest(clock: &mut PacerClock, cap: u64, now: u64) -> u64 {
    clock.pressure_ns = now;
    if cap != 0 && (now < clock.ceiling_set_ns || now - clock.ceiling_set_ns < HALVING_HOLD_NS) {
        return cap;
    }
    clock.ceiling_set_ns = now;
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
    let start = clock.pressure_ns.wrapping_add(RECOVERY_DELAY_NS);
    if now < start {
        return cap;
    }
    let mut base = start.wrapping_sub(RECOVERY_STEP_NS);
    if clock.ceiling_set_ns > base {
        base = clock.ceiling_set_ns;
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
    clock.ceiling_set_ns = base.wrapping_add(steps.wrapping_mul(RECOVERY_STEP_NS));
    cap
}

/// Reserves a slot for `bytes` and returns its deadline, or 0 when no wait is needed.
pub fn reserve(clock: &mut PacerClock, cap: &mut u64, now: u64, bytes: u64) -> u64 {
    if bytes == 0 || *cap == 0 {
        return 0;
    }
    *cap = recover(clock, *cap, now);
    if *cap == 0 {
        clock.slot_free_ns = 0;
        return 0;
    }
    let slot = if bytes > u64::MAX / 1_000_000_000 {
        MAX_WAIT_NS
    } else {
        bytes * 1_000_000_000 / *cap
    };
    let burst_floor = now.saturating_sub(MAX_BURST_NS);
    let base = if clock.slot_free_ns > burst_floor {
        clock.slot_free_ns
    } else {
        burst_floor
    };
    clock.slot_free_ns = base.wrapping_add(slot);
    if clock.slot_free_ns > now {
        clock.slot_free_ns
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
    live_viewers: i64,
    ceiling_bps: u64,
    clock: PacerClock,
}

/// Shared pacer: yields transfer bandwidth to media sessions that report congestion.
pub struct TransferPacer {
    instant_ns: Box<dyn Fn() -> u64 + Send + Sync>,
    state: Mutex<State>,
}

#[cfg(target_os = "macos")]
extern "C" {
    fn clock_gettime_nsec_np(clock_id: u32) -> u64;
}

#[cfg(target_os = "macos")]
const CLOCK_UPTIME_RAW: u32 = 8;

/// Monotonic uptime in nanoseconds, excluding sleep (the clock of `DispatchTime.now()`).
#[cfg(target_os = "macos")]
pub fn uptime_ns() -> u64 {
    // SAFETY: clock_gettime_nsec_np takes a clock id by value and touches no memory.
    unsafe { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) }
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct Timespec {
    secs: i64,
    nanos: i64,
}

#[cfg(target_os = "linux")]
extern "C" {
    fn clock_gettime(clock_id: i32, tp: *mut Timespec) -> i32;
}

/// Monotonic uptime in nanoseconds, excluding suspend (`CLOCK_MONOTONIC`).
#[cfg(target_os = "linux")]
pub fn uptime_ns() -> u64 {
    const CLOCK_MONOTONIC: i32 = 1;
    let mut ts = Timespec { secs: 0, nanos: 0 };
    // SAFETY: `ts` is a valid, writable timespec (64-bit fields on x86_64 and aarch64) for the
    // duration of the call; CLOCK_MONOTONIC always exists, so the call cannot fail.
    unsafe { clock_gettime(CLOCK_MONOTONIC, &mut ts) };
    (ts.secs as u64)
        .wrapping_mul(1_000_000_000)
        .wrapping_add(ts.nanos as u64)
}

/// Monotonic uptime in nanoseconds (`QueryPerformanceCounter`). Unlike the other systems it
/// also counts while the computer sleeps: a cap hold or recovery step simply ends on wake.
#[cfg(target_os = "windows")]
pub fn uptime_ns() -> u64 {
    polter_win_system::clock::uptime_ns()
}

impl Default for TransferPacer {
    fn default() -> Self {
        Self::new()
    }
}

impl TransferPacer {
    /// Cap set by the first congestion signal.
    pub const YIELD_START_BPS: u64 = INITIAL_BYTES_PER_SEC;
    /// Floor of the cap.
    pub const LOWEST_CEILING_BPS: u64 = MIN_BYTES_PER_SEC;
    /// Minimum time between two cap decreases.
    pub const CUT_HOLD_NS: u64 = HALVING_HOLD_NS;
    /// Interval of one recovery step.
    pub const YIELD_STEP_NS: u64 = RECOVERY_STEP_NS;
    /// Longest single wait.
    pub const LONGEST_NAP_NS: u64 = MAX_WAIT_NS;

    /// Pacer on the system uptime clock.
    pub fn new() -> Self {
        Self::with_clock(uptime_ns)
    }

    /// Pacer on a caller-supplied nanosecond clock.
    pub fn with_clock(instant_ns: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        Self {
            instant_ns: Box::new(instant_ns),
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
    pub fn ceiling(&self) -> u64 {
        self.with_state(|s| s.ceiling_bps)
    }

    /// Counts one more active media session.
    pub fn session_started(&self) {
        self.with_state(|s| s.live_viewers += 1);
    }

    /// Counts one session less; the last one resets the pacer to unlimited.
    pub fn session_ended(&self) {
        self.with_state(|s| {
            if s.live_viewers > 0 {
                s.live_viewers -= 1;
            }
            if s.live_viewers == 0 {
                s.ceiling_bps = 0;
                s.clock = PacerClock::default();
            }
        });
    }

    /// Reports congestion from a media session; ignored while no session is active.
    pub fn note_congestion(&self) {
        let now = (self.instant_ns)();
        self.with_state(|s| {
            if s.live_viewers <= 0 {
                return;
            }
            s.ceiling_bps = congest(&mut s.clock, s.ceiling_bps, now);
        });
    }

    /// Reserves a slot for `bytes` and returns its deadline, or 0 when no wait is needed.
    pub fn slot_deadline(&self, bytes: usize) -> u64 {
        if bytes == 0 {
            return 0;
        }
        self.with_state(|s| {
            if s.ceiling_bps == 0 {
                return 0;
            }
            let now = (self.instant_ns)();
            reserve(&mut s.clock, &mut s.ceiling_bps, now, bytes as u64)
        })
    }

    /// Reserves a slot for `bytes` and returns how long to wait for it.
    pub fn wait_for(&self, bytes: usize) -> u64 {
        let target = self.slot_deadline(bytes);
        if target == 0 {
            return 0;
        }
        let now = (self.instant_ns)();
        target.saturating_sub(now)
    }

    /// Blocks until `bytes` may be transferred; fails early when `cancel` is raised.
    pub fn pace(&self, bytes: usize, cancel: Option<&AtomicBool>) -> Result<(), Cancelled> {
        let target = self.slot_deadline(bytes);
        if target == 0 {
            return Ok(());
        }
        loop {
            let now = (self.instant_ns)();
            if now >= target || self.ceiling() == 0 {
                return Ok(());
            }
            let nap_ns = MAX_WAIT_NS.min(target - now);
            if nap_ns < MIN_WAIT_NS {
                return Ok(());
            }
            sleep_cancellable(nap_ns, cancel)?;
        }
    }
}

fn sleep_cancellable(nap_ns: u64, cancel: Option<&AtomicBool>) -> Result<(), Cancelled> {
    let Some(flag) = cancel else {
        std::thread::sleep(Duration::from_nanos(nap_ns));
        return Ok(());
    };
    let mut left = nap_ns;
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
#[path = "pacer_tests.rs"]
mod tests;
