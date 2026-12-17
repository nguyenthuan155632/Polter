//! Silence on the wall clock while loopback delivers nothing.

/// Gap without loopback data after which silence is generated.
const SILENCE_AFTER_NS: i64 = 60_000_000;

/// Generates silence while loopback delivers nothing, keeping the PCM clock continuous.
#[derive(Debug)]
pub(crate) struct SilenceFill {
    last_data_ns: i64,
    emitted: u64,
}

impl SilenceFill {
    pub(crate) fn new(now: i64) -> SilenceFill {
        SilenceFill {
            last_data_ns: now,
            emitted: 0,
        }
    }

    /// Real data arrived at `now`.
    pub(crate) fn data(&mut self, now: i64) {
        self.last_data_ns = now;
        self.emitted = 0;
    }

    /// Frames of silence to hand out at `now`; 0 until the gap exceeds the threshold, then
    /// enough to cover the whole gap since the last data.
    pub(crate) fn due(&mut self, now: i64) -> usize {
        let gap = now - self.last_data_ns;
        if gap < SILENCE_AFTER_NS {
            return 0;
        }
        let total = (gap as i128 * 48_000 / 1_000_000_000) as u64;
        let n = total.saturating_sub(self.emitted);
        self.emitted += n;
        n as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_starts_after_the_gap_and_covers_it() {
        let mut s = SilenceFill::new(0);
        assert_eq!(s.due(10_000_000), 0);
        assert_eq!(s.due(59_000_000), 0);
        // 100 ms of gap: 4800 frames, all at once.
        assert_eq!(s.due(100_000_000), 4800);
        assert_eq!(s.due(100_000_000), 0);
        assert_eq!(s.due(120_000_000), 960);
        s.data(130_000_000);
        assert_eq!(s.due(150_000_000), 0);
    }
}
