//! Live AppKit drag: a tiny non-activating panel under the start point begins an
//! `NSDraggingSession` with file URLs when the synthesized mouse-down reaches it, then
//! synthesized drag and mouse-up events carry the session to the target.

use crate::cancel::CancelToken;
use crate::drag::{
    resolve_live_outcome, run_event_sequence, DragEventSink, DragGeometry, DropOutcome,
    EventTimings, ExecutionResult, MouseEventKind,
};
use dispatch2::{run_on_main, MainThreadBound};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{
    define_class, msg_send, AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly,
};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSDragOperation, NSDraggingContext, NSDraggingFormation,
    NSDraggingItem, NSDraggingSession, NSDraggingSource, NSEvent, NSPanel, NSResponder,
    NSStatusWindowLevel, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGDisplayBounds, CGEvent, CGEventField, CGEventSource, CGEventSourceStateID,
    CGEventTapLocation, CGEventType, CGMainDisplayID, CGMouseButton, CGPreflightPostEventAccess,
};
use objc2_foundation::{NSArray, NSObject, NSObjectProtocol, NSString, NSURL};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// Virtual key code of Escape.
const KVK_ESCAPE: u16 = 0x35;

/// Whether the process may post synthetic input events.
pub(crate) fn preflight_post_event_access() -> bool {
    CGPreflightPostEventAccess()
}

/// Global bounds of a display.
pub(crate) fn display_bounds(display_id: u32) -> CGRect {
    CGDisplayBounds(display_id)
}

/// Height of the main display.
pub(crate) fn primary_display_height() -> f64 {
    CGDisplayBounds(CGMainDisplayID()).size.height
}

type LateHandler = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct SessionInner {
    started: bool,
    ended: Option<usize>,
    late_end_handlers: Vec<LateHandler>,
}

/// Start/end state of one AppKit drag session, shared between the main thread (AppKit
/// callbacks) and the thread running the event sequence.
#[derive(Default)]
pub(crate) struct SessionState {
    inner: Mutex<SessionInner>,
    cv: Condvar,
}

impl SessionState {
    fn lock(&self) -> MutexGuard<'_, SessionInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn has_started(&self) -> bool {
        self.lock().started
    }

    fn has_ended(&self) -> bool {
        self.lock().ended.is_some()
    }

    fn mark_started(&self) {
        let mut s = self.lock();
        if s.started {
            return;
        }
        s.started = true;
        drop(s);
        self.cv.notify_all();
    }

    fn mark_ended(&self, operation: usize) {
        let mut s = self.lock();
        if s.ended.is_some() {
            return;
        }
        s.ended = Some(operation);
        let handlers = std::mem::take(&mut s.late_end_handlers);
        drop(s);
        self.cv.notify_all();
        for handler in handlers {
            handler();
        }
    }

    fn register_late_end_handler(&self, handler: LateHandler) {
        let mut s = self.lock();
        if s.ended.is_some() {
            drop(s);
            handler();
        } else {
            s.late_end_handlers.push(handler);
        }
    }

    fn wait_for_start(&self, timeout_seconds: f64) -> bool {
        let timeout = Duration::from_secs_f64(timeout_seconds.max(0.01));
        let guard = self.lock();
        let (guard, _) = match self.cv.wait_timeout_while(guard, timeout, |s| !s.started) {
            Ok(r) => r,
            Err(e) => e.into_inner(),
        };
        guard.started
    }

    fn wait_for_end(&self, timeout_seconds: f64) -> Option<usize> {
        let timeout = Duration::from_secs_f64(timeout_seconds.max(0.01));
        let guard = self.lock();
        let (guard, _) = match self
            .cv
            .wait_timeout_while(guard, timeout, |s| s.ended.is_none())
        {
            Ok(r) => r,
            Err(e) => e.into_inner(),
        };
        guard.ended
    }
}

struct SourceIvars {
    urls: Vec<Retained<NSURL>>,
    state: RefCell<Option<Arc<SessionState>>>,
    started: Cell<bool>,
    ended: Cell<bool>,
}

define_class!(
    // SAFETY: NSPanel has no subclassing requirements; the class does not implement Drop.
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TransferNonActivatingDragPanel"]
    struct DragPanel;

    impl DragPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            false
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            false
        }
    }
);

define_class!(
    // SAFETY: NSView has no subclassing requirements; the class does not implement Drop.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TransferDragSourceView"]
    #[ivars = SourceIvars]
    struct DragSourceView;

    impl DragSourceView {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.begin_drag(event);
        }
    }

    unsafe impl NSObjectProtocol for DragSourceView {}

    unsafe impl NSDraggingSource for DragSourceView {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn source_operation_mask(
            &self,
            _session: &NSDraggingSession,
            _context: NSDraggingContext,
        ) -> NSDragOperation {
            NSDragOperation::Copy | NSDragOperation::Generic
        }

        #[unsafe(method(ignoreModifierKeysForDraggingSession:))]
        fn ignore_modifier_keys(&self, _session: &NSDraggingSession) -> bool {
            true
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn session_ended(
            &self,
            _session: &NSDraggingSession,
            _point: CGPoint,
            operation: NSDragOperation,
        ) {
            if self.ivars().ended.get() {
                return;
            }
            self.ivars().ended.set(true);
            let state = self.ivars().state.borrow().clone();
            if let Some(state) = state {
                state.mark_ended(operation.0);
            }
        }
    }
);

impl DragSourceView {
    fn new(
        mtm: MainThreadMarker,
        frame: CGRect,
        urls: Vec<Retained<NSURL>>,
        state: Arc<SessionState>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SourceIvars {
            urls,
            state: RefCell::new(Some(state)),
            started: Cell::new(false),
            ended: Cell::new(false),
        });
        // SAFETY: `initWithFrame:` is NSView's designated initializer.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn clear_callbacks(&self) {
        *self.ivars().state.borrow_mut() = None;
    }

    fn begin_drag(&self, event: &NSEvent) {
        if self.ivars().started.get() {
            return;
        }
        self.ivars().started.set(true);
        let frame = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(16.0, 16.0));
        let items: Vec<Retained<NSDraggingItem>> = self
            .ivars()
            .urls
            .iter()
            .map(|url| {
                let item = NSDraggingItem::initWithPasteboardWriter(
                    NSDraggingItem::alloc(),
                    ProtocolObject::from_ref(&**url),
                );
                // SAFETY: a nil contents object is allowed and means no drag image.
                unsafe { item.setDraggingFrame_contents(frame, None) };
                item
            })
            .collect();
        let session = self.beginDraggingSessionWithItems_event_source(
            &NSArray::from_retained_slice(&items),
            event,
            ProtocolObject::from_ref(self),
        );
        session.setAnimatesToStartingPositionsOnCancelOrFail(false);
        session.setDraggingFormation(NSDraggingFormation::None);
        if let Some(window) = self.window() {
            window.setIgnoresMouseEvents(true);
            window.orderOut(None);
        }
        let state = self.ivars().state.borrow().clone();
        if let Some(state) = state {
            state.mark_started();
        }
    }
}

type PanelHandle = MainThreadBound<(Retained<DragPanel>, Retained<DragSourceView>)>;

fn create_panel(
    geometry: &DragGeometry,
    files: &[PathBuf],
    state: Arc<SessionState>,
) -> PanelHandle {
    let frame = geometry.panel_frame_ns;
    let paths: Vec<String> = files
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    run_on_main(move |mtm| {
        let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
        let this = DragPanel::alloc(mtm).set_ivars(());
        // SAFETY: NSPanel's designated initializer with valid style, backing and defer flag.
        let panel: Retained<DragPanel> = unsafe {
            msg_send![super(this), initWithContentRect: frame, styleMask: style, backing: NSBackingStoreType::Buffered, defer: false]
        };
        // SAFETY: the panel is owned through `Retained`, so AppKit must not release it on close.
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(false);
        panel.setLevel(NSStatusWindowLevel);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        panel.setIgnoresMouseEvents(false);

        let urls: Vec<Retained<NSURL>> = paths
            .iter()
            .map(|p| NSURL::fileURLWithPath(&NSString::from_str(p)))
            .collect();
        let view_frame = CGRect::new(CGPoint::new(0.0, 0.0), frame.size);
        let view = DragSourceView::new(mtm, view_frame, urls, state);
        panel.setContentView(Some(&view));
        panel.orderFrontRegardless();
        MainThreadBound::new((panel, view), mtm)
    })
}

fn teardown_panel(handle: PanelHandle) {
    run_on_main(move |mtm| {
        let (panel, view) = handle.into_inner(mtm);
        view.clear_callbacks();
        panel.setIgnoresMouseEvents(true);
        panel.orderOut(None);
        panel.close();
    });
}

struct LiveSink {
    source: Option<CFRetained<CGEventSource>>,
    fallback_release_up: CFRetained<CGEvent>,
    state: Arc<SessionState>,
    start_timeout: f64,
    end_timeout: f64,
}

fn cg_type(kind: MouseEventKind) -> CGEventType {
    match kind {
        MouseEventKind::MouseMoved => CGEventType::MouseMoved,
        MouseEventKind::LeftMouseDown => CGEventType::LeftMouseDown,
        MouseEventKind::LeftMouseDragged => CGEventType::LeftMouseDragged,
        MouseEventKind::LeftMouseUp => CGEventType::LeftMouseUp,
    }
}

impl DragEventSink for LiveSink {
    fn post_mouse_event(
        &mut self,
        kind: MouseEventKind,
        point: CGPoint,
        previous: Option<CGPoint>,
    ) -> bool {
        let event = CGEvent::new_mouse_event(
            self.source.as_deref(),
            cg_type(kind),
            point,
            CGMouseButton::Left,
        );
        if let Some(event) = event {
            if kind == MouseEventKind::LeftMouseDown || kind == MouseEventKind::LeftMouseUp {
                CGEvent::set_integer_value_field(
                    Some(&event),
                    CGEventField::MouseEventClickState,
                    1,
                );
            }
            if let (MouseEventKind::LeftMouseDragged, Some(prev)) = (kind, previous) {
                CGEvent::set_integer_value_field(
                    Some(&event),
                    CGEventField::MouseEventDeltaX,
                    (point.x - prev.x).round() as i64,
                );
                CGEvent::set_integer_value_field(
                    Some(&event),
                    CGEventField::MouseEventDeltaY,
                    (point.y - prev.y).round() as i64,
                );
            }
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
            return true;
        }
        if kind == MouseEventKind::LeftMouseUp {
            CGEvent::set_location(Some(&self.fallback_release_up), point);
            CGEvent::post(
                CGEventTapLocation::HIDEventTap,
                Some(&self.fallback_release_up),
            );
            return true;
        }
        false
    }

    fn post_cancel_key(&mut self) {
        for down in [true, false] {
            if let Some(e) = CGEvent::new_keyboard_event(self.source.as_deref(), KVK_ESCAPE, down) {
                CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&e));
            }
        }
    }

    fn wait_for_session_start(&mut self) -> bool {
        self.state.wait_for_start(self.start_timeout)
    }

    fn wait_for_session_end(&mut self) -> Option<usize> {
        self.state.wait_for_end(self.end_timeout)
    }
}

/// Runs a real drag of `files` along `geometry`. Must not be called on the main thread,
/// whose run loop has to deliver the AppKit drag callbacks meanwhile; there it rejects.
pub(crate) fn run_live_drag(
    files: &[PathBuf],
    geometry: &DragGeometry,
    timeout_seconds: f64,
    cancel: &CancelToken,
) -> ExecutionResult {
    if MainThreadMarker::new().is_some() {
        return ExecutionResult::new(DropOutcome::Rejected);
    }
    let state = Arc::new(SessionState::default());
    let handle = create_panel(geometry, files, state.clone());

    let source = CGEventSource::new(CGEventSourceStateID::Private)
        .or_else(|| CGEventSource::new(CGEventSourceStateID::HIDSystemState));
    let Some(fallback_release_up) = CGEvent::new_mouse_event(
        source.as_deref(),
        CGEventType::LeftMouseUp,
        geometry.start_cg,
        CGMouseButton::Left,
    ) else {
        teardown_panel(handle);
        return ExecutionResult::new(DropOutcome::Rejected);
    };
    CGEvent::set_integer_value_field(
        Some(&fallback_release_up),
        CGEventField::MouseEventClickState,
        1,
    );

    let mut sink = LiveSink {
        source,
        fallback_release_up,
        state: state.clone(),
        start_timeout: 0.35_f64.min(0.1_f64.max(timeout_seconds)),
        end_timeout: timeout_seconds,
    };
    let outcome = run_event_sequence(geometry, &mut sink, EventTimings::default(), cancel);
    drop(sink);

    let started = state.has_started();
    let ended = state.has_ended();
    let effective = resolve_live_outcome(outcome, started, ended);
    if started && !ended {
        // Keep the panel alive (hidden, ignoring events) and hold the drag slot until
        // draggingSession:endedAtPoint:operation: actually fires.
        let st = state.clone();
        return ExecutionResult::with_settle(
            effective,
            Box::new(move |on_settled| {
                st.register_late_end_handler(Box::new(move || {
                    teardown_panel(handle);
                    on_settled();
                }));
            }),
        );
    }

    teardown_panel(handle);
    ExecutionResult::new(effective)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn session_state_waits_and_late_handlers() {
        let s = Arc::new(SessionState::default());
        assert!(!s.wait_for_start(0.0));
        assert_eq!(s.wait_for_end(0.02), None);

        let s2 = s.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            s2.mark_started();
            s2.mark_started();
        });
        assert!(s.wait_for_start(2.0));
        t.join().unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        s.register_late_end_handler(Box::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        s.mark_ended(1);
        s.mark_ended(0);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(s.wait_for_end(0.01), Some(1));
        let c = calls.clone();
        s.register_late_end_handler(Box::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn live_sink_events_build_without_posting() {
        // Event objects can be created without input-monitoring permission.
        let e = CGEvent::new_mouse_event(
            None,
            CGEventType::LeftMouseDragged,
            CGPoint::new(10.0, 10.0),
            CGMouseButton::Left,
        );
        assert!(e.is_some());
        assert_eq!(
            cg_type(MouseEventKind::LeftMouseUp),
            CGEventType::LeftMouseUp
        );
    }
}
