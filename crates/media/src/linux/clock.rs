//! Host clocks used for frame timestamps and traces. Presentation times are nanoseconds on
//! `CLOCK_MONOTONIC`, where macOS uses CoreMedia host time.

fn monotonic() -> i64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable timespec and CLOCK_MONOTONIC always exists on Linux.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    if rc != 0 {
        return 0;
    }
    // time_t and c_long are 32 bits wide on some targets.
    #[allow(clippy::useless_conversion)]
    let ns = i64::from(ts.tv_sec) * 1_000_000_000 + i64::from(ts.tv_nsec);
    ns
}

/// Current host time in nanoseconds (`CLOCK_MONOTONIC`).
pub fn host_clock_now() -> i64 {
    monotonic()
}

/// Host time in nanoseconds (`CLOCK_MONOTONIC`).
pub fn monotonic_host_ns() -> i64 {
    monotonic()
}

/// Host time in milliseconds as a floating-point value.
pub fn host_ms() -> f64 {
    monotonic() as f64 / 1_000_000.0
}

/// Nanoseconds since boot excluding suspend (`CLOCK_MONOTONIC` does not count suspend).
pub fn uptime_ns() -> u64 {
    u64::try_from(monotonic()).unwrap_or(0)
}

/// Milliseconds since the Unix epoch.
pub fn wall_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

/// Milliseconds of a host time given in system units, which are nanoseconds on Linux.
pub fn host_time_ms_from_system_units(units: u64) -> f64 {
    units as f64 / 1_000_000.0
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
        assert!((a - u as i64).abs() < 1_000_000_000);
        assert!(host_ms() > 0.0);
        assert_eq!(host_time_ms_from_system_units(2_500_000), 2.5);
    }
}
