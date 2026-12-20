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

/// Picks the timestamps of one capture's frames: the presentation time the compositor reports
/// when it is on `CLOCK_MONOTONIC`, that is no later than the arrival of the picture and at
/// most `tolerance_ns` (about a frame) before it; else the arrival time. A stamp is never
/// earlier than the one before, so falling back between the two clocks keeps the order.
#[derive(Debug, Default)]
pub(crate) struct FrameStamps {
    last: i64,
}

impl FrameStamps {
    /// The stamp of a picture that arrived at `arrived_ns` (host time) and that the compositor
    /// says was presented at `presented_ns`.
    pub(crate) fn stamp(
        &mut self,
        presented_ns: Option<i64>,
        arrived_ns: i64,
        tolerance_ns: i64,
    ) -> i64 {
        let chosen = match presented_ns {
            Some(p) if p > 0 && p <= arrived_ns && arrived_ns - p <= tolerance_ns => p,
            _ => arrived_ns,
        };
        let stamp = if self.last > 0 {
            chosen.max(self.last + 1)
        } else {
            chosen
        };
        self.last = stamp;
        stamp
    }
}

/// Nanoseconds of a Wayland timestamp split into the high and low halves of the seconds and
/// the nanoseconds (wlr-screencopy `ready`, ext-image-copy-capture `presentation_time`).
pub(crate) fn wayland_time_ns(tv_sec_hi: u32, tv_sec_lo: u32, tv_nsec: u32) -> i64 {
    let secs = (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo);
    i64::try_from(secs)
        .ok()
        .and_then(|s| s.checked_mul(1_000_000_000))
        .and_then(|ns| ns.checked_add(i64::from(tv_nsec)))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presentation_times_are_used_when_they_agree() {
        let frame = 16_666_667;
        let mut stamps = FrameStamps::default();
        // Presented 5 ms before the copy finished: the presentation time.
        assert_eq!(
            stamps.stamp(Some(995_000_000), 1_000_000_000, frame),
            995_000_000
        );
        // Another clock (far away), in the future, or missing: the arrival time.
        assert_eq!(
            stamps.stamp(Some(5_000), 1_100_000_000, frame),
            1_100_000_000
        );
        assert_eq!(
            stamps.stamp(Some(1_300_000_000), 1_200_000_000, frame),
            1_200_000_000
        );
        assert_eq!(stamps.stamp(None, 1_300_000_000, frame), 1_300_000_000);
        // A presentation time before the last stamp still moves forward.
        assert_eq!(
            stamps.stamp(Some(1_299_000_000), 1_305_000_000, frame),
            1_300_000_001
        );
        assert_eq!(wayland_time_ns(0, 3, 250), 3_000_000_250);
        assert_eq!(wayland_time_ns(1, 0, 0), (1i64 << 32) * 1_000_000_000);
        assert_eq!(wayland_time_ns(u32::MAX, u32::MAX, 0), 0);
    }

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
