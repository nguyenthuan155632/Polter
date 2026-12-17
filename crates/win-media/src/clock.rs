//! Host clock: the performance counter in nanoseconds, the time base of every frame and
//! audio timestamp in this crate.

use std::sync::OnceLock;

#[cfg(target_os = "windows")]
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

#[cfg(target_os = "windows")]
fn frequency() -> i64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    *FREQ.get_or_init(|| {
        let mut f = 0i64;
        // SAFETY: valid out pointer; cannot fail on Windows XP and later.
        let _ = unsafe { QueryPerformanceFrequency(&mut f) };
        if f > 0 {
            f
        } else {
            10_000_000
        }
    })
}

/// Converts performance counter ticks to nanoseconds without overflow for any uptime.
pub fn ticks_to_ns(ticks: i64, freq: i64) -> i64 {
    if freq <= 0 {
        return 0;
    }
    let secs = ticks / freq;
    let rest = ticks % freq;
    secs.saturating_mul(1_000_000_000) + rest * 1_000_000_000 / freq
}

/// Monotonic host time in nanoseconds.
#[cfg(target_os = "windows")]
pub fn now_ns() -> i64 {
    let mut t = 0i64;
    // SAFETY: valid out pointer.
    let _ = unsafe { QueryPerformanceCounter(&mut t) };
    ticks_to_ns(t, frequency())
}

/// Monotonic time in nanoseconds since first use. Elsewhere than Windows only the
/// OS-neutral state machines run, and they need nothing more.
#[cfg(not(target_os = "windows"))]
pub fn now_ns() -> i64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    let start = *START.get_or_init(std::time::Instant::now);
    i64::try_from(start.elapsed().as_nanos()).unwrap_or(i64::MAX)
}

/// Converts a QPC value (as reported by DXGI `LastPresentTime`) to host nanoseconds.
#[cfg(target_os = "windows")]
pub fn qpc_to_ns(qpc: i64) -> i64 {
    ticks_to_ns(qpc, frequency())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversion_is_exact_and_monotonic() {
        assert_eq!(ticks_to_ns(10_000_000, 10_000_000), 1_000_000_000);
        assert_eq!(ticks_to_ns(3, 3), 1_000_000_000);
        // A year of uptime at 10 MHz stays exact.
        let year = 365 * 24 * 3600 * 10_000_000i64 + 7;
        assert_eq!(
            ticks_to_ns(year, 10_000_000),
            365 * 24 * 3600 * 1_000_000_000 + 700
        );
        let a = now_ns();
        let b = now_ns();
        assert!(b >= a);
    }
}
