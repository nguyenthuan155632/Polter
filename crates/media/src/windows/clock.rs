//! Host clocks used for frame timestamps and traces. Presentation times are nanoseconds of the
//! performance counter (the clock of `polter-win-media`'s captures), where macOS uses CoreMedia
//! host time. Unlike the macOS and Linux clocks it keeps counting while the computer sleeps;
//! timestamps are only compared over seconds, where that does not matter.

fn now() -> i64 {
    polter_win_media::clock::now_ns()
}

/// Current host time in nanoseconds.
pub fn host_clock_now() -> i64 {
    now()
}

/// Host time in nanoseconds.
pub fn monotonic_host_ns() -> i64 {
    now()
}

/// Host time in milliseconds as a floating-point value.
pub fn host_ms() -> f64 {
    now() as f64 / 1_000_000.0
}

/// Nanoseconds of the performance counter.
pub fn uptime_ns() -> u64 {
    u64::try_from(now()).unwrap_or(0)
}

/// Milliseconds since the Unix epoch.
pub fn wall_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

/// Milliseconds of a host time given in system units, which are nanoseconds here.
pub fn host_time_ms_from_system_units(units: u64) -> f64 {
    units as f64 / 1_000_000.0
}
