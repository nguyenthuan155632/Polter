//! Small stills of shareable windows for the viewer's window switcher: at most two taken at a
//! time, each given up after a short wait, and kept a moment for repeated requests. Stills
//! stay in memory only.

use std::collections::HashMap;
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Width of a still when the viewer names none, in pixels.
pub const DEFAULT_WIDTH: u32 = 360;
/// Narrowest still a viewer may ask for.
pub const MIN_WIDTH: u32 = 120;
/// Widest still a viewer may ask for.
pub const MAX_WIDTH: u32 = 640;
/// Stills taken at the same time.
pub const AT_ONCE: usize = 2;
/// How long a request waits for its still (a free turn included).
pub const STILL_WAIT: Duration = Duration::from_millis(1500);
/// How long a still answers repeated requests.
pub const STILL_KEPT: Duration = Duration::from_millis(1500);

/// Why there is no still.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StillError {
    /// The window is not open (or not shareable) any more.
    Gone,
    /// The still could not be taken now: no permission, a failure or no answer in time.
    Unavailable,
}

/// Takes stills of windows; replaced by doubles in tests.
pub trait StillCamera: Send + Sync {
    /// A JPEG of window `window` alone, its shape kept, at most `width` pixels wide.
    fn capture(&self, window: u32, width: u32) -> Result<Vec<u8>, StillError>;
}

/// The width a viewer asked for: the default when absent or unreadable, else clamped to
/// [`MIN_WIDTH`]..=[`MAX_WIDTH`].
pub fn still_width(raw: Option<&str>) -> u32 {
    raw.and_then(|raw| raw.trim().parse::<u64>().ok())
        .map_or(DEFAULT_WIDTH, |width| {
            width.clamp(u64::from(MIN_WIDTH), u64::from(MAX_WIDTH)) as u32
        })
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

type Kept = HashMap<(u32, u32), (Instant, Arc<Vec<u8>>)>;

struct Shared {
    busy: Mutex<usize>,
    freed: Condvar,
    kept: Mutex<Kept>,
    keep: Duration,
}

impl Shared {
    fn remember(&self, key: (u32, u32), still: Arc<Vec<u8>>) {
        let mut kept = lock(&self.kept);
        let now = Instant::now();
        kept.retain(|_, (at, _)| now.duration_since(*at) < self.keep);
        kept.insert(key, (now, still));
    }

    fn recall(&self, key: (u32, u32)) -> Option<Arc<Vec<u8>>> {
        let mut kept = lock(&self.kept);
        let now = Instant::now();
        kept.retain(|_, (at, _)| now.duration_since(*at) < self.keep);
        kept.get(&key).map(|(_, still)| still.clone())
    }
}

/// Gives a turn back when the still is done, also when the camera panics.
struct Turn(Arc<Shared>);

impl Drop for Turn {
    fn drop(&mut self) {
        let mut busy = lock(&self.0.busy);
        *busy = busy.saturating_sub(1);
        self.0.freed.notify_one();
    }
}

/// Stills of windows, taken by a camera in turns.
pub struct Thumbnails {
    camera: Arc<dyn StillCamera>,
    shared: Arc<Shared>,
    wait: Duration,
}

impl Thumbnails {
    /// Stills from `camera`; a request waits at most `wait`, a still answers repeats for `keep`.
    pub fn new(camera: Arc<dyn StillCamera>, wait: Duration, keep: Duration) -> Thumbnails {
        Thumbnails {
            camera,
            shared: Arc::new(Shared {
                busy: Mutex::new(0),
                freed: Condvar::new(),
                kept: Mutex::new(HashMap::new()),
                keep,
            }),
            wait,
        }
    }

    /// A still of `window` at most `width` pixels wide: a recent one, or a new one taken once a
    /// turn is free. [`StillError::Unavailable`] when that takes longer than the wait; a still
    /// still being taken then keeps its turn until it is done and is kept for the next request.
    pub fn still(&self, window: u32, width: u32) -> Result<Arc<Vec<u8>>, StillError> {
        let key = (window, width);
        if let Some(still) = self.shared.recall(key) {
            return Ok(still);
        }
        let deadline = Instant::now() + self.wait;
        {
            let mut busy = lock(&self.shared.busy);
            while *busy >= AT_ONCE {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(StillError::Unavailable);
                }
                busy = self
                    .shared
                    .freed
                    .wait_timeout(busy, left)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
            *busy += 1;
        }
        let turn = Turn(self.shared.clone());
        let camera = self.camera.clone();
        let (tx, rx) = mpsc::channel();
        let started = std::thread::Builder::new()
            .name("window still".into())
            .spawn(move || {
                let result = camera.capture(window, width).map(Arc::new);
                if let Ok(still) = &result {
                    turn.0.remember(key, still.clone());
                }
                drop(turn);
                let _ = tx.send(result);
            });
        if started.is_err() {
            return Err(StillError::Unavailable);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        rx.recv_timeout(left)
            .unwrap_or(Err(StillError::Unavailable))
    }
}

/// The camera of this computer, where window stills can be taken: ScreenCaptureKit on macOS
/// 14 and later, the X server in an X11 session.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn live() -> Option<Arc<dyn StillCamera>> {
    polter_media::still::stills_supported().then(|| Arc::new(SystemCamera) as Arc<dyn StillCamera>)
}

/// The camera of this computer, where window stills can be taken.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn live() -> Option<Arc<dyn StillCamera>> {
    None
}

/// Stills from `polter_media`.
#[cfg(any(target_os = "macos", target_os = "linux"))]
struct SystemCamera;

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl StillCamera for SystemCamera {
    fn capture(&self, window: u32, width: u32) -> Result<Vec<u8>, StillError> {
        polter_media::still::window_still(window, width).map_err(|error| match error {
            polter_media::MediaError::WindowNotFound => StillError::Gone,
            _ => StillError::Unavailable,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A camera that takes `delay` per still and counts what it does.
    #[derive(Default)]
    struct SlowCamera {
        delay: Duration,
        taken: AtomicUsize,
        now: AtomicUsize,
        most: AtomicUsize,
    }

    impl StillCamera for SlowCamera {
        fn capture(&self, window: u32, width: u32) -> Result<Vec<u8>, StillError> {
            let now = self.now.fetch_add(1, Ordering::SeqCst) + 1;
            self.most.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(self.delay);
            self.now.fetch_sub(1, Ordering::SeqCst);
            self.taken.fetch_add(1, Ordering::SeqCst);
            Ok(format!("{window}@{width}").into_bytes())
        }
    }

    fn camera(delay_ms: u64) -> Arc<SlowCamera> {
        Arc::new(SlowCamera {
            delay: Duration::from_millis(delay_ms),
            ..SlowCamera::default()
        })
    }

    #[test]
    fn widths_default_and_clamp() {
        assert_eq!(still_width(None), 360);
        assert_eq!(still_width(Some("")), 360);
        assert_eq!(still_width(Some("wide")), 360);
        assert_eq!(still_width(Some("-5")), 360);
        assert_eq!(still_width(Some("50")), 120);
        assert_eq!(still_width(Some("200")), 200);
        assert_eq!(still_width(Some(" 480 ")), 480);
        assert_eq!(still_width(Some("99999999999999")), 640);
    }

    #[test]
    fn at_most_two_stills_are_taken_at_once() {
        let camera = camera(60);
        let stills = Arc::new(Thumbnails::new(
            camera.clone(),
            Duration::from_secs(5),
            Duration::ZERO,
        ));
        let askers: Vec<_> = (0..6u32)
            .map(|window| {
                let stills = stills.clone();
                std::thread::spawn(move || stills.still(window, 360))
            })
            .collect();
        for (window, asker) in askers.into_iter().enumerate() {
            let still = asker.join().unwrap().unwrap();
            assert_eq!(*still, format!("{window}@360").into_bytes());
        }
        assert_eq!(camera.most.load(Ordering::SeqCst), AT_ONCE);
        assert_eq!(camera.taken.load(Ordering::SeqCst), 6);
    }

    #[test]
    fn a_slow_still_is_given_up_and_kept_for_the_next_request() {
        let camera = camera(300);
        let stills = Thumbnails::new(
            camera.clone(),
            Duration::from_millis(50),
            Duration::from_secs(5),
        );
        let started = Instant::now();
        assert_eq!(stills.still(7, 360), Err(StillError::Unavailable));
        assert!(started.elapsed() < Duration::from_millis(250));
        // Both turns busy: the next request waits no longer than its own wait.
        assert_eq!(stills.still(8, 360), Err(StillError::Unavailable));
        assert_eq!(stills.still(9, 360), Err(StillError::Unavailable));
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(*stills.still(7, 360).unwrap(), b"7@360".to_vec());
        assert_eq!(camera.taken.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn repeated_requests_get_the_kept_still_for_a_moment() {
        let camera = camera(0);
        let stills = Thumbnails::new(
            camera.clone(),
            Duration::from_secs(1),
            Duration::from_millis(100),
        );
        assert_eq!(*stills.still(3, 360).unwrap(), b"3@360".to_vec());
        assert_eq!(*stills.still(3, 360).unwrap(), b"3@360".to_vec());
        assert_eq!(camera.taken.load(Ordering::SeqCst), 1);
        // Another width is another still.
        assert_eq!(*stills.still(3, 200).unwrap(), b"3@200".to_vec());
        assert_eq!(camera.taken.load(Ordering::SeqCst), 2);
        std::thread::sleep(Duration::from_millis(150));
        stills.still(3, 360).unwrap();
        assert_eq!(camera.taken.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn failures_are_not_kept() {
        struct Failing(AtomicUsize);
        impl StillCamera for Failing {
            fn capture(&self, _window: u32, _width: u32) -> Result<Vec<u8>, StillError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(StillError::Gone)
            }
        }
        let camera = Arc::new(Failing(AtomicUsize::new(0)));
        let stills = Thumbnails::new(
            camera.clone(),
            Duration::from_secs(1),
            Duration::from_secs(5),
        );
        assert_eq!(stills.still(1, 360), Err(StillError::Gone));
        assert_eq!(stills.still(1, 360), Err(StillError::Gone));
        assert_eq!(camera.0.load(Ordering::SeqCst), 2);
    }
}
