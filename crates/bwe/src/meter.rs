//! Byte-count samples over time and the windowed bitrate computed from them.

use crate::RATE_SAMPLES;

/// One sample of a bitrate estimator.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ByteSample {
    /// Sample time in microseconds.
    pub at_micros: i64,
    /// Bytes counted at that time.
    pub bytes: u32,
}

/// Ring of the most recent byte samples.
#[derive(Debug, Clone, PartialEq)]
pub struct RateMeter {
    /// Samples, oldest overwritten first (ring of `RATE_SAMPLES`).
    pub samples: [ByteSample; RATE_SAMPLES],
    /// Next slot to write.
    pub cursor: usize,
    /// Number of slots written so far, capped at `RATE_SAMPLES`.
    pub filled: usize,
}

impl Default for RateMeter {
    fn default() -> Self {
        RateMeter {
            samples: [ByteSample::default(); RATE_SAMPLES],
            cursor: 0,
            filled: 0,
        }
    }
}

impl RateMeter {
    /// Appends a sample, overwriting the oldest one when full.
    pub(crate) fn push(&mut self, at_micros: i64, bytes: u32) {
        self.samples[self.cursor] = ByteSample { at_micros, bytes };
        self.cursor = (self.cursor + 1) % RATE_SAMPLES;
        if self.filled < RATE_SAMPLES {
            self.filled += 1;
        }
    }

    /// The sample written last. Only meaningful once something was pushed.
    pub(crate) fn newest_mut(&mut self) -> &mut ByteSample {
        &mut self.samples[(self.cursor + RATE_SAMPLES - 1) % RATE_SAMPLES]
    }

    /// Bitrate over the samples of the last `window_micros` (falling back to the newest sample
    /// of the last second when the window is empty). Returns `current` unchanged when the
    /// covered span is under 40 ms or holds no bytes; with `smoothed`, the result is blended
    /// into `current`, faster downwards than upwards.
    pub(crate) fn windowed_rate(
        &self,
        now_micros: i64,
        window_micros: i64,
        smoothed: bool,
        current: f64,
    ) -> f64 {
        let recorded = &self.samples[..self.filled];
        let mut win_start_micros = now_micros;
        let mut fallback_start_micros: i64 = 0;
        let mut fallback_found = false;
        for s in recorded {
            let t = s.at_micros;
            if now_micros > t {
                let age = now_micros.wrapping_sub(t);
                if age <= window_micros {
                    if t < win_start_micros {
                        win_start_micros = t;
                    }
                } else if age <= 1_000_000 && (!fallback_found || t > fallback_start_micros) {
                    fallback_start_micros = t;
                    fallback_found = true;
                }
            }
        }
        if win_start_micros == now_micros && fallback_found {
            win_start_micros = fallback_start_micros;
        }
        if now_micros <= win_start_micros {
            return current;
        }
        let span_micros = now_micros.wrapping_sub(win_start_micros);
        if span_micros < 40000 {
            return current;
        }

        let byte_total = recorded
            .iter()
            .filter(|s| s.at_micros > win_start_micros && s.at_micros <= now_micros)
            .fold(0u64, |total, s| total.wrapping_add(s.bytes as u64));
        if byte_total == 0 {
            return current;
        }
        let window_bps = ((byte_total as f64) * 8.0 * 1e6) / (span_micros as f64);
        if !smoothed || current <= 0.0 {
            return window_bps;
        }
        let alpha = if window_bps < current { 0.55 } else { 0.35 };
        (1.0 - alpha) * current + alpha * window_bps
    }
}
