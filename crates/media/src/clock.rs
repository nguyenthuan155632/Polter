//! Host clocks used for frame timestamps and traces.

use objc2_core_media::{CMClock, CMTime, CMTimeRoundingMethod};

extern "C" {
    fn clock_gettime_nsec_np(clock_id: u32) -> u64;
}

/// `CLOCK_UPTIME_RAW`: the clock behind `mach_absolute_time`, in nanoseconds.
const CLOCK_UPTIME_RAW: u32 = 8;

/// Current host time from the CoreMedia host clock.
pub fn host_clock_now() -> CMTime {
    // SAFETY: The host time clock is a process-wide singleton and reading it has no
    // preconditions.
    unsafe { CMClock::host_time_clock().time() }
}

/// Host time in nanoseconds (CoreMedia host clock converted to a 1 ns timescale).
pub fn monotonic_host_ns() -> i64 {
    // SAFETY: Converting a valid CMTime value has no preconditions.
    unsafe {
        host_clock_now()
            .convert_scale(1_000_000_000, CMTimeRoundingMethod::Default)
            .value
    }
}

/// Host time in milliseconds as a floating-point value.
pub fn host_ms() -> f64 {
    // SAFETY: Reading the seconds of a valid CMTime has no preconditions.
    unsafe { host_clock_now().seconds() * 1000.0 }
}

/// Nanoseconds since boot excluding sleep, as `DispatchTime.now().uptimeNanoseconds`.
pub fn uptime_ns() -> u64 {
    // SAFETY: `clock_gettime_nsec_np` only reads the given clock.
    unsafe { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) }
}

/// Milliseconds since the Unix epoch.
pub fn wall_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

/// Milliseconds of a host time given in system units (`mach_absolute_time` ticks).
pub fn host_time_ms_from_system_units(units: u64) -> f64 {
    // SAFETY: Both functions are pure conversions.
    unsafe { CMClock::make_host_time_from_system_units(units).seconds() * 1000.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks_advance_and_agree() {
        let a = monotonic_host_ns();
        let u = uptime_ns();
        let b = monotonic_host_ns();
        assert!(b >= a);
        assert!(a > 0 && u > 0);
        // Both clocks count mach absolute time, so they agree to within a second.
        assert!((a - u as i64).abs() < 1_000_000_000);
        assert!(host_ms() > 0.0);
    }
}
