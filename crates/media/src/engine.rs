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

use crate::capture::{CaptureStream, MediaCapture};
use crate::cursor::current_cursor_shape;
use crate::error::MediaError;
use crate::limits::CaptureLimits;
use crate::policy::{self, DataChannelMessage};
use crate::trace::FrameTrace;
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
    pub tailscale_ips: Option<Vec<String>>,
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
    fn set_session_active(&self, active: bool);
    /// Reserves the control direction with the viewer's host before capture starts.
    fn check_control_direction(
        &self,
        viewer: &ViewerNode,
        switch_direction: bool,
    ) -> Result<(), MediaError>;
    /// Network path (`direct`, relay name, …) to a tailnet node, if known.
    fn connection_path(&self, viewer_id: &str) -> Option<String>;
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
    pub host_ips: Vec<String>,
    /// The tailnet viewer, if any.
    pub viewer: Option<ViewerNode>,
    /// Direct (non-tailnet) connection.
    pub direct: bool,
    /// Take over control from the viewer's host if it controls this one.
    pub switch_direction: bool,
    /// Write frame traces for this session.
    pub trace: bool,
}

impl AnswerRequest {
    /// A request with defaults for the optional settings.
    pub fn new(sdp: String, display_id: u32, fps: i64, host_ips: Vec<String>) -> AnswerRequest {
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
            host_ips,
            viewer: None,
            direct: false,
            switch_direction: false,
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
struct PrepareTask {
    cancel: AtomicBool,
    result: Mutex<Option<Result<(), MediaError>>>,
    done: Condvar,
}

impl PrepareTask {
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
    did_finish: Callback,
    did_capture_stop: Callback,
    did_start: Callback,
    did_fail: Arc<dyn Fn(&MediaError) + Send + Sync>,
}

struct SessionState {
    display_id: u32,
    connected: bool,
    capture_started: bool,
    closed: bool,
    prepare: Option<Arc<PrepareTask>>,
    cursor_cancel: Option<Arc<AtomicBool>>,
    last_cursor_shape: String,
}

struct ActiveSession {
    weak_self: Weak<ActiveSession>,
    transport: Arc<dyn MediaTransportSession>,
    capture: MediaCapture,
    viewer: Option<ViewerNode>,
    direct: bool,
    controls: Mutex<Box<dyn InputSession>>,
    st: Mutex<SessionState>,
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

impl ActiveSession {
    fn is_closed(&self) -> bool {
        lock(&self.st).closed
    }

    fn display_id(&self) -> u32 {
        lock(&self.st).display_id
    }

    fn set_display(&self, display_id: u32) {
        lock(&self.st).display_id = display_id;
        lock(&self.controls).set_display(display_id);
    }

    fn serialized_switch<T>(
        &self,
        body: impl FnOnce() -> Result<T, MediaError>,
    ) -> Result<T, MediaError> {
        self.gate.run(body)
    }

    fn start_preparing(
        &self,
        display_id: u32,
        fps: i64,
        limits: CaptureLimits,
        max_size: Option<(i64, i64)>,
        show_cursor: bool,
    ) {
        let task = Arc::new(PrepareTask {
            cancel: AtomicBool::new(false),
            result: Mutex::new(None),
            done: Condvar::new(),
        });
        lock(&self.st).prepare = Some(Arc::clone(&task));
        let weak = self.weak_self.clone();
        std::thread::spawn(move || {
            let outcome = match weak.upgrade() {
                Some(session) => {
                    session.prepare_body(&task, display_id, fps, limits, max_size, show_cursor)
                }
                None => Err(MediaError::SessionClosed),
            };
            task.finish(outcome);
        });
    }

    fn prepare_body(
        &self,
        task: &PrepareTask,
        display_id: u32,
        fps: i64,
        limits: CaptureLimits,
        max_size: Option<(i64, i64)>,
        show_cursor: bool,
    ) -> Result<(), MediaError> {
        if self.is_closed() {
            return Err(MediaError::SessionClosed);
        }
        let result = (|| {
            self.capture.prepare(
                display_id,
                fps,
                limits,
                max_size,
                show_cursor,
                Some(&task.cancel),
            )?;
            let stream = match self.capture.stream() {
                Some(stream) if !self.is_closed() => stream,
                _ => {
                    if let Some(orphan) = self.capture.detach_stream() {
                        self.capture.remove_output(&orphan);
                    }
                    return Err(MediaError::SessionClosed);
                }
            };
            stream.start_capture()?;
            if self.is_closed() {
                let _ = stream.stop_capture();
                let detached = self.capture.detach_stream().unwrap_or(stream);
                self.capture.remove_output(&detached);
                return Err(MediaError::SessionClosed);
            }
            let connected = {
                let mut st = lock(&self.st);
                st.capture_started = true;
                st.connected
            };
            if connected {
                self.capture.request_keyframe();
                (self.callbacks.did_start)();
            }
            Ok(())
        })();
        if let Err(error) = &result {
            if !self.is_closed() {
                (self.callbacks.did_fail)(error);
                eprintln!("Capture start failed: {error}");
                (self.callbacks.did_finish)();
            }
        }
        result
    }

    fn wait_until_prepared(&self) -> Result<(), MediaError> {
        let task = lock(&self.st).prepare.clone();
        match task {
            Some(task) => task.wait(),
            None => Ok(()),
        }
    }

    fn has_prepare_task(&self) -> bool {
        lock(&self.st).prepare.is_some()
    }

    fn restart_capture(&self) {
        if self.is_closed() || !self.has_prepare_task() {
            return;
        }
        let _ = self.serialized_switch(|| {
            if self.is_closed() || !self.has_prepare_task() {
                return Ok(());
            }
            self.wait_until_prepared()?;
            if self.is_closed() {
                return Ok(());
            }
            self.recreate_capture_stream();
            Ok(())
        });
    }

    fn start_missing_stream(
        &self,
        display_id: u32,
        fps: Option<i64>,
        show_cursor: Option<bool>,
    ) -> Result<(), MediaError> {
        if self.is_closed() {
            return Err(MediaError::SessionClosed);
        }
        if fps.is_some() || show_cursor.is_some() {
            self.capture.update(fps, show_cursor)?;
        }
        self.capture.reset_frame_state_for_restart();
        self.create_and_start_stream(display_id)
    }

    fn create_and_start_stream(&self, display_id: u32) -> Result<(), MediaError> {
        let result = (|| {
            self.capture.reprepare(display_id)?;
            let new_stream = match self.capture.stream() {
                Some(stream) if !self.is_closed() => stream,
                _ => {
                    if let Some(orphan) = self.capture.detach_stream() {
                        self.capture.remove_output(&orphan);
                    }
                    return Ok(());
                }
            };
            new_stream.start_capture()?;
            if self.is_closed() {
                let _ = new_stream.stop_capture();
                let detached = self.capture.detach_stream().unwrap_or(new_stream);
                self.capture.remove_output(&detached);
                return Ok(());
            }
            lock(&self.st).capture_started = true;
            Ok(())
        })();
        if result.is_err() {
            if let Some(failed) = self.capture.detach_stream() {
                self.capture.remove_output(&failed);
            }
        }
        result
    }

    fn recreate_capture_stream(&self) {
        if let Some(old_stream) = self.capture.detach_stream() {
            let was_started = {
                let mut st = lock(&self.st);
                std::mem::replace(&mut st.capture_started, false)
            };
            if was_started {
                let _ = old_stream.stop_capture();
            }
            self.capture.remove_output(&old_stream);
        }
        self.capture.reset_frame_state_for_restart();
        if self.is_closed() {
            return;
        }

        let mut last_error: Option<MediaError> = None;
        for delay_ms in RESTART_RETRY_DELAYS_MS {
            if delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            if self.is_closed() {
                return;
            }
            match self.create_and_start_stream(self.display_id()) {
                Ok(()) => return,
                Err(error) => last_error = Some(error),
            }
        }
        if let Some(error) = last_error {
            if !self.is_closed() {
                (self.callbacks.did_fail)(&error);
                eprintln!("Screen capture restart failed: {error}");
                (self.callbacks.did_finish)();
            }
        }
    }

    fn wire_callbacks(&self) {
        let weak = self.weak_self.clone();
        let hop = self.hop.clone();
        self.capture.set_did_stop(Some(Arc::new(move || {
            let weak = weak.clone();
            hop.exec_async(move || {
                let Some(session) = weak.upgrade() else {
                    return;
                };
                if session.is_closed() {
                    return;
                }
                (session.callbacks.did_capture_stop)();
            });
        })));

        let capture = self.capture.clone();
        self.transport
            .set_on_frame_dropped(Some(Arc::new(move || capture.note_frame_dropped())));
        let capture = self.capture.clone();
        self.transport
            .set_on_keyframe_request(Some(Arc::new(move || capture.request_keyframe())));

        let weak = self.weak_self.clone();
        self.transport.set_on_connected(Some(Arc::new(move || {
            let Some(session) = weak.upgrade() else {
                return;
            };
            let capture_started = {
                let mut st = lock(&session.st);
                if st.closed || st.connected {
                    return;
                }
                st.connected = true;
                st.capture_started
            };
            session.start_cursor_polling();
            if capture_started {
                session.capture.request_keyframe();
                (session.callbacks.did_start)();
            }
        })));

        let weak = self.weak_self.clone();
        self.transport.set_on_disconnected(Some(Arc::new(move || {
            if let Some(session) = weak.upgrade() {
                (session.callbacks.did_finish)();
            }
        })));

        let weak = self.weak_self.clone();
        self.transport
            .set_on_data_channel_message(Some(Arc::new(move |data: &[u8]| {
                let Some(session) = weak.upgrade() else {
                    return;
                };
                if session.is_closed() {
                    return;
                }
                match policy::classify_data_channel_message(data) {
                    DataChannelMessage::Control => lock(&session.controls).handle(data),
                    DataChannelMessage::PictureReady => session.capture.viewer_has_picture(),
                    DataChannelMessage::RequestKeyframe => session.capture.request_keyframe(),
                }
            })));
    }

    fn notify_direction_change(&self) {
        self.send_message("direction-switched");
    }

    fn send_message(&self, text: &str) {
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
        let stream = self.capture.detach_stream();
        let was_started = {
            let mut st = lock(&self.st);
            std::mem::replace(&mut st.capture_started, false)
        };
        match stream {
            Some(stream) if was_started => {
                let capture = self.capture.clone();
                std::thread::spawn(move || stop_and_remove(capture, stream));
            }
            Some(stream) => self.capture.remove_output(&stream),
            None => {}
        }
    }

    fn start_cursor_polling(&self) {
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
            if session.is_closed() {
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
                if shape != st.last_cursor_shape {
                    st.last_cursor_shape = shape.to_string();
                    true
                } else {
                    false
                }
            };
            if changed {
                session.send_message(&policy::cursor_shape_message(shape));
            }
            drop(session);
            std::thread::sleep(CURSOR_POLL_INTERVAL);
        });
    }
}

fn stop_and_remove(capture: MediaCapture, stream: CaptureStream) {
    let _ = stream.stop_capture();
    capture.remove_output(&stream);
    if let Some(trace) = capture.trace() {
        trace.flush();
    }
}

/// Reads the current cursor shape on the main queue; `None` once `cancel` is set while waiting.
fn shape_on_main_thread(cancel: &AtomicBool) -> Option<&'static str> {
    let (tx, rx) = mpsc::channel();
    DispatchQueue::main().exec_async(move || {
        let _ = tx.send(current_cursor_shape());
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
    sessions: HashMap<String, Arc<ActiveSession>>,
    activity: Option<ObjcToken>,
    screen_wake_observer: Option<ObjcToken>,
    display_reconfig_registered: bool,
    restart_generation: u64,
    last_session_error: Option<String>,
    on_all_sessions_closed: Option<Callback>,
    on_session_count_changed: Option<Arc<dyn Fn(usize) + Send + Sync>>,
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
pub struct MediaEngine {
    inner: Arc<EngineInner>,
}

unsafe extern "C-unwind" fn display_reconfiguration_callback(
    _display: u32,
    flags: CGDisplayChangeSummaryFlags,
    user_info: *mut c_void,
) {
    if user_info.is_null() || !policy::display_change_needs_restart(flags.0) {
        return;
    }
    // SAFETY: `user_info` is the engine's reconfiguration context, alive while registered.
    let weak = unsafe { &*user_info.cast::<Weak<EngineInner>>() };
    let Some(engine) = weak.upgrade() else {
        return;
    };
    let weak = weak.clone();
    engine.hop.exec_async(move || {
        if let Some(engine) = weak.upgrade() {
            engine.schedule_capture_restart();
        }
    });
}

impl EngineInner {
    fn sessions_snapshot(&self) -> Vec<(String, Arc<ActiveSession>)> {
        lock(&self.state)
            .sessions
            .iter()
            .map(|(id, session)| (id.clone(), Arc::clone(session)))
            .collect()
    }

    fn session(&self, id: &str) -> Option<Arc<ActiveSession>> {
        lock(&self.state).sessions.get(id).cloned()
    }

    fn is_current(&self, id: &str, session: &Arc<ActiveSession>) -> bool {
        lock(&self.state)
            .sessions
            .get(id)
            .is_some_and(|current| Arc::ptr_eq(current, session))
    }

    fn start_display_observers(&self, state: &mut EngineState) {
        if state.screen_wake_observer.is_none() {
            let weak = self.weak_self.clone();
            let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
                let Some(engine) = weak.upgrade() else {
                    return;
                };
                let weak = weak.clone();
                engine.hop.exec_async(move || {
                    if let Some(engine) = weak.upgrade() {
                        engine.schedule_capture_restart();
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
            state.screen_wake_observer = Some(ObjcToken(token));
        }
        if !state.display_reconfig_registered {
            // SAFETY: The callback matches the CoreGraphics signature and the context lives as
            // long as the engine, which unregisters it before freeing it.
            let status = unsafe {
                CGDisplayRegisterReconfigurationCallback(
                    Some(display_reconfiguration_callback),
                    self.reconfig_context.as_ptr().cast(),
                )
            };
            if status == CGError::Success {
                state.display_reconfig_registered = true;
            }
        }
    }

    fn stop_display_observers(&self, state: &mut EngineState) {
        state.restart_generation += 1;
        if let Some(observer) = state.screen_wake_observer.take() {
            let center = NSWorkspace::sharedWorkspace().notificationCenter();
            // SAFETY: The token came from this notification center.
            unsafe { center.removeObserver(observer_object(&observer)) };
        }
        if state.display_reconfig_registered {
            // SAFETY: Unregisters the callback registered with the same context.
            unsafe {
                CGDisplayRemoveReconfigurationCallback(
                    Some(display_reconfiguration_callback),
                    self.reconfig_context.as_ptr().cast(),
                );
            }
            state.display_reconfig_registered = false;
        }
    }

    fn schedule_capture_restart(&self) {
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
            engine.restart_active_captures(generation);
        });
    }

    fn restart_active_captures(&self, generation: u64) {
        for (id, session) in self.sessions_snapshot() {
            let cancelled = lock(&self.state).restart_generation != generation;
            if cancelled || !self.is_current(&id, &session) {
                continue;
            }
            session.restart_capture();
        }
    }

    fn update_activity(&self) {
        let (count, on_count_changed) = {
            let state = lock(&self.state);
            (state.sessions.len(), state.on_session_count_changed.clone())
        };
        self.hooks.set_session_active(count > 0);
        if let Some(callback) = on_count_changed {
            callback(count);
        }
        let mut state = lock(&self.state);
        if state.sessions.is_empty() {
            self.stop_display_observers(&mut state);
            if let Some(token) = state.activity.take() {
                // SAFETY: The token came from `beginActivityWithOptions_reason`.
                unsafe { NSProcessInfo::processInfo().endActivity(&token.0) };
            }
        } else {
            self.start_display_observers(&mut state);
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
        self.update_activity();
        let all_closed = {
            let state = lock(&self.state);
            if removed.is_some() && state.sessions.is_empty() {
                state.on_all_sessions_closed.clone()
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
        if let Some(observer) = state.screen_wake_observer.take() {
            let center = NSWorkspace::sharedWorkspace().notificationCenter();
            // SAFETY: The token came from this notification center.
            unsafe { center.removeObserver(observer_object(&observer)) };
        }
        if state.display_reconfig_registered {
            // SAFETY: Unregisters the callback registered with the same context.
            unsafe {
                CGDisplayRemoveReconfigurationCallback(
                    Some(display_reconfiguration_callback),
                    self.reconfig_context.as_ptr().cast(),
                );
            }
            state.display_reconfig_registered = false;
        }
        drop(state);
        // SAFETY: The context came from `Box::into_raw` and the callback is unregistered.
        drop(unsafe { Box::from_raw(self.reconfig_context.as_ptr()) });
    }
}

impl MediaEngine {
    /// Creates an engine on top of a transport backend and the app's hooks.
    pub fn new(
        backend: Arc<dyn MediaTransportBackend>,
        hooks: Arc<dyn EngineHooks>,
        config: EngineConfig,
    ) -> MediaEngine {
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
                    screen_wake_observer: None,
                    display_reconfig_registered: false,
                    restart_generation: 0,
                    last_session_error: None,
                    on_all_sessions_closed: None,
                    on_session_count_changed: None,
                }),
                reconfig_context: context,
            }
        });
        MediaEngine { inner }
    }

    /// Sets the callback fired when the last session closes.
    pub fn set_on_all_sessions_closed(&self, callback: Option<Callback>) {
        lock(&self.inner.state).on_all_sessions_closed = callback;
    }

    /// Sets the callback fired with the session count whenever it may have changed.
    pub fn set_on_session_count_changed(&self, callback: Option<Arc<dyn Fn(usize) + Send + Sync>>) {
        lock(&self.inner.state).on_session_count_changed = callback;
    }

    /// Codecs the backend can send.
    pub fn supported_codecs(&self) -> Vec<String> {
        self.inner.backend.supported_codecs()
    }

    /// Number of sessions.
    pub fn session_count(&self) -> usize {
        lock(&self.inner.state).sessions.len()
    }

    /// Message of the last capture start failure, cleared when a session starts streaming.
    pub fn last_session_error(&self) -> Option<String> {
        lock(&self.inner.state).last_session_error.clone()
    }

    /// Sets the last session error.
    pub fn set_last_session_error(&self, error: Option<String>) {
        lock(&self.inner.state).last_session_error = error;
    }

    /// One summary per session, sorted by session ID.
    pub fn session_summaries(&self) -> Vec<StatsMap> {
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
                    if let Some(path) = self.inner.hooks.connection_path(&viewer.id) {
                        summary.insert("networkPath".into(), Value::Str(path));
                    }
                }
            }
            summaries.push(summary);
        }
        summaries
    }

    /// Whether a session is controlled by the tailnet node `node_id`.
    pub fn is_controlled(&self, node_id: &str) -> bool {
        lock(&self.inner.state)
            .sessions
            .values()
            .any(|s| s.viewer.as_ref().is_some_and(|v| v.id == node_id))
    }

    /// Whether a session's viewer has the tailnet address `address`.
    pub fn has_viewer(&self, address: Option<&str>) -> bool {
        let Some(address) = address else {
            return false;
        };
        lock(&self.inner.state)
            .sessions
            .values()
            .any(|s| viewer_has_address(s, address))
    }

    /// Closes every direct (non-tailnet) session.
    pub fn end_direct_viewers(&self) {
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
    pub fn end_viewers(&self, address: Option<&str>) {
        let Some(address) = address else {
            return;
        };
        let matching: Vec<(String, Arc<ActiveSession>)> = self
            .inner
            .sessions_snapshot()
            .into_iter()
            .filter(|(_, s)| viewer_has_address(s, address))
            .collect();
        for (id, session) in matching {
            session.notify_direction_change();
            self.close(&id);
        }
    }

    /// Answers a viewer's offer: creates the session, reserves the control direction,
    /// negotiates and starts preparing capture. Returns `(session ID, answer SDP)`.
    pub fn answer(&self, request: AnswerRequest) -> Result<(String, String), MediaError> {
        let engine = &self.inner;
        let id = NSUUID::new().UUIDString().to_string();
        let transport = engine.backend.make_session()?;
        let capture = MediaCapture::new(Arc::clone(&transport));
        let mut event_log_path: Option<String> = None;
        if request.trace {
            if let Some(directory) = &engine.config.trace_dir {
                let trace = FrameTrace::new(
                    directory,
                    &format!("{id}.capture.csv"),
                    "ptsMs,callbackMs,returnedMs,status,displayMs",
                );
                capture.set_trace(trace.map(Arc::new));
                event_log_path = Some(
                    directory
                        .join(format!("{id}.rtc"))
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
        let callbacks = self.session_callbacks(&id);
        let session = Arc::new_cyclic(|weak| ActiveSession {
            weak_self: weak.clone(),
            transport: Arc::clone(&transport),
            capture: capture.clone(),
            viewer: request.viewer.clone(),
            direct: request.direct,
            controls: Mutex::new(engine.hooks.make_input_session(request.display_id)),
            st: Mutex::new(SessionState {
                display_id: request.display_id,
                connected: false,
                capture_started: false,
                closed: false,
                prepare: None,
                cursor_cancel: None,
                last_cursor_shape: "default".to_string(),
            }),
            gate: SerialGate::new(),
            callbacks,
            hop: engine.hop.clone(),
        });
        session.wire_callbacks();

        lock(&engine.state)
            .sessions
            .insert(id.clone(), Arc::clone(&session));
        engine.update_activity();

        let result = (|| {
            // The opposite host can see this reservation before either side starts capture.
            if let Some(viewer) = &request.viewer {
                engine
                    .hooks
                    .check_control_direction(viewer, request.switch_direction)?;
            }
            if engine.session(&id).is_none() {
                return Err(MediaError::SessionClosed);
            }

            // Reproducible comparison arm. User sessions use the live bandwidth estimate.
            let fixed_rate_bps = if capture.trace().is_some() && engine.config.benchmark_fixed_rate
            {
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
                host_ips: request.host_ips.clone(),
                direct: request.direct,
                trace_event_log_path: event_log_path.clone(),
                fixed_benchmark_bitrate_bps: fixed_rate_bps,
            };
            let answer = transport.negotiate_offer(&options, &mut |limits| {
                session.start_preparing(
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
        let did_finish: Callback = Arc::new(move || {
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
        let did_capture_stop: Callback = Arc::new(move || {
            if let Some(engine) = weak.upgrade() {
                engine.schedule_capture_restart();
            }
        });
        let weak = Arc::downgrade(&self.inner);
        let did_start: Callback = Arc::new(move || {
            if let Some(engine) = weak.upgrade() {
                lock(&engine.state).last_session_error = None;
            }
        });
        let weak = Arc::downgrade(&self.inner);
        let did_fail = Arc::new(move |error: &MediaError| {
            if let Some(engine) = weak.upgrade() {
                lock(&engine.state).last_session_error = Some(error.to_string());
            }
        });
        SessionCallbacks {
            did_finish,
            did_capture_stop,
            did_start,
            did_fail,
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
            return session.serialized_switch(|| {
                if !self.inner.is_current(session_id, &session) {
                    return Ok(false);
                }
                if !session
                    .transport
                    .update_stream(max_bitrate_mbps, update_bitrate, fps)
                {
                    return Ok(false);
                }
                session.wait_until_prepared()?;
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
        session.serialized_switch(|| {
            if !self.inner.is_current(session_id, &session) {
                return Ok(false);
            }
            session.wait_until_prepared()?;
            if !self.inner.is_current(session_id, &session) {
                return Ok(false);
            }
            if session.capture.stream().is_none() {
                session.start_missing_stream(display_id, fps, show_cursor)?;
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
    pub fn refresh_display_geometry(&self, display_id: u32) {
        for (id, session) in self.inner.sessions_snapshot() {
            if session.display_id() != display_id {
                continue;
            }
            let _ = session.serialized_switch(|| {
                if !self.inner.is_current(&id, &session) {
                    return Ok(());
                }
                session.wait_until_prepared()?;
                if !self.inner.is_current(&id, &session) {
                    return Ok(());
                }
                session.capture.refresh_geometry()
            });
        }
    }

    /// Sends a text message to every session.
    pub fn broadcast(&self, text: &str) {
        for (_, session) in self.inner.sessions_snapshot() {
            session.send_message(text);
        }
    }

    /// Renegotiates audio for a session; `None` when the session is gone or cannot renegotiate.
    pub fn enable_audio(&self, session_id: &str, sdp: &str) -> Result<Option<String>, MediaError> {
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
        let include_extended = session.capture.trace().is_some()
            || std::env::var("POLTER_EXTENDED_STATS").is_ok_and(|v| v == "1");
        let mut result = session.transport.stats(include_extended);
        if !self.inner.is_current(session_id, &session) {
            return None;
        }
        if !session.direct {
            if let Some(viewer) = &session.viewer {
                if let Some(path) = self.inner.hooks.connection_path(&viewer.id) {
                    result.insert("networkPath".into(), Value::Str(path));
                }
            }
        }
        if include_extended {
            result.insert("hostMonoMs".into(), Value::Double(FrameTrace::now_ms()));
            result.insert("hostWallMs".into(), Value::Double(crate::clock::wall_ms()));
        }
        Some(result)
    }

    /// Closes a session.
    pub fn close(&self, session_id: &str) {
        self.inner.close(session_id);
    }
}

fn viewer_has_address(session: &ActiveSession, address: &str) -> bool {
    session
        .viewer
        .as_ref()
        .and_then(|v| v.tailscale_ips.as_ref())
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
        let task = Arc::new(PrepareTask {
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
