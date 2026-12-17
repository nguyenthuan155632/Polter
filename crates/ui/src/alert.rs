//! `NSAlert` presented as a floating window instead of a modal session.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSAlert, NSAlertStyle, NSApplication, NSButton, NSFloatingWindowLevel};
use objc2_foundation::{MainThreadMarker, NSNotificationCenter, NSString};

use crate::controls::ActionTarget;
use crate::language::UiLanguage;

/// First button (`NSAlertFirstButtonReturn`).
pub const FIRST_BUTTON: isize = 1000;
/// Second button.
pub const SECOND_BUTTON: isize = 1001;
/// Third button.
pub const THIRD_BUTTON: isize = 1002;
/// Window closed without a button (`NSModalResponseCancel`).
pub const MODAL_RESPONSE_CANCEL: isize = 0;

/// Tag of the button at `index`.
pub fn button_tag(index: usize) -> isize {
    let responses = [FIRST_BUTTON, SECOND_BUTTON, THIRD_BUTTON];
    if index < responses.len() {
        responses[index]
    } else {
        1000 + index as isize
    }
}

/// Copies a troubleshooting prompt from (context, raw error, status).
pub type PromptCopier = Rc<dyn Fn(&str, &str, &str)>;

/// Button handler: return `true` to keep the alert open.
pub type ButtonHook = Rc<dyn Fn(isize, &NSButton) -> bool>;
/// Called once with the final response.
pub type ResponseHook = Rc<dyn Fn(isize)>;

/// A presented alert.
pub struct FloatingAlert {
    alert: Retained<NSAlert>,
    tag: Option<String>,
    button_hook: Option<ButtonHook>,
    response_hook: ResponseHook,
    completed: Cell<bool>,
    targets: RefCell<Vec<Retained<ActionTarget>>>,
}

thread_local! {
    static ACTIVE: RefCell<Vec<Rc<FloatingAlert>>> = const { RefCell::new(Vec::new()) };
}

impl FloatingAlert {
    /// Number of alerts currently shown.
    pub fn open_alerts() -> usize {
        ACTIVE.with(|a| a.borrow().len())
    }

    /// Error alert with "OK" and "Copy for AI"; the latter calls `prompt_copier(context, failure_text, status)`.
    #[allow(clippy::too_many_arguments)]
    pub fn show_failure(
        mtm: MainThreadMarker,
        tag: &str,
        title: &str,
        summary: &str,
        context: &str,
        failure_text: &str,
        status: &str,
        prompt_copier: PromptCopier,
    ) {
        let alert = NSAlert::new(mtm);
        alert.setAlertStyle(NSAlertStyle::Warning);
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(summary));
        let ok =
            alert.addButtonWithTitle(&NSString::from_str(&UiLanguage::shared().t("update.ok")));
        ok.setKeyEquivalent(&NSString::from_str("\r"));
        alert.addButtonWithTitle(&NSString::from_str(&UiLanguage::shared().t("ai.copy")));
        let (context, failure_text, status) = (
            context.to_string(),
            failure_text.to_string(),
            status.to_string(),
        );
        let weak_alert = objc2::rc::Weak::from_retained(&alert);
        let button_hook: ButtonHook = Rc::new(move |response, button| {
            if response != SECOND_BUTTON {
                return false;
            }
            prompt_copier(&context, &failure_text, &status);
            if let Some(alert) = weak_alert.load() {
                alert.setInformativeText(&NSString::from_str(&UiLanguage::shared().t("ai.copied")));
            }
            button.setTitle(&NSString::from_str(&UiLanguage::shared().t("share.copied")));
            button.setEnabled(false);
            true
        });
        Self::present(mtm, alert, Some(tag), Some(button_hook), Rc::new(|_| {}));
    }

    /// Shows `alert` as a floating window; an alert with the same `tag` is brought forward instead.
    pub fn present(
        mtm: MainThreadMarker,
        alert: Retained<NSAlert>,
        tag: Option<&str>,
        button_hook: Option<ButtonHook>,
        response_hook: ResponseHook,
    ) {
        let app = NSApplication::sharedApplication(mtm);
        if let Some(tag) = tag {
            let existing = ACTIVE.with(|a| {
                a.borrow()
                    .iter()
                    .find(|c| c.tag.as_deref() == Some(tag))
                    .cloned()
            });
            if let Some(existing) = existing {
                #[allow(deprecated)]
                app.activateIgnoringOtherApps(true);
                existing.alert.window().makeKeyAndOrderFront(None);
                return;
            }
        }
        let controller = Rc::new(FloatingAlert {
            alert: alert.clone(),
            tag: tag.map(str::to_string),
            button_hook,
            response_hook,
            completed: Cell::new(false),
            targets: RefCell::new(Vec::new()),
        });
        ACTIVE.with(|a| a.borrow_mut().push(controller.clone()));
        alert.layout();
        for (index, button) in alert.buttons().iter().enumerate() {
            let weak = Rc::downgrade(&controller);
            let target = ActionTarget::new(mtm, move |sender| {
                let Some(this) = weak.upgrade() else { return };
                if let Some(button) = sender.and_then(|s| s.downcast_ref::<NSButton>()) {
                    this.alert_button_hit(button);
                }
            });
            target.attach(&button);
            button.setTag(button_tag(index));
            controller.targets.borrow_mut().push(target);
        }
        let window = alert.window();
        // SAFETY: the alert (and its window) stays retained by the controller until it finishes.
        unsafe { window.setReleasedWhenClosed(false) };
        let weak = Rc::downgrade(&controller);
        let close_target = ActionTarget::new(mtm, move |_| {
            if let Some(this) = weak.upgrade() {
                this.finish(MODAL_RESPONSE_CANCEL, false);
            }
        });
        // SAFETY: reading an immutable AppKit constant; the observer is removed in `finish`.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &close_target,
                ActionTarget::action(),
                Some(objc2_app_kit::NSWindowWillCloseNotification),
                Some(&*window as &AnyObject),
            );
        }
        controller.targets.borrow_mut().push(close_target);
        window.setLevel(NSFloatingWindowLevel);
        window.center();
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
        window.makeKeyAndOrderFront(None);
    }

    fn alert_button_hit(&self, sender: &NSButton) {
        let response = sender.tag();
        if let Some(button_hook) = &self.button_hook {
            if button_hook(response, sender) {
                // SAFETY: no arguments, no return value.
                let _: () = unsafe { objc2::msg_send![&*self.alert.window(), layoutIfNeeded] };
                return;
            }
        }
        self.finish(response, true);
    }

    fn finish(&self, response: isize, close_window: bool) {
        if self.completed.get() {
            return;
        }
        self.completed.set(true);
        let center = NSNotificationCenter::defaultCenter();
        for t in self.targets.borrow().iter() {
            // SAFETY: removing observers this alert registered (a no-op for button targets).
            unsafe { center.removeObserver(t) };
        }
        if close_window {
            self.alert.window().orderOut(None);
        }
        let me: *const FloatingAlert = self;
        let removed = ACTIVE.with(|a| {
            let mut a = a.borrow_mut();
            let idx = a.iter().position(|c| std::ptr::eq(Rc::as_ptr(c), me));
            idx.map(|i| a.remove(i))
        });
        (self.response_hook)(response);
        // Keep the alert (and its button targets) alive until the current event finishes.
        let slot = RefCell::new(removed);
        let _ = crate::window_controller::schedule_timer(0.0, false, move || {
            slot.borrow_mut().take();
        });
    }
}
