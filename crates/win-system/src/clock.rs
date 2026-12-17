//! The monotonic clock: `QueryPerformanceCounter`, the high-resolution counter that never goes
//! back and is not changed by clock adjustments.
//!
//! Unlike the macOS and Linux clocks it keeps counting while the computer sleeps; callers only
//! use differences over seconds, where this does not matter.

use std::sync::OnceLock;

use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

fn frequency() -> u64 {
    static FREQ: OnceLock<u64> = OnceLock::new();
    *FREQ.get_or_init(|| {
        let mut f = 0i64;
        // SAFETY: `f` is a valid out value.
        unsafe { QueryPerformanceFrequency(&mut f) };
        (f as u64).max(1)
    })
}

fn ticks() -> u64 {
    let mut t = 0i64;
    // SAFETY: `t` is a valid out value; the call cannot fail on Windows XP and later.
    unsafe { QueryPerformanceCounter(&mut t) };
    t as u64
}

/// Monotonic nanoseconds since an arbitrary start (boot).
pub fn uptime_ns() -> u64 {
    let (t, f) = (u128::from(ticks()), u128::from(frequency()));
    (t * 1_000_000_000 / f) as u64
}

/// Monotonic microseconds.
pub fn now_micros() -> u64 {
    uptime_ns() / 1000
}

/// Monotonic milliseconds.
pub fn now_millis() -> u64 {
    uptime_ns() / 1_000_000
}

/// Monotonic seconds, as `uptime_seconds` on the other systems.
pub fn uptime_seconds() -> f64 {
    uptime_ns() as f64 / 1e9
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotonic_and_consistent() {
        let a = now_micros();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let b = now_micros();
        assert!(b >= a + 15_000, "{a} -> {b}");
        let ms = now_millis();
        assert!(ms >= b / 1000 && ms <= b / 1000 + 1000);
        let mut last = uptime_ns();
        for _ in 0..10_000 {
            let n = uptime_ns();
            assert!(n >= last);
            last = n;
        }
        assert!(uptime_seconds() > 0.0);
    }
}
