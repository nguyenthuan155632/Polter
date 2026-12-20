//! The media engine: one capture + transport pipeline per viewer session, stream updates and
//! display and window switches serialized per session, capture restarts after display changes,
//! cursor shape polling, the watch of a shared window and session bookkeeping.

use std::any::Any;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::Duration;

use crate::capture::{CaptureStream, ScreenFeed};
use crate::colour::ColourFormat;
use crate::error::MediaError;
use crate::limits::CaptureLimits;
use crate::policy::{self, DataChannelMessage};
use crate::queue::SerialQueue;
use crate::source::{
    wakes_window_watch, wanted_capture, CaptureSource, CoverChange, WindowChange, WindowLookup,
    WindowSuccessor, WindowTracker,
};
use crate::sys::{self, ScreenWatch};
use crate::trace::FrameJournal;
use crate::transport::{
    Callback, MediaTransportBackend, MediaTransportOfferOptions, MediaTransportSession, StatsMap,
    Value,
};
use crate::tuning::ContentPriority;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Tailnet peer controlling a session.
#[derive(Clone)]
pub struct ViewerNode {
    /// Stable node ID.
    pub id: String,
    /// The node's tailnet addresses.
    pub ips: Option<Vec<String>>,
    /// The app's own node record, handed back to the hooks.
    pub data: Option<Arc<dyn Any + Send + Sync>>,
}

/// Input injection for one session (keyboard, mouse and other control messages).
pub trait InputSession: Send {
    /// Handles one control message from the viewer.
    fn handle(&mut self, data: &[u8]);
    /// Releases any keys or buttons still held.
    fn release_held(&mut self);
    /// Retargets input to another display or window.
    fn set_source(&mut self, source: CaptureSource);
    /// Retargets input to the window that took the shared window's place (a native tab),
    /// keeping held keys and buttons: the shortcut that switched tabs may still be held.
    fn follow_window(&mut self, source: CaptureSource) {
        self.set_source(source);
    }
}

/// Services of the app the engine relies on.
pub trait EngineHooks: Send + Sync {
    /// Wakes the display and holds (or releases) the display-sleep assertion.
    fn keep_awake(&self, active: bool);
    /// Reserves the control direction with the viewer's host before capture starts.
    fn ensure_not_viewed_by(&self, viewer: &ViewerNode, take_over: bool) -> Result<(), MediaError>;
    /// Network path (`direct`, relay name, …) to a tailnet node, if known.
    fn route_to(&self, viewer_id: &str) -> Option<String>;
    /// Creates the input session for a display or window.
    fn make_input_session(&self, source: CaptureSource) -> Box<dyn InputSession>;
}

/// Looks a shared window up for the window watch.
pub type WindowFollower = Arc<dyn Fn(u32) -> WindowLookup + Send + Sync>;

/// Whether the host's screen is locked or shows the screen saver, for the window watch.
pub type ScreenCoverProbe = Arc<dyn Fn() -> bool + Send + Sync>;

/// Engine settings provided by the app.
#[derive(Debug, Clone, Default)]
pub struct EngineConfig {
    /// Directory for frame traces and RTC event logs of traced sessions (developer builds).
    pub trace_dir: Option<PathBuf>,
    /// Traced sessions use a fixed 6 Mbps benchmark bitrate instead of the live estimate.
    pub benchmark_fixed_rate: bool,
    /// Reason given to the system for the latency-critical activity while sessions exist.
    pub activity_reason: String,
}

/// A viewer's offer and stream settings.
#[derive(Clone)]
pub struct AnswerRequest {
    /// Offer SDP.
    pub sdp: String,
    /// Display to capture; the fallback display when `window_id` is set.
    pub display_id: u32,
    /// Window to capture instead of the whole display.
    pub window_id: Option<u32>,
    /// Frame rate.
    pub fps: i64,
    /// Bitrate cap in Mbps.
    pub max_bitrate_mbps: Option<i64>,
    /// Draw the cursor into the video.
    pub show_cursor: bool,
    /// What matters most in the picture.
    pub priority: ContentPriority,
    /// Requested codec.
    pub codec: Option<String>,
    /// Preferred codec when the request is `auto`.
    pub preferred_codec: Option<String>,
    /// HEVC level verified by the viewer.
    pub hevc_level: Option<i64>,
    /// Colour format the viewer asked for.
    pub colour: ColourFormat,
    /// Largest capture size the viewer can show.
    pub max_capture_size: Option<(i64, i64)>,
    /// Send audio.
    pub audio: bool,
    /// Host addresses for ICE.
    pub local_ips: Vec<String>,
    /// The tailnet viewer, if any.
    pub viewer: Option<ViewerNode>,
    /// Direct (non-tailnet) connection.
    pub direct: bool,
    /// Take over control from the viewer's host if it controls this one.
    pub take_over: bool,
    /// Write frame traces for this session.
    pub trace: bool,
}

impl AnswerRequest {
    /// A request with defaults for the optional settings.
    pub fn new(sdp: String, display_id: u32, fps: i64, local_ips: Vec<String>) -> AnswerRequest {
        AnswerRequest {
            sdp,
            display_id,
            window_id: None,
            fps,
            max_bitrate_mbps: None,
            show_cursor: false,
            priority: ContentPriority::default(),
            codec: None,
            preferred_codec: None,
            hevc_level: None,
            colour: ColourFormat::Standard,
            max_capture_size: None,
            audio: false,
            local_ips,
            viewer: None,
            direct: false,
            take_over: false,
            trace: false,
        }
    }
}

/// Runs closures one at a time in arrival order.
struct SerialGate {
    tickets: Mutex<(u64, u64)>,
    turn: Condvar,
}

impl SerialGate {
    fn new() -> SerialGate {
        SerialGate {
            tickets: Mutex::new((0, 0)),
            turn: Condvar::new(),
        }
    }

    fn run<T>(&self, body: impl FnOnce() -> T) -> T {
        struct Release<'a>(&'a SerialGate);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                lock(&self.0.tickets).1 += 1;
                self.0.turn.notify_all();
            }
        }
        let mut tickets = lock(&self.tickets);
        let ticket = tickets.0;
        tickets.0 += 1;
        while tickets.1 != ticket {
            tickets = self
                .turn
                .wait(tickets)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        drop(tickets);
        let _release = Release(self);
        body()
    }
}

/// Result of a background prepare, awaitable from any thread.
struct WarmupJob {
    cancel: AtomicBool,
    result: Mutex<Option<Result<(), MediaError>>>,
    done: Condvar,
}

impl WarmupJob {
    fn wait(&self) -> Result<(), MediaError> {
        let mut result = lock(&self.result);
        loop {
            if let Some(result) = result.as_ref() {
                return result.clone();
            }
            result = self
                .done
                .wait(result)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    fn finish(&self, outcome: Result<(), MediaError>) {
        *lock(&self.result) = Some(outcome);
        self.done.notify_all();
    }
}

struct SessionCallbacks {
    finished_ok: Callback,
    feed_ended: Callback,
    started_ok: Callback,
    has_failed: Arc<dyn Fn(&MediaError) + Send + Sync>,
    window_released: Arc<dyn Fn(u32) + Send + Sync>,
    window_moved: Arc<dyn Fn(u32, u32) + Send + Sync>,
    follow_window: Arc<dyn Fn(u32) -> Option<WindowLookup> + Send + Sync>,
    screen_covered: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// The running window watch of a session.
struct WindowWatch {
    cancel: Arc<AtomicBool>,
    poke: mpsc::Sender<()>,
}

/// Where a window watch stands with the lock screen and screen saver.
#[derive(Debug, Default)]
struct CoverWatch {
    /// The screen is covered: the session shows its fallback display.
    covered: bool,
    /// The viewer heard that the screen is locked.
    told: bool,
}

struct ViewerPhase {
    source: CaptureSource,
    connected: bool,
    feed_running: bool,
    closed: bool,
    prepare: Option<Arc<WarmupJob>>,
    cursor_cancel: Option<Arc<AtomicBool>>,
    cursor_sent: policy::CursorSent,
    window_watch: Option<WindowWatch>,
}

/// What the size ladder of a session needs from the engine.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux")),
    allow(dead_code, reason = "Windows does not run the size ladder")
)]
struct LadderLink {
    /// The ladder's watch is running.
    started: AtomicBool,
    /// The viewer's bitrate cap in Mbps (`None`: the default cap).
    cap_mbps: Mutex<Option<i64>>,
    /// A fixed benchmark bitrate is in force: the ladder stays off.
    fixed_rate: bool,
    /// What the viewer asked to matter most in the picture; the encoder has it too.
    priority: Mutex<ContentPriority>,
}

struct LiveViewer {
    weak_self: Weak<LiveViewer>,
    transport: Arc<dyn MediaTransportSession>,
    capture: ScreenFeed,
    viewer: Option<ViewerNode>,
    direct: bool,
    controls: Mutex<Box<dyn InputSession>>,
    st: Mutex<ViewerPhase>,
    gate: SerialGate,
    callbacks: SessionCallbacks,
    hop: SerialQueue,
    ladder: LadderLink,
}

/// Delays between capture restart attempts.
const RESTART_RETRY_DELAYS_MS: [u64; 4] = [0, 350, 750, 1500];
/// Interval of the cursor shape poll.
const CURSOR_POLL_INTERVAL: Duration = Duration::from_millis(75);
/// Interval of the size ladder's look at the bitrate and the motion.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const LADDER_INTERVAL: Duration = Duration::from_millis(500);
/// Delay before restarting capture after a display change.
const CAPTURE_RESTART_DELAY: Duration = Duration::from_millis(300);
/// Interval of the shared window's lookup.
const WINDOW_POLL_INTERVAL: Duration = Duration::from_millis(150);
/// When the extra lookups after a press or key (which may switch tabs) are made, after it.
/// A lookup costs well under a millisecond; a burst of input gets one series, not one per key.
const WINDOW_POKE_SERIES_MS: [u64; 6] = [25, 40, 55, 75, 150, 300];

/// When the window watch looks next: every [`WINDOW_POLL_INTERVAL`], and a series of quick
/// lookups after input.
#[derive(Debug)]
struct WatchSchedule {
    series: std::collections::VecDeque<std::time::Instant>,
    last: std::time::Instant,
}

impl WatchSchedule {
    fn new(now: std::time::Instant) -> WatchSchedule {
        WatchSchedule {
            series: std::collections::VecDeque::new(),
            last: now,
        }
    }

    /// Input arrived at `now`: starts a series unless one is under way.
    fn poke(&mut self, now: std::time::Instant) {
        if self.series.is_empty() {
            self.series = WINDOW_POKE_SERIES_MS
                .iter()
                .map(|ms| now + Duration::from_millis(*ms))
                .collect();
        }
    }

    /// When the next lookup is due.
    fn due(&self) -> std::time::Instant {
        let regular = self.last + WINDOW_POLL_INTERVAL;
        self.series
            .front()
            .map_or(regular, |&next| next.min(regular))
    }

    /// A lookup is made at `now`: drops the series points it covers.
    fn looked(&mut self, now: std::time::Instant) {
        self.last = now;
        while self.series.front().is_some_and(|&at| at <= now) {
            self.series.pop_front();
        }
    }
}

impl LiveViewer {
    fn is_shut(&self) -> bool {
        lock(&self.st).closed
    }

    fn source(&self) -> CaptureSource {
        lock(&self.st).source
    }

    /// Records the new source and retargets input; a window left behind is released and a new
    /// window is watched.
    fn set_source(&self, source: CaptureSource) {
        let previous = std::mem::replace(&mut lock(&self.st).source, source);
        lock(&self.controls).set_source(source);
        if previous.window_id() == source.window_id() {
            return;
        }
        if let Some(window) = previous.window_id() {
            self.stop_window_watch();
            (self.callbacks.window_released)(window);
        }
        if source.window_id().is_some() {
            self.watch_window();
        }
    }

    fn stop_window_watch(&self) {
        if let Some(watch) = lock(&self.st).window_watch.take() {
            watch.cancel.store(true, Ordering::SeqCst);
        }
    }

    /// Looks at the shared window again soon (after input that may have switched tabs).
    fn poke_window_watch(&self) {
        if let Some(watch) = &lock(&self.st).window_watch {
            let _ = watch.poke.send(());
        }
    }

    /// Follows the shared window: resizes the stream with it, moves to the tab that takes its
    /// place, tells the viewer when it hides, shows, changes size or moves, and returns to the
    /// fallback display once it is gone. While the screen is locked or shows the screen saver
    /// the fallback display is shown instead and the window is not looked up.
    fn watch_window(&self) {
        let cancel = Arc::new(AtomicBool::new(false));
        let (poke, poked) = mpsc::channel();
        let watch = WindowWatch {
            cancel: Arc::clone(&cancel),
            poke,
        };
        if let Some(old) = lock(&self.st).window_watch.replace(watch) {
            old.cancel.store(true, Ordering::SeqCst);
        }
        let weak = self.weak_self.clone();
        std::thread::spawn(move || {
            let mut tracker: Option<WindowTracker> = None;
            let mut schedule = WatchSchedule::new(std::time::Instant::now());
            let mut cover = CoverWatch::default();
            // A window picked under the lock screen gives way to the display at once.
            if let Some(session) = weak.upgrade() {
                if let Some(window) = session.source().window_id() {
                    if !cancel.load(Ordering::SeqCst) && !session.is_shut() {
                        session.follow_cover(window, &mut cover);
                    }
                }
            }
            loop {
                let wait = schedule
                    .due()
                    .saturating_duration_since(std::time::Instant::now());
                match poked.recv_timeout(wait) {
                    Ok(()) => {
                        while poked.try_recv().is_ok() {}
                        schedule.poke(std::time::Instant::now());
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                schedule.looked(std::time::Instant::now());
                if cancel.load(Ordering::SeqCst) {
                    return;
                }
                let Some(session) = weak.upgrade() else {
                    return;
                };
                if session.is_shut() {
                    return;
                }
                let Some(window) = session.source().window_id() else {
                    return;
                };
                if session.follow_cover(window, &mut cover) {
                    // Read afresh once the screen is open again: size, place, gone.
                    tracker = None;
                    continue;
                }
                if tracker.as_ref().is_some_and(|t| t.window() != window) {
                    tracker = None;
                }
                let Some(seen) = (session.callbacks.follow_window)(window) else {
                    continue;
                };
                let seen_ms = FrameJournal::host_ms();
                let tracker = tracker.get_or_insert_with(|| {
                    // The size the stream was prepared at, else the size seen now.
                    let seen_size = match &seen {
                        WindowLookup::Present(g) => (g.width, g.height),
                        WindowLookup::Moved(to) => (to.geometry.width, to.geometry.height),
                        WindowLookup::Gone => (0.0, 0.0),
                    };
                    WindowTracker::new(window, session.capture.window_size().unwrap_or(seen_size))
                });
                for change in tracker.observe(seen) {
                    if cancel.load(Ordering::SeqCst) {
                        return;
                    }
                    session.on_window_change(window, change, seen_ms);
                }
            }
        });
    }

    /// Follows the lock screen and screen saver for the shared `window`: shows the fallback
    /// display while the screen is covered and the window again after. True while covered or
    /// just uncovered, when the window is not looked up.
    fn follow_cover(&self, window: u32, watch: &mut CoverWatch) -> bool {
        if (self.callbacks.screen_covered)() {
            let entering = !watch.covered;
            if entering {
                *watch = CoverWatch {
                    covered: true,
                    told: false,
                };
            }
            self.show_cover(window, entering, &mut watch.told);
            return true;
        }
        if !watch.covered {
            return false;
        }
        *watch = CoverWatch::default();
        self.leave_cover(window);
        true
    }

    /// Shows the fallback display of the shared `window` with input aimed at it, keeping the
    /// window as the source, and tells the viewer until it heard. Called at every look while
    /// the screen is covered: a capture restarted on the window meanwhile is moved back.
    fn show_cover(&self, window: u32, entering: bool, told: &mut bool) {
        let _ = self.switch_in_turn(|| {
            if self.is_shut() || self.source().window_id() != Some(window) {
                return Ok(());
            }
            self.await_warmup()?;
            let fallback = wanted_capture(self.source(), true);
            let on_window = self.capture.stream().is_some() && self.capture.source() != fallback;
            if on_window {
                if let Err(error) = self.capture.switch_source(fallback, None, None) {
                    eprintln!("Showing the display under the lock screen failed: {error}");
                    return Err(error);
                }
            }
            if entering || on_window {
                lock(&self.controls).set_source(fallback);
            }
            if !*told {
                *told = self
                    .transport
                    .send_data_channel_text(&CoverChange::Locked.message());
            }
            Ok(())
        });
    }

    /// Shows the shared `window` again after the screen was covered, with input aimed at it,
    /// and tells the viewer; a window that cannot be shown any more is left as if closed.
    fn leave_cover(&self, window: u32) {
        let back = self.switch_in_turn(|| {
            if self.is_shut() || self.source().window_id() != Some(window) {
                return Ok(());
            }
            self.await_warmup()?;
            let source = wanted_capture(self.source(), false);
            if self.capture.stream().is_some() && self.capture.source() != source {
                self.capture.switch_source(source, None, None)?;
            }
            lock(&self.controls).set_source(source);
            self.post_text(&CoverChange::Unlocked(self.capture.window_size()).message());
            Ok(())
        });
        if let Err(error) = back {
            eprintln!("Return to the window after the lock screen failed: {error}");
            self.on_window_change(window, WindowChange::Closed, FrameJournal::host_ms());
        }
    }

    /// Looks at the shared window now and, if another tab took its place, moves there before
    /// returning (the viewer is told before anything answered after this).
    fn follow_now(&self) {
        let Some(window) = self.source().window_id() else {
            return;
        };
        if let Some(WindowLookup::Moved(to)) = (self.callbacks.follow_window)(window) {
            self.move_window(window, to, FrameJournal::host_ms());
        }
    }

    /// Shows `to` instead of `from` in place: same fallback display and stream settings, input
    /// aimed at it without releasing what is held, the viewer told. Moves are made and told in
    /// turn, so the viewer hears them in the order they happened.
    fn move_window(&self, from: u32, to: WindowSuccessor, detected_ms: f64) {
        let moved = self.switch_in_turn(|| {
            if self.is_shut() || self.source().window_id() != Some(from) {
                return Ok(());
            }
            self.await_warmup()?;
            let next = CaptureSource::Window {
                window: to.window,
                display: self.source().display_id(),
            };
            if self.capture.stream().is_some() {
                if let Err(error) = self.capture.follow_window(next, detected_ms) {
                    eprintln!("Following the window failed: {error}");
                    return Err(error);
                }
            }
            lock(&self.st).source = next;
            self.post_text(
                &WindowChange::Moved {
                    from,
                    to: to.clone(),
                }
                .message(),
            );
            (self.callbacks.window_moved)(from, to.window);
            // Last: a press waiting for the old tab to come forward holds the input.
            lock(&self.controls).follow_window(next);
            Ok(())
        });
        if moved.is_err() {
            self.on_window_change(from, WindowChange::Closed, detected_ms);
        }
    }

    fn on_window_change(&self, window: u32, change: WindowChange, seen_ms: f64) {
        match change {
            WindowChange::Moved { from, to } => self.move_window(from, to, seen_ms),
            WindowChange::Closed => {
                let _ = self.switch_in_turn(|| {
                    if self.is_shut() || self.source().window_id() != Some(window) {
                        return Ok(());
                    }
                    self.await_warmup()?;
                    let fallback = CaptureSource::Display(self.source().display_id());
                    if self.capture.stream().is_some() {
                        if let Err(error) = self.capture.switch_source(fallback, None, None) {
                            eprintln!("Return to the display failed: {error}");
                            (self.callbacks.has_failed)(&error);
                            (self.callbacks.finished_ok)();
                            return Err(error);
                        }
                    }
                    self.leave_window(window);
                    Ok(())
                });
            }
            WindowChange::Resized(..) => {
                let message = change.message();
                let _ = self.switch_in_turn(|| {
                    if self.is_shut() || self.source().window_id() != Some(window) {
                        return Ok(());
                    }
                    self.await_warmup()?;
                    self.capture.reload_geometry()
                });
                self.post_text(&message);
            }
            WindowChange::Hidden | WindowChange::Visible => self.post_text(&change.message()),
        }
    }

    /// Makes the fallback display the source after the shared window closed (the capture is
    /// already off the window) and tells the viewer.
    fn leave_window(&self, window: u32) {
        if self.source().window_id() != Some(window) {
            return;
        }
        self.set_source(CaptureSource::Display(self.source().display_id()));
        self.post_text(&WindowChange::Closed.message());
    }

    fn switch_in_turn<T>(
        &self,
        body: impl FnOnce() -> Result<T, MediaError>,
    ) -> Result<T, MediaError> {
        self.gate.run(body)
    }

    fn begin_warmup(
        &self,
        source: CaptureSource,
        fps: i64,
        limits: CaptureLimits,
        size_limit: Option<(i64, i64)>,
        show_cursor: bool,
    ) {
        let task = Arc::new(WarmupJob {
            cancel: AtomicBool::new(false),
            result: Mutex::new(None),
            done: Condvar::new(),
        });
        lock(&self.st).prepare = Some(Arc::clone(&task));
        let weak = self.weak_self.clone();
        std::thread::spawn(move || {
            let outcome = match weak.upgrade() {
                Some(session) => {
                    session.prepare_body(&task, source, fps, limits, size_limit, show_cursor)
                }
                None => Err(MediaError::SessionClosed),
            };
            task.finish(outcome);
        });
    }

    fn prepare_body(
        &self,
        task: &WarmupJob,
        source: CaptureSource,
        fps: i64,
        limits: CaptureLimits,
        size_limit: Option<(i64, i64)>,
        show_cursor: bool,
    ) -> Result<(), MediaError> {
        if self.is_shut() {
            return Err(MediaError::SessionClosed);
        }
        let result = (|| {
            self.capture.prepare(
                source,
                fps,
                limits,
                size_limit,
                show_cursor,
                Some(&task.cancel),
            )?;
            let stream = match self.capture.stream() {
                Some(stream) if !self.is_shut() => stream,
                _ => {
                    if let Some(orphan) = self.capture.unhook_feed() {
                        self.capture.drop_output(&orphan);
                    }
                    return Err(MediaError::SessionClosed);
                }
            };
            stream.begin_feed()?;
            if self.is_shut() {
                let _ = stream.end_feed();
                let detached = self.capture.unhook_feed().unwrap_or(stream);
                self.capture.drop_output(&detached);
                return Err(MediaError::SessionClosed);
            }
            let connected = {
                let mut st = lock(&self.st);
                st.feed_running = true;
                st.connected
            };
            if connected {
                self.capture.request_keyframe();
                (self.callbacks.started_ok)();
            }
            Ok(())
        })();
        if let Err(error) = &result {
            if !self.is_shut() {
                (self.callbacks.has_failed)(error);
                eprintln!("Capture start failed: {error}");
                (self.callbacks.finished_ok)();
            }
        }
        result
    }

    fn await_warmup(&self) -> Result<(), MediaError> {
        let task = lock(&self.st).prepare.clone();
        match task {
            Some(task) => task.wait(),
            None => Ok(()),
        }
    }

    fn has_prepare_task(&self) -> bool {
        lock(&self.st).prepare.is_some()
    }

    fn restart_feed(&self) {
        if self.is_shut() || !self.has_prepare_task() {
            return;
        }
        let _ = self.switch_in_turn(|| {
            if self.is_shut() || !self.has_prepare_task() {
                return Ok(());
            }
            self.await_warmup()?;
            if self.is_shut() {
                return Ok(());
            }
            self.rebuild_feed();
            Ok(())
        });
    }

    fn fill_missing_feed(
        &self,
        source: CaptureSource,
        fps: Option<i64>,
        show_cursor: Option<bool>,
    ) -> Result<(), MediaError> {
        if self.is_shut() {
            return Err(MediaError::SessionClosed);
        }
        if fps.is_some() || show_cursor.is_some() {
            self.capture.update(fps, show_cursor)?;
        }
        self.capture.clear_frame_state();
        self.launch_feed(source)
    }

    fn launch_feed(&self, source: CaptureSource) -> Result<(), MediaError> {
        let result = (|| {
            self.capture.reprepare(source)?;
            let fresh_feed = match self.capture.stream() {
                Some(stream) if !self.is_shut() => stream,
                _ => {
                    if let Some(orphan) = self.capture.unhook_feed() {
                        self.capture.drop_output(&orphan);
                    }
                    return Ok(());
                }
            };
            fresh_feed.begin_feed()?;
            if self.is_shut() {
                let _ = fresh_feed.end_feed();
                let detached = self.capture.unhook_feed().unwrap_or(fresh_feed);
                self.capture.drop_output(&detached);
                return Ok(());
            }
            lock(&self.st).feed_running = true;
            Ok(())
        })();
        if result.is_err() {
            if let Some(failed) = self.capture.unhook_feed() {
                self.capture.drop_output(&failed);
            }
        }
        result
    }

    fn rebuild_feed(&self) {
        if let Some(old_stream) = self.capture.unhook_feed() {
            let was_started = {
                let mut st = lock(&self.st);
                std::mem::replace(&mut st.feed_running, false)
            };
            if was_started {
                let _ = old_stream.end_feed();
            }
            self.capture.drop_output(&old_stream);
        }
        self.capture.clear_frame_state();
        if self.is_shut() {
            return;
        }

        let mut latest_fault: Option<MediaError> = None;
        for pause_ms in RESTART_RETRY_DELAYS_MS {
            if pause_ms > 0 {
                std::thread::sleep(Duration::from_millis(pause_ms));
            }
            if self.is_shut() {
                return;
            }
            let source = self.source();
            match self.launch_feed(source) {
                Ok(()) => return,
                Err(MediaError::WindowNotFound) if source.window_id().is_some() => {
                    // The window went away with the display change: carry on with the display.
                    if let Some(window) = source.window_id() {
                        self.leave_window(window);
                    }
                    latest_fault = Some(MediaError::WindowNotFound);
                }
                Err(error) => latest_fault = Some(error),
            }
        }
        if let Some(error) = latest_fault {
            if !self.is_shut() {
                (self.callbacks.has_failed)(&error);
                eprintln!("Screen capture restart failed: {error}");
                (self.callbacks.finished_ok)();
            }
        }
    }

    fn attach_hooks(&self) {
        let weak = self.weak_self.clone();
        let hop = self.hop.clone();
        self.capture.set_did_stop(Some(Arc::new(move || {
            let weak = weak.clone();
            hop.exec_async(move || {
                let Some(session) = weak.upgrade() else {
                    return;
                };
                if session.is_shut() {
                    return;
                }
                (session.callbacks.feed_ended)();
            });
        })));

        let capture = self.capture.clone();
        self.transport
            .set_on_frame_dropped(Some(Arc::new(move || capture.count_skip())));
        let capture = self.capture.clone();
        self.transport
            .set_on_keyframe_request(Some(Arc::new(move || capture.request_keyframe())));

        let weak = self.weak_self.clone();
        self.transport.set_on_connected(Some(Arc::new(move || {
            let Some(session) = weak.upgrade() else {
                return;
            };
            let feed_running = {
                let mut st = lock(&session.st);
                if st.closed || st.connected {
                    return;
                }
                st.connected = true;
                st.feed_running
            };
            session.watch_cursor();
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            session.watch_ladder();
            if feed_running {
                session.capture.request_keyframe();
                (session.callbacks.started_ok)();
            }
        })));

        let weak = self.weak_self.clone();
        self.transport.set_on_disconnected(Some(Arc::new(move || {
            if let Some(session) = weak.upgrade() {
                (session.callbacks.finished_ok)();
            }
        })));

        let weak = self.weak_self.clone();
        self.transport
            .set_on_data_channel_message(Some(Arc::new(move |data: &[u8]| {
                let Some(session) = weak.upgrade() else {
                    return;
                };
                if session.is_shut() {
                    return;
                }
                match policy::classify_data_channel_message(data) {
                    DataChannelMessage::Control => {
                        lock(&session.controls).handle(data);
                        if wakes_window_watch(data) {
                            session.poke_window_watch();
                        }
                    }
                    DataChannelMessage::PictureReady => session.capture.viewer_painted(),
                    DataChannelMessage::RequestKeyframe => session.capture.request_keyframe(),
                }
            })));
    }

    fn announce_direction(&self) {
        self.post_text("direction-switched");
    }

    fn post_text(&self, text: &str) {
        self.transport.send_data_channel_text(text);
    }

    fn shutdown(&self) {
        self.stop_window_watch();
        let cursor_cancel = {
            let mut st = lock(&self.st);
            st.closed = true;
            if let Some(task) = st.prepare.take() {
                task.cancel.store(true, Ordering::SeqCst);
            }
            st.cursor_cancel.take()
        };
        if let Some(cancel) = cursor_cancel {
            cancel.store(true, Ordering::SeqCst);
        }
        lock(&self.controls).release_held();
        if let Some(window) = self.source().window_id() {
            (self.callbacks.window_released)(window);
        }
        self.capture.stop();
        self.transport.close();
        let stream = self.capture.unhook_feed();
        let was_started = {
            let mut st = lock(&self.st);
            std::mem::replace(&mut st.feed_running, false)
        };
        match stream {
            Some(stream) if was_started => {
                let capture = self.capture.clone();
                std::thread::spawn(move || stop_and_remove(capture, stream));
            }
            Some(stream) => self.capture.drop_output(&stream),
            None => {}
        }
    }

    fn watch_cursor(&self) {
        let cancel = {
            let mut st = lock(&self.st);
            if st.cursor_cancel.is_some() {
                return;
            }
            let cancel = Arc::new(AtomicBool::new(false));
            st.cursor_cancel = Some(Arc::clone(&cancel));
            cancel
        };
        let weak = self.weak_self.clone();
        std::thread::spawn(move || loop {
            if cancel.load(Ordering::SeqCst) {
                return;
            }
            let Some(session) = weak.upgrade() else {
                return;
            };
            if session.is_shut() {
                return;
            }
            let capture = session.capture.clone();
            drop(session);
            let Some(report) = sys::cursor_report(&capture, &cancel) else {
                return;
            };
            let Some(session) = weak.upgrade() else {
                return;
            };
            let messages = {
                let mut st = lock(&session.st);
                policy::cursor_messages(&mut st.cursor_sent, report)
            };
            for text in messages {
                session.post_text(&text);
            }
            drop(session);
            std::thread::sleep(CURSOR_POLL_INTERVAL);
        });
    }

    /// Records the viewer's bitrate cap for the size ladder.
    fn note_bitrate_cap(&self, max_bitrate_mbps: Option<i64>, update_bitrate: bool) {
        if update_bitrate {
            *lock(&self.ladder.cap_mbps) = max_bitrate_mbps;
        }
    }

    /// Starts the size ladder: twice a second it looks at the encoder's target bitrate and the
    /// motion and moves the capture to the step the ladder picks. Off with a fixed bitrate.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn watch_ladder(&self) {
        if self.ladder.fixed_rate || self.ladder.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = self.weak_self.clone();
        std::thread::spawn(move || {
            let mut ladder = crate::ladder::SizeLadder::new();
            let opened = std::time::Instant::now();
            let mut seen_pictures: Option<(u64, std::time::Instant)> = None;
            loop {
                std::thread::sleep(LADDER_INTERVAL);
                let Some(session) = weak.upgrade() else {
                    return;
                };
                if session.is_shut() {
                    return;
                }
                let Some(view) = session.capture.ladder_view() else {
                    continue;
                };
                let now = std::time::Instant::now();
                let content_fps = match seen_pictures {
                    Some((pictures, at)) if now > at => {
                        view.pictures.saturating_sub(pictures) as f64
                            / now.duration_since(at).as_secs_f64()
                    }
                    _ => 0.0,
                };
                seen_pictures = Some((view.pictures, now));
                let idle_ms = if view.latest_picture_ns > 0 {
                    (crate::clock::monotonic_host_ns() - view.latest_picture_ns).max(0) / 1_000_000
                } else {
                    0
                };
                let target_bps = match session.transport.stats(true).get("targetBitrate") {
                    Some(Value::Int(bps)) => *bps,
                    Some(Value::Double(bps)) => *bps as i64,
                    _ => 0,
                };
                let cap_bps = policy::bitrate_cap_bps(*lock(&session.ladder.cap_mbps));
                let target_bps = target_bps.min(cap_bps);
                // A step the capture could not apply leaves the previous one in force.
                ladder.adopt(view.step);
                let sample = crate::ladder::LadderSample {
                    now_ms: i64::try_from(now.duration_since(opened).as_millis())
                        .unwrap_or(i64::MAX),
                    full: view.full,
                    fps: view.fps,
                    codec: view.codec,
                    target_bps,
                    cap_bps,
                    fixed_rate: false,
                    content_fps,
                    idle_ms,
                    priority: *lock(&session.ladder.priority),
                };
                let Some(step) = ladder.tick(&sample) else {
                    continue;
                };
                let _ = session.switch_in_turn(|| {
                    if session.is_shut() {
                        return Ok(());
                    }
                    session.capture.set_size_step(step)
                });
            }
        });
    }

    /// Adds the size ladder's step and scale and the content priority to `stats`.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn add_ladder_stats(&self, stats: &mut StatsMap) {
        let step = self.capture.size_step();
        stats.insert("captureStep".into(), Value::Int(step as i64));
        stats.insert(
            "captureScale".into(),
            Value::Double(crate::ladder::step_scale(step)),
        );
        #[cfg(target_os = "linux")]
        stats.insert(
            "captureMemory".into(),
            Value::Str(self.capture.capture_memory().to_string()),
        );
        let priority = *lock(&self.ladder.priority);
        stats.insert(
            "contentPriority".into(),
            Value::Str(priority.name().to_string()),
        );
    }
}

fn stop_and_remove(capture: ScreenFeed, stream: CaptureStream) {
    let _ = stream.end_feed();
    capture.drop_output(&stream);
    if let Some(trace) = capture.trace() {
        trace.flush();
    }
}

struct EngineState {
    sessions: HashMap<String, Arc<LiveViewer>>,
    watch: ScreenWatch,
    restart_generation: u64,
    latest_failure: Option<String>,
    when_idle: Option<Callback>,
    when_count_changes: Option<Arc<dyn Fn(usize) + Send + Sync>>,
    when_window_released: Option<Arc<dyn Fn(u32) + Send + Sync>>,
    when_window_moved: Option<Arc<dyn Fn(u32, u32) + Send + Sync>>,
    window_follower: Option<WindowFollower>,
    screen_cover_probe: Option<ScreenCoverProbe>,
}

struct EngineInner {
    weak_self: Weak<EngineInner>,
    backend: Arc<dyn MediaTransportBackend>,
    hooks: Arc<dyn EngineHooks>,
    config: EngineConfig,
    hop: SerialQueue,
    state: Mutex<EngineState>,
}

/// Media engine managing every viewer session of the host.
#[derive(Clone)]
pub struct StreamHub {
    inner: Arc<EngineInner>,
}

impl EngineInner {
    fn sessions_snapshot(&self) -> Vec<(String, Arc<LiveViewer>)> {
        lock(&self.state)
            .sessions
            .iter()
            .map(|(id, session)| (id.clone(), Arc::clone(session)))
            .collect()
    }

    fn session(&self, id: &str) -> Option<Arc<LiveViewer>> {
        lock(&self.state).sessions.get(id).cloned()
    }

    fn is_current(&self, id: &str, session: &Arc<LiveViewer>) -> bool {
        lock(&self.state)
            .sessions
            .get(id)
            .is_some_and(|current| Arc::ptr_eq(current, session))
    }

    fn queue_feed_restart(&self) {
        let generation = {
            let mut state = lock(&self.state);
            if state.sessions.is_empty() {
                return;
            }
            state.restart_generation += 1;
            state.restart_generation
        };
        let weak = self.weak_self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(CAPTURE_RESTART_DELAY);
            let Some(engine) = weak.upgrade() else {
                return;
            };
            {
                let state = lock(&engine.state);
                if state.restart_generation != generation || state.sessions.is_empty() {
                    return;
                }
            }
            engine.restart_live_feeds(generation);
        });
    }

    fn restart_live_feeds(&self, generation: u64) {
        for (id, session) in self.sessions_snapshot() {
            let cancelled = lock(&self.state).restart_generation != generation;
            if cancelled || !self.is_current(&id, &session) {
                continue;
            }
            session.restart_feed();
        }
    }

    /// A session no longer shows `window`.
    fn window_released(&self, window: u32) {
        let callback = lock(&self.state).when_window_released.clone();
        if let Some(callback) = callback {
            callback(window);
        }
    }

    fn refresh_activity(&self) {
        let (count, on_count_changed) = {
            let state = lock(&self.state);
            (state.sessions.len(), state.when_count_changes.clone())
        };
        self.hooks.keep_awake(count > 0);
        if let Some(callback) = on_count_changed {
            callback(count);
        }
        let mut state = lock(&self.state);
        let active = !state.sessions.is_empty();
        if !active {
            state.restart_generation += 1;
        }
        state.watch.set_active(active, &self.config.activity_reason);
    }

    fn close(&self, session_id: &str) {
        let removed = lock(&self.state).sessions.remove(session_id);
        if let Some(session) = &removed {
            session.shutdown();
        }
        self.refresh_activity();
        let all_closed = {
            let state = lock(&self.state);
            if removed.is_some() && state.sessions.is_empty() {
                state.when_idle.clone()
            } else {
                None
            }
        };
        if let Some(callback) = all_closed {
            callback();
        }
    }
}

impl StreamHub {
    /// Creates an engine on top of a transport backend and the app's hooks.
    pub fn new(
        backend: Arc<dyn MediaTransportBackend>,
        hooks: Arc<dyn EngineHooks>,
        config: EngineConfig,
    ) -> StreamHub {
        let inner = Arc::new_cyclic(|weak: &Weak<EngineInner>| {
            let hop = SerialQueue::new("media.engine");
            let notify = {
                let weak = weak.clone();
                let hop = hop.clone();
                Arc::new(move || {
                    let weak = weak.clone();
                    hop.exec_async(move || {
                        if let Some(engine) = weak.upgrade() {
                            engine.queue_feed_restart();
                        }
                    });
                })
            };
            EngineInner {
                weak_self: weak.clone(),
                backend,
                hooks,
                config,
                hop,
                state: Mutex::new(EngineState {
                    sessions: HashMap::new(),
                    watch: ScreenWatch::new(notify),
                    restart_generation: 0,
                    latest_failure: None,
                    when_idle: None,
                    when_count_changes: None,
                    when_window_released: None,
                    when_window_moved: None,
                    window_follower: None,
                    screen_cover_probe: None,
                }),
            }
        });
        StreamHub { inner }
    }

    /// Sets the callback fired when the last session closes.
    pub fn set_on_all_sessions_closed(&self, callback: Option<Callback>) {
        lock(&self.inner.state).when_idle = callback;
    }

    /// Sets the callback fired with the session count whenever it may have changed.
    pub fn set_on_session_count_changed(&self, callback: Option<Arc<dyn Fn(usize) + Send + Sync>>) {
        lock(&self.inner.state).when_count_changes = callback;
    }

    /// Sets the callback fired with a window's number when a session stops showing it: the
    /// session switched away, the window closed, or the session ended. Every window handed to
    /// [`Self::answer`] or [`Self::switch_source`] is released once, also when the call fails,
    /// unless it was the session's window already.
    pub fn set_on_window_released(&self, callback: Option<Arc<dyn Fn(u32) + Send + Sync>>) {
        lock(&self.inner.state).when_window_released = callback;
    }

    /// Sets how the window watch looks a shared window up (without one, sessions are not told
    /// about their window's changes).
    pub fn set_window_follower(&self, follower: Option<WindowFollower>) {
        lock(&self.inner.state).window_follower = follower;
    }

    /// Sets how the window watch learns that the screen is locked or shows the screen saver
    /// (without one, a shared window is always shown). A session sharing a window shows its
    /// fallback display meanwhile, so the lock screen can be seen and typed into, and the
    /// window again once the screen is open; the viewer is told with `locked` and `unlocked`.
    pub fn set_screen_cover_probe(&self, probe: Option<ScreenCoverProbe>) {
        lock(&self.inner.state).screen_cover_probe = probe;
    }

    /// Sets the callback fired with `(from, to)` when a session moved from a window to the one
    /// that took its place (a native tab); `from` is not released then, the share moves on.
    pub fn set_on_window_moved(&self, callback: Option<Arc<dyn Fn(u32, u32) + Send + Sync>>) {
        lock(&self.inner.state).when_window_moved = callback;
    }

    /// What a session captures; `None` when it is gone.
    pub fn session_source(&self, session_id: &str) -> Option<CaptureSource> {
        self.inner
            .session(session_id)
            .map(|session| session.source())
    }

    /// Moves a session sharing a window to the tab that took its place, if one did, telling the
    /// viewer before returning; then what it captures. `None` when the session is gone.
    pub fn follow_window(&self, session_id: &str) -> Option<CaptureSource> {
        let session = self.inner.session(session_id)?;
        session.follow_now();
        Some(session.source())
    }

    /// Codecs the backend can send.
    pub fn supported_codecs(&self) -> Vec<String> {
        self.inner.backend.supported_codecs()
    }

    /// Colour formats beyond the standard one the transport backend can send.
    pub fn supported_colours(&self) -> Vec<String> {
        self.inner.backend.supported_colours()
    }

    /// Number of sessions.
    pub fn live_sessions(&self) -> usize {
        lock(&self.inner.state).sessions.len()
    }

    /// Message of the last capture start failure, cleared when a session starts streaming.
    pub fn latest_failure(&self) -> Option<String> {
        lock(&self.inner.state).latest_failure.clone()
    }

    /// Sets the last session error.
    pub fn set_last_session_error(&self, error: Option<String>) {
        lock(&self.inner.state).latest_failure = error;
    }

    /// One summary per session, sorted by session ID.
    pub fn session_reports(&self) -> Vec<StatsMap> {
        let mut sessions = self.inner.sessions_snapshot();
        sessions.sort_by(|a, b| a.0.cmp(&b.0));
        let mut summaries = Vec::new();
        for (id, session) in sessions {
            let snap = session.transport.snapshot();
            if !self.inner.is_current(&id, &session) {
                continue;
            }
            let mut summary = StatsMap::new();
            summary.insert("id".into(), Value::Str(id.clone()));
            summary.insert("direct".into(), Value::Bool(session.direct));
            summary.insert("connectionState".into(), Value::Str(snap.connection_state));
            summary.insert("iceState".into(), Value::Str(snap.ice_state));
            if let Some(encoder) = snap.encoder {
                summary.insert("encoder".into(), Value::Str(encoder));
            }
            if let Some(width) = snap.width {
                summary.insert("width".into(), Value::Int(width));
            }
            if let Some(height) = snap.height {
                summary.insert("height".into(), Value::Int(height));
            }
            if let Some(frames) = snap.frames_encoded {
                summary.insert("framesEncoded".into(), Value::Int(frames));
            }
            if let Some(fps) = snap.fps {
                summary.insert("fps".into(), Value::Double(fps));
            }
            if !session.direct {
                if let Some(viewer) = &session.viewer {
                    if let Some(path) = self.inner.hooks.route_to(&viewer.id) {
                        summary.insert("networkPath".into(), Value::Str(path));
                    }
                }
            }
            summaries.push(summary);
        }
        summaries
    }

    /// Whether a session is controlled by the tailnet node `node_id`.
    pub fn is_driven_by(&self, node_id: &str) -> bool {
        lock(&self.inner.state)
            .sessions
            .values()
            .any(|s| s.viewer.as_ref().is_some_and(|v| v.id == node_id))
    }

    /// Whether a session's viewer has the tailnet address `address`.
    pub fn is_watched_from(&self, address: Option<&str>) -> bool {
        let Some(address) = address else {
            return false;
        };
        lock(&self.inner.state)
            .sessions
            .values()
            .any(|s| viewer_has_address(s, address))
    }

    /// Closes every direct (non-tailnet) session.
    pub fn drop_gate_viewers(&self) {
        let ids: Vec<String> = lock(&self.inner.state)
            .sessions
            .iter()
            .filter(|(_, s)| s.direct)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            self.close(&id);
        }
    }

    /// Tells the viewers at `address` that the control direction switched and closes them.
    pub fn drop_viewers(&self, address: Option<&str>) {
        let Some(address) = address else {
            return;
        };
        let matching: Vec<(String, Arc<LiveViewer>)> = self
            .inner
            .sessions_snapshot()
            .into_iter()
            .filter(|(_, s)| viewer_has_address(s, address))
            .collect();
        for (id, session) in matching {
            session.announce_direction();
            self.close(&id);
        }
    }

    /// Answers a viewer's offer: creates the session, reserves the control direction,
    /// negotiates and starts preparing capture. Returns `(session ID, answer SDP)`.
    pub fn answer(&self, request: AnswerRequest) -> Result<(String, String), MediaError> {
        let engine = &self.inner;
        let id = sys::new_session_id();
        let source = match request.window_id {
            Some(window) => CaptureSource::Window {
                window,
                display: request.display_id,
            },
            None => CaptureSource::Display(request.display_id),
        };
        let transport = match engine.backend.make_session() {
            Ok(transport) => transport,
            Err(error) => {
                if let Some(window) = source.window_id() {
                    engine.window_released(window);
                }
                return Err(error);
            }
        };
        // The transport's encoder lives as long as the session, so this holds for all of it.
        transport.set_content_priority(request.priority);
        let capture = ScreenFeed::new(Arc::clone(&transport));
        let mut event_log_file: Option<String> = None;
        if request.trace {
            if let Some(directory) = &engine.config.trace_dir {
                let trace = FrameJournal::new(
                    directory,
                    &format!("{id}.capture.csv"),
                    "ptsMs,callbackMs,returnedMs,status,displayMs",
                );
                capture.set_trace(trace.map(Arc::new));
                event_log_file = Some(
                    directory
                        .join(format!("{id}.rtc"))
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
        // Reproducible comparison arm. User sessions use the live bandwidth estimate.
        let pinned_bps = if capture.trace().is_some() && engine.config.benchmark_fixed_rate {
            Some(6_000_000)
        } else {
            None
        };
        let callbacks = self.session_callbacks(&id);
        let session = Arc::new_cyclic(|weak| LiveViewer {
            weak_self: weak.clone(),
            transport: Arc::clone(&transport),
            capture: capture.clone(),
            viewer: request.viewer.clone(),
            direct: request.direct,
            controls: Mutex::new(engine.hooks.make_input_session(source)),
            st: Mutex::new(ViewerPhase {
                source,
                connected: false,
                feed_running: false,
                closed: false,
                prepare: None,
                cursor_cancel: None,
                cursor_sent: policy::CursorSent::default(),
                window_watch: None,
            }),
            gate: SerialGate::new(),
            callbacks,
            hop: engine.hop.clone(),
            ladder: LadderLink {
                started: AtomicBool::new(false),
                cap_mbps: Mutex::new(request.max_bitrate_mbps),
                fixed_rate: pinned_bps.is_some(),
                priority: Mutex::new(request.priority),
            },
        });
        session.attach_hooks();
        if source.window_id().is_some() {
            session.watch_window();
        }

        lock(&engine.state)
            .sessions
            .insert(id.clone(), Arc::clone(&session));
        engine.refresh_activity();

        let result = (|| {
            // The opposite host can see this reservation before either side starts capture.
            if let Some(viewer) = &request.viewer {
                engine
                    .hooks
                    .ensure_not_viewed_by(viewer, request.take_over)?;
            }
            if engine.session(&id).is_none() {
                return Err(MediaError::SessionClosed);
            }

            let options = MediaTransportOfferOptions {
                sdp: request.sdp.clone(),
                fps: request.fps,
                max_bitrate_mbps: request.max_bitrate_mbps,
                codec: request.codec.clone(),
                preferred_codec: request.preferred_codec.clone(),
                hevc_level: request.hevc_level,
                audio: request.audio,
                host_ips: request.local_ips.clone(),
                direct: request.direct,
                trace_log_file: event_log_file.clone(),
                fixed_benchmark_bitrate_bps: pinned_bps,
                colour: request.colour,
            };
            let answer = transport.negotiate_offer(&options, &mut |limits| {
                #[cfg(target_os = "macos")]
                session
                    .capture
                    .set_capture_format(transport.colour_format().capture_format());
                session.begin_warmup(
                    source,
                    request.fps,
                    limits,
                    request.max_capture_size,
                    request.show_cursor,
                );
                Ok(())
            })?;
            if engine.session(&id).is_none() {
                return Err(MediaError::SessionClosed);
            }
            Ok(answer.sdp)
        })();
        match result {
            Ok(sdp) => Ok((id, sdp)),
            Err(error) => {
                engine.close(&id);
                Err(error)
            }
        }
    }

    fn session_callbacks(&self, id: &str) -> SessionCallbacks {
        let weak = Arc::downgrade(&self.inner);
        let finish_id = id.to_string();
        let finished_ok: Callback = Arc::new(move || {
            let Some(engine) = weak.upgrade() else {
                return;
            };
            let weak = weak.clone();
            let id = finish_id.clone();
            engine.hop.exec_async(move || {
                if let Some(engine) = weak.upgrade() {
                    engine.close(&id);
                }
            });
        });
        let weak = Arc::downgrade(&self.inner);
        let feed_ended: Callback = Arc::new(move || {
            if let Some(engine) = weak.upgrade() {
                engine.queue_feed_restart();
            }
        });
        let weak = Arc::downgrade(&self.inner);
        let started_ok: Callback = Arc::new(move || {
            if let Some(engine) = weak.upgrade() {
                lock(&engine.state).latest_failure = None;
            }
        });
        let weak = Arc::downgrade(&self.inner);
        let has_failed = Arc::new(move |error: &MediaError| {
            if let Some(engine) = weak.upgrade() {
                lock(&engine.state).latest_failure = Some(error.to_string());
            }
        });
        let weak = Arc::downgrade(&self.inner);
        let window_released = Arc::new(move |window: u32| {
            if let Some(engine) = weak.upgrade() {
                engine.window_released(window);
            }
        });
        let weak = Arc::downgrade(&self.inner);
        let window_moved = Arc::new(move |from: u32, to: u32| {
            let Some(engine) = weak.upgrade() else {
                return;
            };
            let callback = lock(&engine.state).when_window_moved.clone();
            if let Some(callback) = callback {
                callback(from, to);
            }
        });
        let weak = Arc::downgrade(&self.inner);
        let follow_window = Arc::new(move |window: u32| {
            let engine = weak.upgrade()?;
            let follower = lock(&engine.state).window_follower.clone()?;
            Some(follower(window))
        });
        let weak = Arc::downgrade(&self.inner);
        let screen_covered = Arc::new(move || {
            let Some(engine) = weak.upgrade() else {
                return false;
            };
            let probe = lock(&engine.state).screen_cover_probe.clone();
            probe.is_some_and(|probe| probe())
        });
        SessionCallbacks {
            finished_ok,
            feed_ended,
            started_ok,
            has_failed,
            window_released,
            window_moved,
            follow_window,
            screen_covered,
        }
    }

    /// Changes a session's bitrate cap, frame rate and/or cursor visibility; false when the
    /// session is gone or not ready.
    pub fn update_stream(
        &self,
        session_id: &str,
        max_bitrate_mbps: Option<i64>,
        update_bitrate: bool,
        fps: Option<i64>,
        show_cursor: Option<bool>,
    ) -> Result<bool, MediaError> {
        let Some(session) = self.inner.session(session_id) else {
            return Ok(false);
        };
        session.note_bitrate_cap(max_bitrate_mbps, update_bitrate);
        if fps.is_some() || show_cursor.is_some() {
            return session.switch_in_turn(|| {
                if !self.inner.is_current(session_id, &session) {
                    return Ok(false);
                }
                if !session
                    .transport
                    .update_stream(max_bitrate_mbps, update_bitrate, fps)
                {
                    return Ok(false);
                }
                session.await_warmup()?;
                if !self.inner.is_current(session_id, &session) {
                    return Ok(false);
                }
                session.capture.update(fps, show_cursor)?;
                Ok(true)
            });
        }
        Ok(session
            .transport
            .update_stream(max_bitrate_mbps, update_bitrate, fps))
    }

    /// Changes what matters most in a session's picture, from the next frame; false when the
    /// session is gone.
    pub fn set_content_priority(&self, session_id: &str, priority: ContentPriority) -> bool {
        let Some(session) = self.inner.session(session_id) else {
            return false;
        };
        *lock(&session.ladder.priority) = priority;
        session.transport.set_content_priority(priority);
        true
    }

    /// Changes the largest capture size a session's viewer can show; false when the session is
    /// gone or not ready. On macOS and Linux the running stream takes the new size at once;
    /// on Windows the limit applies from the next prepared stream.
    pub fn set_size_limit(
        &self,
        session_id: &str,
        size_limit: (i64, i64),
    ) -> Result<bool, MediaError> {
        let Some(session) = self.inner.session(session_id) else {
            return Ok(false);
        };
        session.switch_in_turn(|| {
            if !self.inner.is_current(session_id, &session) {
                return Ok(false);
            }
            session.await_warmup()?;
            if !self.inner.is_current(session_id, &session) {
                return Ok(false);
            }
            session.capture.set_size_limit(Some(size_limit))?;
            Ok(true)
        })
    }

    /// Moves a session to another display or window (starting a stream if none runs) and
    /// applies the stream settings; false when the session is gone or not ready. The session's
    /// own window again only takes the new settings and fallback display: the window watch
    /// follows its size.
    pub fn switch_source(
        &self,
        session_id: &str,
        source: CaptureSource,
        max_bitrate_mbps: Option<i64>,
        update_bitrate: bool,
        fps: Option<i64>,
        show_cursor: Option<bool>,
    ) -> Result<bool, MediaError> {
        let Some(session) = self.inner.session(session_id) else {
            if let Some(window) = source.window_id() {
                self.inner.window_released(window);
            }
            return Ok(false);
        };
        let mut taken = source.window_id();
        let result = session.switch_in_turn(|| {
            if session.source().window_id() == source.window_id() {
                taken = None;
            }
            if !self.inner.is_current(session_id, &session) {
                return Ok(false);
            }
            session.await_warmup()?;
            if !self.inner.is_current(session_id, &session) {
                return Ok(false);
            }
            if session.capture.stream().is_none() {
                session.fill_missing_feed(source, fps, show_cursor)?;
            } else if taken.is_none() && source.window_id().is_some() {
                if fps.is_some() || show_cursor.is_some() {
                    session.capture.update(fps, show_cursor)?;
                }
                session.poke_window_watch();
            } else {
                session.capture.switch_source(source, fps, show_cursor)?;
            }
            if !self.inner.is_current(session_id, &session) {
                return Ok(false);
            }
            if !session
                .transport
                .update_stream(max_bitrate_mbps, update_bitrate, fps)
            {
                return Ok(false);
            }
            session.note_bitrate_cap(max_bitrate_mbps, update_bitrate);
            session.set_source(source);
            Ok(true)
        });
        if !matches!(result, Ok(true)) {
            if let Some(window) = taken {
                self.inner.window_released(window);
            }
        }
        result
    }

    /// Re-reads the geometry of `display_id` for every session capturing it (or a window with
    /// it as the fallback display).
    pub fn reread_display(&self, display_id: u32) {
        for (id, session) in self.inner.sessions_snapshot() {
            if session.source().display_id() != display_id {
                continue;
            }
            let _ = session.switch_in_turn(|| {
                if !self.inner.is_current(&id, &session) {
                    return Ok(());
                }
                session.await_warmup()?;
                if !self.inner.is_current(&id, &session) {
                    return Ok(());
                }
                session.capture.reload_geometry()
            });
        }
    }

    /// Sends a text message to every session.
    pub fn broadcast(&self, text: &str) {
        for (_, session) in self.inner.sessions_snapshot() {
            session.post_text(text);
        }
    }

    /// Sends a text message to one session; false when it is gone or the message did not go.
    pub fn post(&self, session_id: &str, text: &str) -> bool {
        self.inner
            .session(session_id)
            .is_some_and(|session| session.transport.send_data_channel_text(text))
    }

    /// Renegotiates audio for a session; `None` when the session is gone or cannot renegotiate.
    pub fn add_audio(&self, session_id: &str, sdp: &str) -> Result<Option<String>, MediaError> {
        let Some(session) = self.inner.session(session_id) else {
            return Ok(None);
        };
        let Some(answer) = session.transport.renegotiate_audio(sdp)? else {
            return Ok(None);
        };
        if self.inner.session(session_id).is_none() {
            return Ok(None);
        }
        Ok(Some(answer))
    }

    /// Stats of a session (extended for traced sessions); `None` when it is gone.
    pub fn stats(&self, session_id: &str) -> Option<StatsMap> {
        let session = self.inner.session(session_id)?;
        let detailed = session.capture.trace().is_some()
            || std::env::var("POLTER_EXTENDED_STATS").is_ok_and(|v| v == "1");
        let mut result = session.transport.stats(detailed);
        if !self.inner.is_current(session_id, &session) {
            return None;
        }
        if !session.direct {
            if let Some(viewer) = &session.viewer {
                if let Some(path) = self.inner.hooks.route_to(&viewer.id) {
                    result.insert("networkPath".into(), Value::Str(path));
                }
            }
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        session.add_ladder_stats(&mut result);
        if detailed {
            result.insert("hostMonoMs".into(), Value::Double(FrameJournal::host_ms()));
            result.insert("hostWallMs".into(), Value::Double(crate::clock::wall_ms()));
        }
        Some(result)
    }

    /// Closes a session.
    pub fn close(&self, session_id: &str) {
        self.inner.close(session_id);
    }

    /// Closes every session (the host is stopping).
    pub fn close_all(&self) {
        let ids: Vec<String> = self
            .inner
            .sessions_snapshot()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        for id in ids {
            self.close(&id);
        }
    }
}

fn viewer_has_address(session: &LiveViewer, address: &str) -> bool {
    session
        .viewer
        .as_ref()
        .and_then(|v| v.ips.as_ref())
        .is_some_and(|ips| ips.iter().any(|ip| ip == address))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pixel::PixelBuffer;
    use crate::source::{WindowGeometry, WindowSuccessor};
    use crate::transport::{DataCallback, LabelCallback, MediaTransportAnswerResult};

    /// A transport that only keeps the texts sent to the viewer.
    #[derive(Default)]
    struct TextLog(Mutex<Vec<String>>);

    impl MediaTransportSession for TextLog {
        fn has_audio(&self) -> bool {
            false
        }
        fn set_on_connected(&self, _callback: Option<Callback>) {}
        fn set_on_disconnected(&self, _callback: Option<Callback>) {}
        fn set_on_data_channel_open(&self, _callback: Option<LabelCallback>) {}
        fn set_on_data_channel_message(&self, _callback: Option<DataCallback>) {}
        fn set_on_frame_dropped(&self, _callback: Option<Callback>) {}
        fn set_on_keyframe_request(&self, _callback: Option<Callback>) {}
        fn negotiate_offer(
            &self,
            _options: &MediaTransportOfferOptions,
            _on_negotiated: &mut dyn FnMut(CaptureLimits) -> Result<(), MediaError>,
        ) -> Result<MediaTransportAnswerResult, MediaError> {
            Err(MediaError::SessionClosed)
        }
        fn renegotiate_audio(&self, _offer_sdp: &str) -> Result<Option<String>, MediaError> {
            Ok(None)
        }
        fn update_stream(&self, _max: Option<i64>, _update: bool, _fps: Option<i64>) -> bool {
            true
        }
        fn send_data_channel_text(&self, text: &str) -> bool {
            lock(&self.0).push(text.to_string());
            true
        }
        fn snapshot(&self) -> crate::transport::MediaTransportSessionSnapshot {
            unreachable!()
        }
        fn stats(&self, _include_extended: bool) -> StatsMap {
            StatsMap::new()
        }
        fn close(&self) {}
        fn push_video_frame(&self, _buffer: &PixelBuffer, _timestamp_ns: i64, _key: bool) {}
        fn push_audio_pcm(&self, _interleaved_i16: &[i16], _host_time: u64) {}
    }

    /// Input that records how it was retargeted.
    struct AimLog(Arc<Mutex<Vec<String>>>);

    impl InputSession for AimLog {
        fn handle(&mut self, _data: &[u8]) {}
        fn release_held(&mut self) {
            lock(&self.0).push("release".into());
        }
        fn set_source(&mut self, source: CaptureSource) {
            lock(&self.0).push(format!("set {:?}", source.window_id()));
        }
        fn follow_window(&mut self, source: CaptureSource) {
            lock(&self.0).push(format!("follow {:?}", source.window_id()));
        }
    }

    fn tab(window: u32) -> WindowSuccessor {
        WindowSuccessor {
            window,
            app: "Ghostty".into(),
            title: format!("tab {window}"),
            geometry: WindowGeometry {
                x: 0.0,
                y: 39.0,
                width: 420.0,
                height: 879.0,
                on_screen: true,
            },
        }
    }

    struct Rig {
        viewer: Arc<LiveViewer>,
        texts: Arc<TextLog>,
        aims: Arc<Mutex<Vec<String>>>,
        released: Arc<Mutex<Vec<u32>>>,
        moved: Arc<Mutex<Vec<(u32, u32)>>>,
        /// The tab shown in the shared group; the lookup of any other id says it moved there.
        shown: Arc<Mutex<u32>>,
        /// Whether the screen is locked or shows the screen saver.
        covered: Arc<AtomicBool>,
    }

    /// A session sharing window 1 (no capture stream) whose lookups follow `shown`.
    fn rig() -> Rig {
        let texts = Arc::new(TextLog::default());
        let aims = Arc::new(Mutex::new(Vec::new()));
        let released = Arc::new(Mutex::new(Vec::new()));
        let moved = Arc::new(Mutex::new(Vec::new()));
        let shown = Arc::new(Mutex::new(1u32));
        let covered = Arc::new(AtomicBool::new(false));
        let transport: Arc<dyn MediaTransportSession> = texts.clone();
        let nothing: Callback = Arc::new(|| {});
        let callbacks = SessionCallbacks {
            finished_ok: nothing.clone(),
            feed_ended: nothing.clone(),
            started_ok: nothing,
            has_failed: Arc::new(|_| {}),
            window_released: {
                let released = released.clone();
                Arc::new(move |window| lock(&released).push(window))
            },
            window_moved: {
                let moved = moved.clone();
                Arc::new(move |from, to| lock(&moved).push((from, to)))
            },
            follow_window: {
                let shown = shown.clone();
                Arc::new(move |window| {
                    let now = *lock(&shown);
                    Some(if now == window {
                        WindowLookup::Present(tab(now).geometry)
                    } else {
                        WindowLookup::Moved(tab(now))
                    })
                })
            },
            screen_covered: {
                let covered = covered.clone();
                Arc::new(move || covered.load(Ordering::SeqCst))
            },
        };
        let source = CaptureSource::Window {
            window: 1,
            display: 7,
        };
        let viewer = Arc::new_cyclic(|weak| LiveViewer {
            weak_self: weak.clone(),
            transport: Arc::clone(&transport),
            capture: ScreenFeed::new(transport),
            viewer: None,
            direct: false,
            controls: Mutex::new(Box::new(AimLog(aims.clone()))),
            st: Mutex::new(ViewerPhase {
                source,
                connected: true,
                feed_running: false,
                closed: false,
                prepare: None,
                cursor_cancel: None,
                cursor_sent: policy::CursorSent::default(),
                window_watch: None,
            }),
            gate: SerialGate::new(),
            callbacks,
            hop: SerialQueue::new("media.engine.test"),
            ladder: LadderLink {
                started: AtomicBool::new(false),
                cap_mbps: Mutex::new(None),
                fixed_rate: false,
                priority: Mutex::new(ContentPriority::default()),
            },
        });
        Rig {
            viewer,
            texts,
            aims,
            released,
            moved,
            shown,
            covered,
        }
    }

    /// The texts sent to the viewer with `state` in them.
    fn told(texts: &TextLog, state: &str) -> usize {
        let wanted = format!(r#""state":"{state}""#);
        lock(&texts.0)
            .iter()
            .filter(|text| text.contains(&wanted))
            .count()
    }

    /// Lets the window watch make a few looks.
    fn a_few_looks() {
        std::thread::sleep(WINDOW_POLL_INTERVAL * 3);
    }

    /// The `(from, to)` of every `moved` message, in the order sent.
    fn moves(texts: &TextLog) -> Vec<(u32, u32)> {
        lock(&texts.0)
            .iter()
            .filter_map(|text| {
                let rest = text.strip_prefix(r#"{"type":"window","state":"moved","from":""#)?;
                let (from, rest) = rest.split_once('"')?;
                let rest = rest.strip_prefix(r#","window":{"id":""#)?;
                let (to, _) = rest.split_once('"')?;
                Some((from.parse().ok()?, to.parse().ok()?))
            })
            .collect()
    }

    #[test]
    fn a_move_made_before_an_answer_is_told_first_and_in_place() {
        let rig = rig();
        rig.viewer.follow_now();
        assert!(lock(&rig.texts.0).is_empty(), "nothing moved yet");
        *lock(&rig.shown) = 2;
        rig.viewer.follow_now();
        // Told before follow_now returns, so before any answer built after it.
        assert_eq!(moves(&rig.texts), vec![(1, 2)]);
        assert_eq!(
            rig.viewer.source(),
            CaptureSource::Window {
                window: 2,
                display: 7
            }
        );
        assert_eq!(*lock(&rig.moved), vec![(1, 2)]);
        // Moved in place: input follows without releasing, the share is not released.
        assert_eq!(*lock(&rig.aims), vec!["follow Some(2)".to_string()]);
        assert!(lock(&rig.released).is_empty());
        // No hidden or closed for a tab switch.
        assert_eq!(lock(&rig.texts.0).len(), 1);
    }

    #[test]
    fn input_gets_one_quick_series_per_burst() {
        let start = std::time::Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut schedule = WatchSchedule::new(start);
        assert_eq!(schedule.due(), at(150));
        schedule.poke(at(10));
        let mut looks = Vec::new();
        // Typing on: a key every 20 ms does not restart the series.
        for key in 1..16u64 {
            schedule.poke(at(10 + key * 20));
            while schedule.due() <= at(10 + key * 20) {
                let due = schedule.due();
                looks.push(due.duration_since(start).as_millis() as u64);
                schedule.looked(due);
            }
        }
        assert_eq!(looks, vec![35, 50, 65, 85, 160, 310]);
        // After the series the regular lookups go on; the next burst starts a new series.
        assert_eq!(schedule.due(), at(460));
        schedule.poke(at(400));
        assert_eq!(schedule.due(), at(425));
    }

    #[test]
    fn a_switch_during_a_refit_is_told_after_it_once() {
        let rig = rig();
        rig.viewer.watch_window();
        let refit = {
            let viewer = Arc::clone(&rig.viewer);
            let shown = rig.shown.clone();
            std::thread::spawn(move || {
                viewer.gate.run(|| {
                    // The user switches tabs while the refit holds the session's turn.
                    *lock(&shown) = 2;
                    std::thread::sleep(Duration::from_millis(400));
                    viewer.post_text("refit done");
                })
            })
        };
        refit.join().unwrap();
        // The request's own follow and the watch race for the move; it is made once.
        rig.viewer.follow_now();
        std::thread::sleep(Duration::from_millis(300));
        rig.viewer.stop_window_watch();
        let texts = lock(&rig.texts.0).clone();
        assert_eq!(texts[0], "refit done");
        assert_eq!(moves(&rig.texts), vec![(1, 2)]);
        assert_eq!(texts.len(), 2);
    }

    #[test]
    fn rapid_moves_are_told_once_each_in_order_from_the_id_just_before() {
        let rig = rig();
        rig.viewer.watch_window();
        let switcher = {
            let shown = rig.shown.clone();
            std::thread::spawn(move || {
                for tab in 2..=9 {
                    *lock(&shown) = tab;
                    std::thread::sleep(Duration::from_millis(7 + u64::from(tab % 3) * 20));
                }
            })
        };
        // Requests carrying an old id resolve at the same time as the watch.
        for _ in 0..40 {
            rig.viewer.follow_now();
            std::thread::sleep(Duration::from_millis(5));
        }
        switcher.join().unwrap();
        rig.viewer.follow_now();
        rig.viewer.stop_window_watch();
        let told = moves(&rig.texts);
        assert!(!told.is_empty());
        let mut at = 1;
        for (from, to) in &told {
            assert_eq!(
                *from, at,
                "each move starts where the last one ended: {told:?}"
            );
            assert_ne!(from, to);
            at = *to;
        }
        assert_eq!(at, 9);
        assert_eq!(*lock(&rig.moved), told);
        assert_eq!(rig.viewer.source().window_id(), Some(9));
        assert!(lock(&rig.released).is_empty());
        assert!(lock(&rig.texts.0)
            .iter()
            .all(|text| text.contains(r#""state":"moved""#)));
    }

    #[test]
    fn a_covered_screen_shows_the_display_and_keeps_the_window() {
        let rig = rig();
        rig.viewer.watch_window();
        a_few_looks();
        assert!(lock(&rig.texts.0).is_empty());
        rig.covered.store(true, Ordering::SeqCst);
        a_few_looks();
        // Input aimed at the fallback display, the viewer told once, the share kept.
        assert_eq!(*lock(&rig.aims), vec!["set None".to_string()]);
        assert_eq!(told(&rig.texts, "locked"), 1);
        assert_eq!(rig.viewer.source().window_id(), Some(1));
        assert!(lock(&rig.released).is_empty());

        rig.covered.store(false, Ordering::SeqCst);
        a_few_looks();
        rig.viewer.stop_window_watch();
        assert_eq!(
            *lock(&rig.aims),
            vec!["set None".to_string(), "set Some(1)".to_string()]
        );
        assert_eq!(told(&rig.texts, "unlocked"), 1);
        assert_eq!(lock(&rig.texts.0).len(), 2);
        assert!(lock(&rig.released).is_empty());
    }

    #[test]
    fn a_window_picked_under_the_lock_screen_gives_way_at_once() {
        let rig = rig();
        rig.covered.store(true, Ordering::SeqCst);
        rig.viewer.watch_window();
        std::thread::sleep(WINDOW_POLL_INTERVAL / 3);
        assert_eq!(told(&rig.texts, "locked"), 1);
        assert_eq!(*lock(&rig.aims), vec!["set None".to_string()]);
        rig.viewer.stop_window_watch();
    }

    #[test]
    fn window_changes_under_the_lock_screen_wait_for_the_unlock() {
        let rig = rig();
        rig.covered.store(true, Ordering::SeqCst);
        rig.viewer.watch_window();
        a_few_looks();
        // Another tab comes forward while the screen is locked: not followed yet.
        *lock(&rig.shown) = 2;
        rig.viewer.poke_window_watch();
        a_few_looks();
        assert!(moves(&rig.texts).is_empty());
        assert_eq!(rig.viewer.source().window_id(), Some(1));
        assert_eq!(*lock(&rig.aims), vec!["set None".to_string()]);

        rig.covered.store(false, Ordering::SeqCst);
        a_few_looks();
        rig.viewer.stop_window_watch();
        assert_eq!(told(&rig.texts, "unlocked"), 1);
        assert_eq!(moves(&rig.texts), vec![(1, 2)]);
        assert_eq!(rig.viewer.source().window_id(), Some(2));
        assert_eq!(
            *lock(&rig.aims),
            vec![
                "set None".to_string(),
                "set Some(1)".to_string(),
                "follow Some(2)".to_string()
            ]
        );
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn stats_carry_the_size_step_and_the_content_priority() {
        let rig = rig();
        let mut stats = StatsMap::new();
        rig.viewer.add_ladder_stats(&mut stats);
        assert_eq!(stats.get("captureStep"), Some(&Value::Int(0)));
        assert_eq!(stats.get("captureScale"), Some(&Value::Double(1.0)));
        #[cfg(target_os = "linux")]
        assert_eq!(stats.get("captureMemory"), Some(&Value::Str("shm".into())));
        assert_eq!(
            stats.get("contentPriority"),
            Some(&Value::Str("text".into()))
        );

        // Without a stream the step is kept for the next one and reported at once.
        rig.viewer.capture.set_size_step(1).unwrap();
        *lock(&rig.viewer.ladder.priority) = ContentPriority::Motion;
        rig.viewer.add_ladder_stats(&mut stats);
        assert_eq!(stats.get("captureStep"), Some(&Value::Int(1)));
        assert_eq!(stats.get("captureScale"), Some(&Value::Double(0.75)));
        assert_eq!(
            stats.get("contentPriority"),
            Some(&Value::Str("motion".into()))
        );
    }

    #[test]
    fn serial_gate_runs_in_order() {
        let gate = Arc::new(SerialGate::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        let first = {
            let gate = Arc::clone(&gate);
            let log = Arc::clone(&log);
            std::thread::spawn(move || {
                gate.run(|| {
                    std::thread::sleep(Duration::from_millis(50));
                    lock(&log).push(1);
                })
            })
        };
        std::thread::sleep(Duration::from_millis(10));
        gate.run(|| lock(&log).push(2));
        first.join().unwrap();
        assert_eq!(*lock(&log), vec![1, 2]);
    }

    #[test]
    fn prepare_task_wakes_waiters() {
        let task = Arc::new(WarmupJob {
            cancel: AtomicBool::new(false),
            result: Mutex::new(None),
            done: Condvar::new(),
        });
        let waiter = {
            let task = Arc::clone(&task);
            std::thread::spawn(move || task.wait())
        };
        std::thread::sleep(Duration::from_millis(10));
        task.finish(Err(MediaError::DisplayUnavailable));
        assert_eq!(waiter.join().unwrap(), Err(MediaError::DisplayUnavailable));
        assert_eq!(task.wait(), Err(MediaError::DisplayUnavailable));
    }
}
