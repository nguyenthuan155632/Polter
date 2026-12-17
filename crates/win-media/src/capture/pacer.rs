//! Frame pacing: first frame at once, at most `fps` frames per second (the newest frame wins
//! and goes out at the next slot), nothing while the screen is idle, and a key frame on
//! request even when idle (by repeating the last image).

/// What the capture loop should do now.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Out<T> {
    /// Send this image with its timestamp; `key` asks the encoder for an IDR.
    Send { image: T, ts: i64, key: bool },
    /// Nothing changed since the last frame but a key frame is wanted: repeat the last image.
    Repeat,
}

#[derive(Debug)]
pub(crate) struct Pacer<T> {
    interval_ns: i64,
    last_sent: Option<i64>,
    pending: Option<(T, i64)>,
    key: bool,
}

impl<T> Pacer<T> {
    pub(crate) fn new(fps: u32) -> Pacer<T> {
        let mut p = Pacer {
            interval_ns: 0,
            last_sent: None,
            pending: None,
            key: true,
        };
        p.set_fps(fps);
        p
    }

    pub(crate) fn set_fps(&mut self, fps: u32) {
        self.interval_ns = 1_000_000_000 / i64::from(fps.clamp(1, 240));
    }

    /// A new image was captured at `ts`; it replaces any image still waiting for its slot.
    pub(crate) fn offer(&mut self, image: T, ts: i64) {
        self.pending = Some((image, ts));
    }

    /// The next frame out must be a key frame.
    pub(crate) fn request_key(&mut self) {
        self.key = true;
    }

    /// Forgets the timing state, for example after the capture backend changed: the next
    /// image goes out at once as a key frame.
    pub(crate) fn reset(&mut self) {
        self.last_sent = None;
        self.pending = None;
        self.key = true;
    }

    fn mark_sent(&mut self, now: i64) {
        self.last_sent = Some(match self.last_sent {
            // Keep a steady cadence under load, but do not build up credit after a pause.
            Some(t) if now - t < 2 * self.interval_ns && now >= t + self.interval_ns => {
                t + self.interval_ns
            }
            _ => now,
        });
    }

    pub(crate) fn poll(&mut self, now: i64) -> Option<Out<T>> {
        if self.key {
            if let Some((image, ts)) = self.pending.take() {
                self.key = false;
                self.mark_sent(now);
                return Some(Out::Send {
                    image,
                    ts,
                    key: true,
                });
            }
            if self.last_sent.is_some() {
                self.key = false;
                self.mark_sent(now);
                return Some(Out::Repeat);
            }
            return None;
        }
        let due = match self.last_sent {
            None => true,
            Some(t) => now - t >= self.interval_ns,
        };
        if due {
            if let Some((image, ts)) = self.pending.take() {
                self.mark_sent(now);
                return Some(Out::Send {
                    image,
                    ts,
                    key: false,
                });
            }
        }
        None
    }

    /// How long the loop may wait for a new image before `poll` has something to do.
    pub(crate) fn wait_ns(&self, now: i64, idle_ns: i64) -> i64 {
        if self.pending.is_some() {
            if let Some(t) = self.last_sent {
                return (t + self.interval_ns - now).clamp(0, idle_ns);
            }
            return 0;
        }
        idle_ns
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: i64 = 1_000_000;

    #[test]
    fn first_frame_goes_out_at_once_as_key() {
        let mut p = Pacer::new(30);
        assert_eq!(p.poll(0), None);
        p.offer(1, 5);
        assert_eq!(
            p.poll(0),
            Some(Out::Send {
                image: 1,
                ts: 5,
                key: true
            })
        );
        assert_eq!(p.poll(1), None);
    }

    #[test]
    fn rate_is_limited_and_newest_wins() {
        let mut p = Pacer::new(10); // 100 ms slots
        p.offer(1, 0);
        assert!(matches!(p.poll(0), Some(Out::Send { image: 1, .. })));
        p.offer(2, 10 * MS);
        p.offer(3, 20 * MS);
        assert_eq!(p.poll(50 * MS), None);
        assert_eq!(p.wait_ns(50 * MS, 1000 * MS), 50 * MS);
        assert_eq!(
            p.poll(100 * MS),
            Some(Out::Send {
                image: 3,
                ts: 20 * MS,
                key: false
            })
        );
        // Idle: nothing comes out however long we wait.
        assert_eq!(p.poll(10_000 * MS), None);
        assert_eq!(p.wait_ns(10_000 * MS, 16 * MS), 16 * MS);
    }

    #[test]
    fn key_request_when_idle_repeats_last_image() {
        let mut p = Pacer::new(30);
        p.offer(1, 0);
        p.poll(0);
        p.request_key();
        assert_eq!(p.poll(MS), Some(Out::Repeat));
        assert_eq!(p.poll(2 * MS), None);
    }

    #[test]
    fn key_request_with_pending_image_sends_it_now() {
        let mut p = Pacer::new(1);
        p.offer(1, 0);
        p.poll(0);
        p.offer(2, 1);
        p.request_key();
        // Not waiting for the 1 s slot.
        assert_eq!(
            p.poll(5 * MS),
            Some(Out::Send {
                image: 2,
                ts: 1,
                key: true
            })
        );
    }

    #[test]
    fn steady_cadence_without_burst_after_pause() {
        let mut p = Pacer::new(10);
        let mut sent = Vec::new();
        for step in 0..100 {
            let now = step * 7 * MS; // images faster than the limit
            p.offer(step, now);
            if let Some(Out::Send { image, .. }) = p.poll(now) {
                sent.push((now, image));
            }
        }
        // 700 ms at 10 fps: 7 or 8 frames, never two within 100 ms.
        assert!((7..=8).contains(&sent.len()), "{}", sent.len());
        for w in sent.windows(2) {
            assert!(w[1].0 - w[0].0 >= 98 * MS);
        }
    }
}
