//! The hub window (traffic-light placement), its controller (show, auto height, polling) and
//! main-thread timers.

use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::rc::{Rc, Weak as RcWeak};
use std::time::Duration;

use block2::{RcBlock, StackBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{define_class, msg_send, ClassType, MainThreadOnly};
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAnimationContext, NSApplication,
    NSApplicationActivationPolicy, NSBackingStoreType, NSPanel, NSResponder,
    NSTitlebarSeparatorStyle, NSWindow, NSWindowButton, NSWindowCollectionBehavior,
    NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_foundation::{
    MainThreadMarker, NSNotificationCenter, NSObject, NSPoint, NSRect, NSSize, NSString, NSTimer,
};
use objc2_quartz_core::{kCAMediaTimingFunctionEaseInEaseOut, CAMediaTimingFunction};

use crate::controls::ActionTarget;
use crate::layout::{
    self, HeightFit, INITIAL_HEIGHT, MAX_MANUAL_HEIGHT, MIN_HEIGHT, TITLEBAR_HEIGHT, WINDOW_WIDTH,
};
use crate::main_window::HubViewController;
use crate::model::{HubViewModel, Scheduler};

/// Runs closures later on the main run loop with one-shot `NSTimer`s.
#[derive(Debug, Clone, Copy)]
pub struct MainScheduler {
    _mtm: MainThreadMarker,
}

impl MainScheduler {
    /// Creates the scheduler (main thread only).
    pub fn new(mtm: MainThreadMarker) -> MainScheduler {
        MainScheduler { _mtm: mtm }
    }
}

/// Schedules a timer on the current (main) run loop.
pub(crate) fn schedule_timer(
    interval: f64,
    repeats: bool,
    f: impl Fn() + 'static,
) -> Retained<NSTimer> {
    let block = RcBlock::new(move |_timer: NonNull<NSTimer>| f());
    // SAFETY: the timer is scheduled on the main run loop, so the block only ever runs on the
    // main thread that created it.
    unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(interval, repeats, &block) }
}

impl Scheduler for MainScheduler {
    fn after(&self, delay: Duration, f: Box<dyn FnOnce()>) {
        let slot = RefCell::new(Some(f));
        let _ = schedule_timer(delay.as_secs_f64(), false, move || {
            let f = slot.borrow_mut().take();
            if let Some(f) = f {
                f();
            }
        });
    }
}

define_class!(
    // SAFETY: NSWindow has no subclassing requirements; no Drop.
    #[unsafe(super(NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    /// Main window that keeps the traffic lights on the center line of the 44-pt header band.
    pub struct HubWindow;

    impl HubWindow {
        #[unsafe(method(layoutIfNeeded))]
        fn layout_if_needed_override(&self) {
            // SAFETY: no arguments, no return value.
            let _: () = unsafe { msg_send![super(self), layoutIfNeeded] };
            self.reposition_traffic_lights();
        }
    }

    unsafe impl NSObjectProtocol for HubWindow {}
);

impl HubWindow {
    fn create(mtm: MainThreadMarker) -> Retained<HubWindow> {
        let this = Self::alloc(mtm).set_ivars(());
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable
            | NSWindowStyleMask::FullSizeContentView;
        let rect = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(WINDOW_WIDTH, INITIAL_HEIGHT),
        );
        // SAFETY: NSWindow's designated initializer; the window is not released when closed (set below).
        unsafe {
            msg_send![super(this), initWithContentRect: rect, styleMask: style, backing: NSBackingStoreType::Buffered, defer: false]
        }
    }

    /// Runs the window's layout pass.
    pub fn layout_if_needed(&self) {
        // SAFETY: no arguments, no return value.
        let _: () = unsafe { msg_send![self, layoutIfNeeded] };
    }

    /// Places close / minimize / zoom at x = 18, 38, 58, centered 24 pt from the top.
    pub fn reposition_traffic_lights(&self) {
        if let Some(close) = self.standardWindowButton(NSWindowButton::CloseButton) {
            // SAFETY: reading superviews of live views on the main thread.
            if let Some(titlebar_view) = unsafe { close.superview() } {
                // SAFETY: as above.
                if let Some(container) = unsafe { titlebar_view.superview() } {
                    let cf = container.frame();
                    if cf.size.height < TITLEBAR_HEIGHT {
                        let delta = TITLEBAR_HEIGHT - cf.size.height;
                        let mut nf = cf;
                        nf.size.height = TITLEBAR_HEIGHT;
                        // SAFETY: as above.
                        let flipped =
                            unsafe { container.superview() }.is_some_and(|s| s.isFlipped());
                        if !flipped {
                            nf.origin.y -= delta;
                        }
                        container.setFrame(nf);
                        titlebar_view.setFrame(container.bounds());
                    }
                }
            }
        }
        let buttons = [
            NSWindowButton::CloseButton,
            NSWindowButton::MiniaturizeButton,
            NSWindowButton::ZoomButton,
        ];
        for (kind, x) in buttons.into_iter().zip(layout::TRAFFIC_LIGHT_X) {
            let Some(btn) = self.standardWindowButton(kind) else {
                continue;
            };
            // SAFETY: as above.
            let Some(sv) = (unsafe { btn.superview() }) else {
                continue;
            };
            let f = btn.frame();
            let y = layout::traffic_light_y(sv.isFlipped(), sv.bounds().size.height, f.size.height);
            btn.setFrameOrigin(NSPoint::new(x, y));
        }
    }
}

struct Timers {
    poll: Option<Retained<NSTimer>>,
    peer: Option<Retained<NSTimer>>,
}

/// Owns the hub window: creates it on first show, fits its height and polls the host.
pub struct MainWindowController {
    /// The view model.
    pub model: Rc<HubViewModel>,
    me: RcWeak<MainWindowController>,
    mtm: MainThreadMarker,
    window: RefCell<Option<Retained<HubWindow>>>,
    view_controller: RefCell<Option<Rc<HubViewController>>>,
    timers: RefCell<Timers>,
    user_resized: Cell<bool>,
    last_target_height: Cell<f64>,
    suppress_next_become_key_refresh: Cell<bool>,
    observers: RefCell<Vec<Retained<ActionTarget>>>,
}

impl MainWindowController {
    /// Creates the controller (the window is created on first [`show`](Self::show)).
    pub fn new(mtm: MainThreadMarker, model: Rc<HubViewModel>) -> Rc<MainWindowController> {
        Rc::new_cyclic(|me| MainWindowController {
            model,
            me: me.clone(),
            mtm,
            window: RefCell::new(None),
            view_controller: RefCell::new(None),
            timers: RefCell::new(Timers {
                poll: None,
                peer: None,
            }),
            user_resized: Cell::new(false),
            last_target_height: Cell::new(INITIAL_HEIGHT),
            suppress_next_become_key_refresh: Cell::new(false),
            observers: RefCell::new(Vec::new()),
        })
    }

    /// The window, once shown.
    pub fn window(&self) -> Option<Retained<HubWindow>> {
        self.window.borrow().clone()
    }

    /// The hub view controller, once shown.
    pub fn view_controller(&self) -> Option<Rc<HubViewController>> {
        self.view_controller.borrow().clone()
    }

    fn observe(&self, window: &HubWindow, name: &NSString, f: impl Fn() + 'static) {
        let target = ActionTarget::new(self.mtm, move |_| f());
        // SAFETY: the observer is retained in `self.observers` and removed in Drop; the selector
        // is implemented by ActionTarget.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &target,
                ActionTarget::action(),
                Some(name),
                Some(window as &AnyObject),
            );
        }
        self.observers.borrow_mut().push(target);
    }

    /// Shows the window, creating it first if needed, and starts polling.
    pub fn show(&self, refresh_peers: bool) {
        let mtm = self.mtm;
        if self.window.borrow().is_none() {
            let weak = self.me.clone();
            let vc = HubViewController::new(
                mtm,
                self.model.clone(),
                Some(Rc::new(move |h| {
                    if let Some(this) = weak.upgrade() {
                        this.fit_window_height(h);
                    }
                })),
            );
            let win = HubWindow::create(mtm);
            // SAFETY: the window is owned by this controller; AppKit must not release it on close.
            unsafe { win.setReleasedWhenClosed(false) };
            win.setContentViewController(Some(&vc.controller));
            win.setTitle(&NSString::from_str(polter_brand::APP_NAME));
            win.setTitleVisibility(NSWindowTitleVisibility::Hidden);
            win.setTitlebarAppearsTransparent(true);
            win.setTitlebarSeparatorStyle(NSTitlebarSeparatorStyle::None);
            win.setStyleMask(
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable
                    | NSWindowStyleMask::Resizable
                    | NSWindowStyleMask::FullSizeContentView,
            );
            win.setCollectionBehavior(
                win.collectionBehavior() | NSWindowCollectionBehavior::FullScreenNone,
            );
            win.setMovableByWindowBackground(true);
            win.setBackgroundColor(Some(&crate::palette::window()));
            win.setContentSize(NSSize::new(WINDOW_WIDTH, INITIAL_HEIGHT));
            win.setContentMinSize(NSSize::new(WINDOW_WIDTH, MIN_HEIGHT));
            win.setContentMaxSize(NSSize::new(WINDOW_WIDTH, MAX_MANUAL_HEIGHT));
            win.center();

            // SAFETY: reading immutable AppKit constants.
            let (did_resize, did_end_live, did_become_key, will_start_live, will_close) = unsafe {
                (
                    objc2_app_kit::NSWindowDidResizeNotification,
                    objc2_app_kit::NSWindowDidEndLiveResizeNotification,
                    objc2_app_kit::NSWindowDidBecomeKeyNotification,
                    objc2_app_kit::NSWindowWillStartLiveResizeNotification,
                    objc2_app_kit::NSWindowWillCloseNotification,
                )
            };
            let w = self.me.clone();
            self.observe(&win, did_resize, move || {
                if let Some(win) = w.upgrade().and_then(|t| t.window()) {
                    win.reposition_traffic_lights();
                }
            });
            let w = self.me.clone();
            self.observe(&win, did_end_live, move || {
                if let Some(win) = w.upgrade().and_then(|t| t.window()) {
                    win.reposition_traffic_lights();
                }
            });
            let w = self.me.clone();
            self.observe(&win, did_become_key, move || {
                if let Some(this) = w.upgrade() {
                    this.window_did_become_key();
                }
            });
            let w = self.me.clone();
            self.observe(&win, will_start_live, move || {
                if let Some(this) = w.upgrade() {
                    this.user_resized.set(true);
                }
            });
            let w = self.me.clone();
            self.observe(&win, will_close, move || {
                if let Some(this) = w.upgrade() {
                    this.window_will_close();
                }
            });
            win.reposition_traffic_lights();
            *self.window.borrow_mut() = Some(win);
            *self.view_controller.borrow_mut() = Some(vc.clone());
            self.fit_window_height(vc.natural_content_height());
        }
        let ui_test_mode = self.model.ui_test_mode();
        if !ui_test_mode {
            self.model.refresh_local();
        }
        if let Some(vc) = self.view_controller() {
            let state = self.model.make_state();
            vc.render(&state, false);
        }
        let window = self.window();
        let is_key = window.as_ref().is_some_and(|w| w.isKeyWindow());
        self.suppress_next_become_key_refresh
            .set(!refresh_peers && !is_key);
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        if let Some(w) = &window {
            w.makeKeyAndOrderFront(None);
            w.reposition_traffic_lights();
        }
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
        if !ui_test_mode {
            self.start_polling();
        }
        if refresh_peers && !ui_test_mode {
            self.model.refresh_peers(false, false);
        }
    }

    fn window_did_become_key(&self) {
        if self.model.ui_test_mode() {
            return;
        }
        self.model.refresh_local();
        if self.suppress_next_become_key_refresh.get() {
            self.suppress_next_become_key_refresh.set(false);
            return;
        }
        self.model.refresh_viewing_peers();
        self.model.refresh_peers(false, false);
    }

    fn fit_window_height(&self, desired_content_height: f64) {
        let Some(window) = self.window() else { return };
        let screen_height = window.screen().map(|s| s.visibleFrame().size.height);
        let current = window.contentRectForFrameRect(window.frame()).size.height;
        let fit = layout::fit_window_height(
            desired_content_height,
            screen_height,
            current,
            self.last_target_height.get(),
            self.user_resized.get(),
        );
        let HeightFit::Resize(clamped) = fit else {
            return;
        };
        self.last_target_height.set(clamped);

        let old = window.frame();
        let new_rect = window.frameRectForContentRect(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(old.size.width, clamped),
        ));
        let mut target = old;
        target.size.height = new_rect.size.height;
        target.origin.y = old.origin.y + old.size.height - new_rect.size.height;

        if !window.isVisible() {
            window.setFrame_display_animate(target, true, false);
            return;
        }
        let block = StackBlock::new(|ctx: NonNull<NSAnimationContext>| {
            // SAFETY: AppKit passes a valid animation context for the duration of the block.
            let ctx = unsafe { ctx.as_ref() };
            ctx.setDuration(0.22);
            // SAFETY: reading an immutable QuartzCore constant.
            let name = unsafe { kCAMediaTimingFunctionEaseInEaseOut };
            ctx.setTimingFunction(Some(&CAMediaTimingFunction::functionWithName(name)));
            window.animator().setFrame_display(target, true);
        });
        NSAnimationContext::runAnimationGroup(&block);
    }

    fn window_will_close(&self) {
        {
            let mut t = self.timers.borrow_mut();
            if let Some(p) = t.poll.take() {
                p.invalidate();
            }
            if let Some(p) = t.peer.take() {
                p.invalidate();
            }
        }
        let closing = self.window();
        let mtm = self.mtm;
        let slot = RefCell::new(Some(closing));
        // Hide the Dock icon again once closed so the app stays quietly in the menu bar.
        let _ = schedule_timer(0.0, false, move || {
            let Some(closing) = slot.borrow_mut().take() else {
                return;
            };
            let app = NSApplication::sharedApplication(mtm);
            let has_visible_main = app.windows().iter().any(|w| {
                let same = closing.as_ref().is_some_and(|c| std::ptr::eq(&*w, &***c));
                !same
                    && w.isVisible()
                    && w.canBecomeMainWindow()
                    && !w.isKindOfClass(NSPanel::class())
            });
            if !has_visible_main {
                app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
            }
        });
    }

    fn start_polling(&self) {
        let mut t = self.timers.borrow_mut();
        if let Some(p) = t.poll.take() {
            p.invalidate();
        }
        let weak = Rc::downgrade(&self.model);
        t.poll = Some(schedule_timer(2.0, true, move || {
            if let Some(m) = weak.upgrade() {
                m.refresh_local();
            }
        }));
        if let Some(p) = t.peer.take() {
            p.invalidate();
        }
        let weak = Rc::downgrade(&self.model);
        t.peer = Some(schedule_timer(8.0, true, move || {
            if let Some(m) = weak.upgrade() {
                m.refresh_peers(false, true);
            }
        }));
    }
}

impl Drop for MainWindowController {
    fn drop(&mut self) {
        let t = self.timers.get_mut();
        if let Some(p) = t.poll.take() {
            p.invalidate();
        }
        if let Some(p) = t.peer.take() {
            p.invalidate();
        }
        let center = NSNotificationCenter::defaultCenter();
        for o in self.observers.get_mut().drain(..) {
            // SAFETY: removing an observer that this controller registered.
            unsafe { center.removeObserver(&o) };
            o.clear();
        }
    }
}
