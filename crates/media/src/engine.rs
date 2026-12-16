//! The media engine: one capture + transport pipeline per viewer session, stream updates and
//! display switches serialized per session, capture restarts after display changes, cursor shape
//! polling and session bookkeeping.

use std::any::Any;
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSWorkspace, NSWorkspaceScreensDidWakeNotification};
use objc2_core_graphics::{
    CGDisplayChangeSummaryFlags, CGDisplayRegisterReconfigurationCallback,
    CGDisplayRemoveReconfigurationCallback, CGError,
};
use objc2_foundation::{
    NSActivityOptions, NSNotification, NSObjectProtocol, NSProcessInfo, NSString, NSUUID,
};

use crate::capture::{CaptureStream, ScreenFeed};
use crate::cursor::sample_cursor;
use crate::error::MediaError;
use crate::limits::CaptureLimits;
use crate::policy::{self, DataChannelMessage};
use crate::trace::FrameJournal;
use crate::transport::{
    Callback, MediaTransportBackend, MediaTransportOfferOptions, MediaTransportSession, StatsMap,
    Value,
};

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
    /// Retargets input to another display.
    fn set_display(&mut self, display_id: u32);
}

/// Services of the app the engine relies on.
pub trait EngineHooks: Send + Sync {
    /// Wakes the display and holds (or releases) the display-sleep assertion.
    fn keep_awake(&self, active: bool);
    /// Reserves the control direction with the viewer's host before capture starts.
    fn ensure_not_viewed_by(&self, viewer: &ViewerNode, take_over: bool) -> Result<(), MediaError>;
    /// Network path (`direct`, relay name, …) to a tailnet node, if known.
    fn route_to(&self, viewer_id: &str) -> Option<String>;
    /// Creates the input session for a display.
    fn make_input_session(&self, display_id: u32) -> Box<dyn InputSession>;
}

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
    /// Display to capture.
    pub display_id: u32,
    /// Frame rate.
    pub fps: i64,
    /// Bitrate cap in Mbps.
    pub max_bitrate_mbps: Option<i64>,
    /// Draw the cursor into the video.
    pub show_cursor: bool,
    /// Requested codec.
    pub codec: Option<String>,
    /// Preferred codec when the request is `auto`.
    pub preferred_codec: Option<String>,
    /// HEVC level verified by the viewer.
    pub hevc_level: Option<i64>,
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
            fps,
            max_bitrate_mbps: None,
            show_cursor: false,
            codec: None,
            preferred_codec: None,
            hevc_level: None,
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

/// Objective-C object handed between engine threads.
struct ObjcToken(Retained<ProtocolObject<dyn NSObjectProtocol>>);
// SAFETY: Activity and observer tokens are opaque, immutable objects only passed back to
// NSProcessInfo / NSNotificationCenter, which accept them from any thread.
unsafe impl Send for ObjcToken {}

fn observer_object(token: &ObjcToken) -> &objc2::runtime::AnyObject {
    let object: &ProtocolObject<dyn NSObjectProtocol> = &token.0;
    object.as_ref()
}

struct SessionCallbacks {
    finished_ok: Callback,
    feed_ended: Callback,
    started_ok: Callback,
    has_failed: Arc<dyn Fn(&MediaError) + Send + Sync>,
}

struct ViewerPhase {
    display_id: u32,
    connected: bool,
    feed_running: bool,
    closed: bool,
    prepare: Option<Arc<WarmupJob>>,
    cursor_cancel: Option<Arc<AtomicBool>>,
    cursor_sent: String,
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
    hop: DispatchRetained<DispatchQueue>,
}

/// Delays between capture restart attempts.
const RESTART_RETRY_DELAYS_MS: [u64; 4] = [0, 350, 750, 1500];
/// Interval of the cursor shape poll.
const CURSOR_POLL_INTERVAL: Duration = Duration::from_millis(75);
/// Delay before restarting capture after a display change.
const CAPTURE_RESTART_DELAY: Duration = Duration::from_millis(300);

impl LiveViewer {
    fn is_shut(&self) -> bool {
        lock(&self.st).closed
    }

    fn display_id(&self) -> u32 {
        lock(&self.st).display_id
    }

    fn set_display(&self, display_id: u32) {
        lock(&self.st).display_id = display_id;
        lock(&self.controls).set_display(display_id);
    }

    fn switch_in_turn<T>(
        &self,
        body: impl FnOnce() -> Result<T, MediaError>,
    ) -> Result<T, MediaError> {
        self.gate.run(body)
    }

    fn begin_warmup(
        &self,
        display_id: u32,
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
                    session.prepare_body(&task, display_id, fps, limits, size_limit, show_cursor)
                }
                None => Err(MediaError::SessionClosed),
            };
            task.finish(outcome);
        });
    }

    fn prepare_body(
        &self,
        task: &WarmupJob,
        display_id: u32,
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
                display_id,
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
        display_id: u32,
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
        self.launch_feed(display_id)
    }

    fn launch_feed(&self, display_id: u32) -> Result<(), MediaError> {
        let result = (|| {
            self.capture.reprepare(display_id)?;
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
            match self.launch_feed(self.display_id()) {
                Ok(()) => return,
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
                    DataChannelMessage::Control => lock(&session.controls).handle(data),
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
            drop(session);
            // AppKit vends the system cursor on the main thread.
            let Some(shape) = shape_on_main_thread(&cancel) else {
                return;
            };
            let Some(session) = weak.upgrade() else {
                return;
            };
            let changed = {
                let mut st = lock(&session.st);
                if shape != st.cursor_sent {
                    st.cursor_sent = shape.to_string();
                    true
                } else {
                    false
                }
            };
            if changed {
                session.post_text(&policy::cursor_shape_message(shape));
            }
            drop(session);
            std::thread::sleep(CURSOR_POLL_INTERVAL);
        });
    }
}

fn stop_and_remove(capture: ScreenFeed, stream: CaptureStream) {
    let _ = stream.end_feed();
    capture.drop_output(&stream);
    if let Some(trace) = capture.trace() {
        trace.flush();
    }
}

/// Reads the current cursor shape on the main queue; `None` once `cancel` is set while waiting.
fn shape_on_main_thread(cancel: &AtomicBool) -> Option<&'static str> {
    let (tx, rx) = mpsc::channel();
    DispatchQueue::main().exec_async(move || {
        let _ = tx.send(sample_cursor());
    });
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(shape) => return Some(shape),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if cancel.load(Ordering::SeqCst) {
                    return None;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        }
    }
}

struct EngineState {
    sessions: HashMap<String, Arc<LiveViewer>>,
    activity: Option<ObjcToken>,
    wake_watcher: Option<ObjcToken>,
    reconfig_hooked: bool,
    restart_generation: u64,
    latest_failure: Option<String>,
    when_idle: Option<Callback>,
    when_count_changes: Option<Arc<dyn Fn(usize) + Send + Sync>>,
}

struct EngineInner {
    weak_self: Weak<EngineInner>,
    backend: Arc<dyn MediaTransportBackend>,
    hooks: Arc<dyn EngineHooks>,
    config: EngineConfig,
    hop: DispatchRetained<DispatchQueue>,
    state: Mutex<EngineState>,
    reconfig_context: NonNull<Weak<EngineInner>>,
}

// SAFETY: `reconfig_context` points to a heap `Weak` owned by this value and only read by the
// display reconfiguration callback; every other field is `Send + Sync`.
unsafe impl Send for EngineInner {}
// SAFETY: See `Send`.
unsafe impl Sync for EngineInner {}

/// Media engine managing every viewer session of the host.
#[derive(Clone)]
pub struct StreamHub {
    inner: Arc<EngineInner>,
}

unsafe extern "C-unwind" fn on_screens_changed(
    _display: u32,
    flags: CGDisplayChangeSummaryFlags,
    notice_info: *mut c_void,
) {
    if notice_info.is_null() || !policy::display_change_needs_restart(flags.0) {
        return;
    }
    // SAFETY: `notice_info` is the engine's reconfiguration context, alive while registered.
    let weak = unsafe { &*notice_info.cast::<Weak<EngineInner>>() };
    let Some(engine) = weak.upgrade() else {
        return;
    };
    let weak = weak.clone();
    engine.hop.exec_async(move || {
        if let Some(engine) = weak.upgrade() {
            engine.queue_feed_restart();
        }
    });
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

    fn watch_screens(&self, state: &mut EngineState) {
        if state.wake_watcher.is_none() {
            let weak = self.weak_self.clone();
            let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
                let Some(engine) = weak.upgrade() else {
                    return;
                };
                let weak = weak.clone();
                engine.hop.exec_async(move || {
                    if let Some(engine) = weak.upgrade() {
                        engine.queue_feed_restart();
                    }
                });
            });
            let center = NSWorkspace::sharedWorkspace().notificationCenter();
            // SAFETY: The notification name is an AppKit constant and the block has the
            // observer signature.
            let token = unsafe {
                center.addObserverForName_object_queue_usingBlock(
                    Some(NSWorkspaceScreensDidWakeNotification),
                    None,
                    None,
                    &block,
                )
            };
            state.wake_watcher = Some(ObjcToken(token));
        }
        if !state.reconfig_hooked {
            // SAFETY: The callback matches the CoreGraphics signature and the context lives as
            // long as the engine, which unregisters it before freeing it.
            let status = unsafe {
                CGDisplayRegisterReconfigurationCallback(
                    Some(on_screens_changed),
                    self.reconfig_context.as_ptr().cast(),
                )
            };
            if status == CGError::Success {
                state.reconfig_hooked = true;
            }
        }
    }

    fn unwatch_screens(&self, state: &mut EngineState) {
        state.restart_generation += 1;
        if let Some(observer) = state.wake_watcher.take() {
            let center = NSWorkspace::sharedWorkspace().notificationCenter();
            // SAFETY: The token came from this notification center.
            unsafe { center.removeObserver(observer_object(&observer)) };
        }
        if state.reconfig_hooked {
            // SAFETY: Unregisters the callback registered with the same context.
            unsafe {
                CGDisplayRemoveReconfigurationCallback(
                    Some(on_screens_changed),
                    self.reconfig_context.as_ptr().cast(),
                );
            }
            state.reconfig_hooked = false;
        }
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
        if state.sessions.is_empty() {
            self.unwatch_screens(&mut state);
            if let Some(token) = state.activity.take() {
                // SAFETY: The token came from `beginActivityWithOptions_reason`.
                unsafe { NSProcessInfo::processInfo().endActivity(&token.0) };
            }
        } else {
            self.watch_screens(&mut state);
            if state.activity.is_none() {
                let reason = NSString::from_str(&self.config.activity_reason);
                let options = NSActivityOptions(
                    NSActivityOptions::UserInitiated.0 | NSActivityOptions::LatencyCritical.0,
                );
                let token =
                    NSProcessInfo::processInfo().beginActivityWithOptions_reason(options, &reason);
                state.activity = Some(ObjcToken(token));
            }
        }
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

impl Drop for EngineInner {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        if let Some(observer) = state.wake_watcher.take() {
            let center = NSWorkspace::sharedWorkspace().notificationCenter();
            // SAFETY: The token came from this notification center.
            unsafe { center.removeObserver(observer_object(&observer)) };
        }
        if state.reconfig_hooked {
            // SAFETY: Unregisters the callback registered with the same context.
            unsafe {
                CGDisplayRemoveReconfigurationCallback(
                    Some(on_screens_changed),
                    self.reconfig_context.as_ptr().cast(),
                );
            }
            state.reconfig_hooked = false;
        }
        drop(state);
        // SAFETY: The context came from `Box::into_raw` and the callback is unregistered.
        drop(unsafe { Box::from_raw(self.reconfig_context.as_ptr()) });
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
            let context = NonNull::from(Box::leak(Box::new(weak.clone())));
            EngineInner {
                weak_self: weak.clone(),
                backend,
                hooks,
                config,
                hop: DispatchQueue::new("media.engine", DispatchQueueAttr::SERIAL),
                state: Mutex::new(EngineState {
                    sessions: HashMap::new(),
                    activity: None,
                    wake_watcher: None,
                    reconfig_hooked: false,
                    restart_generation: 0,
                    latest_failure: None,
                    when_idle: None,
                    when_count_changes: None,
                }),
                reconfig_context: context,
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

    /// Codecs the backend can send.
    pub fn supported_codecs(&self) -> Vec<String> {
        self.inner.backend.supported_codecs()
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
        let id = NSUUID::new().UUIDString().to_string();
        let transport = engine.backend.make_session()?;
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
        let callbacks = self.session_callbacks(&id);
        let session = Arc::new_cyclic(|weak| LiveViewer {
            weak_self: weak.clone(),
            transport: Arc::clone(&transport),
            capture: capture.clone(),
            viewer: request.viewer.clone(),
            direct: request.direct,
            controls: Mutex::new(engine.hooks.make_input_session(request.display_id)),
            st: Mutex::new(ViewerPhase {
                display_id: request.display_id,
                connected: false,
                feed_running: false,
                closed: false,
                prepare: None,
                cursor_cancel: None,
                cursor_sent: "default".to_string(),
            }),
            gate: SerialGate::new(),
            callbacks,
            hop: engine.hop.clone(),
        });
        session.attach_hooks();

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

            // Reproducible comparison arm. User sessions use the live bandwidth estimate.
            let pinned_bps = if capture.trace().is_some() && engine.config.benchmark_fixed_rate {
                Some(6_000_000)
            } else {
                None
            };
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
            };
            let answer = transport.negotiate_offer(&options, &mut |limits| {
                session.begin_warmup(
                    request.display_id,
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
        SessionCallbacks {
            finished_ok,
            feed_ended,
            started_ok,
            has_failed,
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

    /// Moves a session to another display (starting a stream if none runs) and applies the
    /// stream settings; false when the session is gone or not ready.
    pub fn switch_display(
        &self,
        session_id: &str,
        display_id: u32,
        max_bitrate_mbps: Option<i64>,
        update_bitrate: bool,
        fps: Option<i64>,
        show_cursor: Option<bool>,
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
            if session.capture.stream().is_none() {
                session.fill_missing_feed(display_id, fps, show_cursor)?;
            } else {
                session
                    .capture
                    .switch_display(display_id, fps, show_cursor)?;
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
            session.set_display(display_id);
            Ok(true)
        })
    }

    /// Re-reads the geometry of `display_id` for every session capturing it.
    pub fn reread_display(&self, display_id: u32) {
        for (id, session) in self.inner.sessions_snapshot() {
            if session.display_id() != display_id {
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
