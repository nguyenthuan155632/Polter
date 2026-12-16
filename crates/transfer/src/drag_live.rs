//! Live AppKit drag: a tiny non-activating panel under the start point begins an
//! `NSDraggingSession` with file URLs when the synthesized mouse-down reaches it, then
//! synthesized drag and mouse-up events carry the session to the target.

use crate::cancel::CancelToken;
use crate::drag::{
    judge_live_drag, play_events, DragEventSink, DragLayout, DropVerdict, EventTimings,
    MouseEventKind, RunReport,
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
pub(crate) fn screen_rect(display_id: u32) -> CGRect {
    CGDisplayBounds(display_id)
}

/// Height of the main display.
pub(crate) fn main_screen_height() -> f64 {
    CGDisplayBounds(CGMainDisplayID()).size.height
}

type LateHandler = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct SessionInner {
    started: bool,
    ended: Option<usize>,
    late_enders: Vec<LateHandler>,
}

/// Start/end state of one AppKit drag session, shared between the main thread (AppKit
/// callbacks) and the thread running the event sequence.
#[derive(Default)]
pub(crate) struct ViewerPhase {
    inner: Mutex<SessionInner>,
    cv: Condvar,
}

impl ViewerPhase {
    fn lock(&self) -> MutexGuard<'_, SessionInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn started_flag(&self) -> bool {
        self.lock().started
    }

    fn ended_flag(&self) -> bool {
        self.lock().ended.is_some()
    }

    fn flag_started(&self) {
        let mut s = self.lock();
        if s.started {
            return;
        }
        s.started = true;
        drop(s);
        self.cv.notify_all();
    }

    fn flag_ended(&self, operation: usize) {
        let mut s = self.lock();
        if s.ended.is_some() {
            return;
        }
        s.ended = Some(operation);
        let handlers = std::mem::take(&mut s.late_enders);
        drop(s);
        self.cv.notify_all();
        for handler in handlers {
            handler();
        }
    }

    fn add_late_ender(&self, handler: LateHandler) {
        let mut s = self.lock();
        if s.ended.is_some() {
            drop(s);
            handler();
        } else {
            s.late_enders.push(handler);
        }
    }

    fn await_begin(&self, limit_secs: f64) -> bool {
        let timeout = Duration::from_secs_f64(limit_secs.max(0.01));
        let guard = self.lock();
        let (guard, _) = match self.cv.wait_timeout_while(guard, timeout, |s| !s.started) {
            Ok(r) => r,
            Err(e) => e.into_inner(),
        };
        guard.started
    }

    fn await_end(&self, limit_secs: f64) -> Option<usize> {
        let timeout = Duration::from_secs_f64(limit_secs.max(0.01));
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
    state: RefCell<Option<Arc<ViewerPhase>>>,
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
    struct PickupView;

    impl PickupView {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.begin_drag(event);
        }
    }

    unsafe impl NSObjectProtocol for PickupView {}

    unsafe impl NSDraggingSource for PickupView {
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
                state.flag_ended(operation.0);
            }
        }
    }
);

impl PickupView {
    fn new(
        mtm: MainThreadMarker,
        frame: CGRect,
        urls: Vec<Retained<NSURL>>,
        state: Arc<ViewerPhase>,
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

    fn drop_hooks(&self) {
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
            state.flag_started();
        }
    }
}

type PanelHandle = MainThreadBound<(Retained<DragPanel>, Retained<PickupView>)>;

fn create_panel(geometry: &DragLayout, files: &[PathBuf], state: Arc<ViewerPhase>) -> PanelHandle {
    let frame = geometry.panel_rect_appkit;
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
        let view = PickupView::new(mtm, view_frame, urls, state);
        panel.setContentView(Some(&view));
        panel.orderFrontRegardless();
        MainThreadBound::new((panel, view), mtm)
    })
}

fn dismiss_panel(handle: PanelHandle) {
    run_on_main(move |mtm| {
        let (panel, view) = handle.into_inner(mtm);
        view.drop_hooks();
        panel.setIgnoresMouseEvents(true);
        panel.orderOut(None);
        panel.close();
    });
}

struct LiveSink {
    source: Option<CFRetained<CGEventSource>>,
    safety_release: CFRetained<CGEvent>,
    state: Arc<ViewerPhase>,
    begin_limit: f64,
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
    fn send_mouse(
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
            CGEvent::set_location(Some(&self.safety_release), point);
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&self.safety_release));
            return true;
        }
        false
    }

    fn send_escape(&mut self) {
        for down in [true, false] {
            if let Some(e) = CGEvent::new_keyboard_event(self.source.as_deref(), KVK_ESCAPE, down) {
                CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&e));
            }
        }
    }

    fn await_drag_start(&mut self) -> bool {
        self.state.await_begin(self.begin_limit)
    }

    fn await_drag_end(&mut self) -> Option<usize> {
        self.state.await_end(self.end_timeout)
    }
}

/// Runs a real drag of `files` along `geometry`. Must not be called on the main thread,
/// whose run loop has to deliver the AppKit drag callbacks meanwhile; there it rejects.
pub(crate) fn drive_live_drag(
    files: &[PathBuf],
    geometry: &DragLayout,
    limit_secs: f64,
    cancel: &CancelToken,
) -> RunReport {
    if MainThreadMarker::new().is_some() {
        return RunReport::new(DropVerdict::Rejected);
    }
    let state = Arc::new(ViewerPhase::default());
    let handle = create_panel(geometry, files, state.clone());

    let source = CGEventSource::new(CGEventSourceStateID::Private)
        .or_else(|| CGEventSource::new(CGEventSourceStateID::HIDSystemState));
    let Some(safety_release) = CGEvent::new_mouse_event(
        source.as_deref(),
        CGEventType::LeftMouseUp,
        geometry.origin_quartz,
        CGMouseButton::Left,
    ) else {
        dismiss_panel(handle);
        return RunReport::new(DropVerdict::Rejected);
    };
    CGEvent::set_integer_value_field(Some(&safety_release), CGEventField::MouseEventClickState, 1);

    let mut sink = LiveSink {
        source,
        safety_release,
        state: state.clone(),
        begin_limit: 0.35_f64.min(0.1_f64.max(limit_secs)),
        end_timeout: limit_secs,
    };
    let outcome = play_events(geometry, &mut sink, EventTimings::default(), cancel);
    drop(sink);

    let started = state.started_flag();
    let ended = state.ended_flag();
    let effective = judge_live_drag(outcome, started, ended);
    if started && !ended {
        // Keep the panel alive (hidden, ignoring events) and hold the drag slot until
        // draggingSession:endedAtPoint:operation: actually fires.
        let st = state.clone();
        return RunReport::with_settle(
            effective,
            Box::new(move |on_settled| {
                st.add_late_ender(Box::new(move || {
                    dismiss_panel(handle);
                    on_settled();
                }));
            }),
        );
    }

    dismiss_panel(handle);
    RunReport::new(effective)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn session_state_waits_and_late_handlers() {
        let s = Arc::new(ViewerPhase::default());
        assert!(!s.await_begin(0.0));
        assert_eq!(s.await_end(0.02), None);

        let s2 = s.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            s2.flag_started();
            s2.flag_started();
        });
        assert!(s.await_begin(2.0));
        t.join().unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        s.add_late_ender(Box::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        s.flag_ended(1);
        s.flag_ended(0);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(s.await_end(0.01), Some(1));
        let c = calls.clone();
        s.add_late_ender(Box::new(move || {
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
