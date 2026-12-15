//! Core reusable AppKit views: themed view, custom-drawn indicators, icon badge, the accessible
//! action control and the modern button built on it.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use block2::StackBlock;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{define_class, msg_send, sel, AllocAnyThread, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibilityButtonRole, NSAppearanceCustomization, NSBezierPath, NSColor, NSControl,
    NSControlSize, NSCursor, NSEvent, NSEventMask, NSEventType, NSImageScaling, NSImageView,
    NSLayoutAttribute, NSLayoutConstraint, NSLayoutConstraintOrientation, NSLineCapStyle,
    NSProgressIndicator, NSProgressIndicatorStyle, NSResponder, NSStackView, NSStringDrawing,
    NSTextField, NSTrackingArea, NSTrackingAreaOptions, NSUserInterfaceLayoutOrientation, NSView,
};
use objc2_core_foundation::{CGPoint, CGSize};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSCopying, NSDictionary, NSNumber, NSObject, NSPoint, NSRect,
    NSSize, NSString,
};
use objc2_quartz_core::{kCACornerCurveContinuous, CAGradientLayer, CATransaction};

use crate::components::{hub_theme, PinExt, Weight};
use crate::layout;

/// Background style of a [`ThemedView`].
#[derive(Clone, Debug)]
pub enum Style {
    /// No background.
    None,
    /// Window background (light: a slightly blue-tinted off-white).
    WindowBackground,
    /// Solid color with separate light and dark alphas.
    Fill {
        /// Base color.
        color: Retained<NSColor>,
        /// Alpha in light mode.
        light_alpha: f64,
        /// Alpha in dark mode.
        dark_alpha: f64,
    },
    /// Card background and border, with an optional shadow color.
    Card {
        /// Card has a shadow.
        has_shadow: bool,
    },
    /// Orange-tinted warning banner.
    WarningBanner,
    /// Footer bar background.
    FooterBar,
}

impl Style {
    /// Fill with one alpha for both appearances.
    pub fn fill(color: Retained<NSColor>, alpha: f64) -> Style {
        Style::Fill {
            color,
            light_alpha: alpha,
            dark_alpha: alpha,
        }
    }
}

/// Converts an `NSColor` to a `CGColor` reference.
pub(crate) fn cg(color: &NSColor) -> Retained<objc2_core_graphics::CGColor> {
    color.CGColor()
}

/// `color` with `alpha`.
pub(crate) fn with_alpha(color: &NSColor, alpha: f64) -> Retained<NSColor> {
    color.colorWithAlphaComponent(alpha)
}

/// Runs `f` with `view`'s effective appearance as the current drawing appearance.
pub(crate) fn with_drawing_appearance(view: &NSView, f: impl Fn()) {
    let appearance = view.effectiveAppearance();
    let f = &f;
    let block = StackBlock::new(f);
    appearance.performAsCurrentDrawingAppearance(&block);
}

type AppearanceHandler = Rc<dyn Fn(&ThemedView, bool)>;

/// Instance variables of [`ThemedView`].
pub struct ThemedViewIvars {
    flipped: bool,
    pill: bool,
    style: RefCell<Style>,
    on_appearance: RefCell<Option<AppearanceHandler>>,
    on_refresh_shortcut: RefCell<Option<Rc<dyn Fn()>>>,
}

define_class!(
    // SAFETY: NSView has no subclassing requirements; ThemedView does not implement Drop.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ThemedViewIvars]
    /// Appearance-reactive view used for cards, dividers, dots, pills, flipped containers and the root view.
    pub struct ThemedView;

    impl ThemedView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            self.ivars().flipped
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            // SAFETY: `layout` takes no arguments and returns nothing.
            let _: () = unsafe { msg_send![super(self), layout] };
            if self.ivars().pill {
                if let Some(layer) = self.layer() {
                    layer.setCornerRadius(self.bounds().size.height / 2.0);
                }
            }
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            let handler = self.ivars().on_refresh_shortcut.borrow().clone();
            let flags = event.modifierFlags().0 & objc2_app_kit::NSEventModifierFlags::DeviceIndependentFlagsMask.0;
            let chars = event.charactersIgnoringModifiers().map(|s| s.to_string().to_lowercase());
            let is_refresh = flags == objc2_app_kit::NSEventModifierFlags::Command.0 && chars.as_deref() == Some("r");
            match handler {
                Some(handler) if is_refresh => {
                    handler();
                    true
                }
                _ => {
                    // SAFETY: forwards the same event to the superclass implementation.
                    let handled: bool = unsafe { msg_send![super(self), performKeyEquivalent: event] };
                    handled
                }
            }
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            // SAFETY: no arguments, no return value.
            let _: () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
            self.refresh_appearance();
        }
    }

    unsafe impl NSObjectProtocol for ThemedView {}
);

impl ThemedView {
    /// Creates a themed view.
    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        flipped: bool,
        pill: bool,
        translates_mask: bool,
        style: Style,
    ) -> Retained<ThemedView> {
        let this = Self::alloc(mtm).set_ivars(ThemedViewIvars {
            flipped,
            pill,
            style: RefCell::new(style),
            on_appearance: RefCell::new(None),
            on_refresh_shortcut: RefCell::new(None),
        });
        // SAFETY: `initWithFrame:` is NSView's designated initializer.
        let view: Retained<ThemedView> = unsafe { msg_send![super(this), initWithFrame: frame] };
        view.setWantsLayer(true);
        view.setTranslatesAutoresizingMaskIntoConstraints(translates_mask);
        view.refresh_appearance();
        view
    }

    /// Themed view with a style, using Auto Layout.
    pub fn with_style(mtm: MainThreadMarker, style: Style) -> Retained<ThemedView> {
        Self::new(mtm, NSRect::ZERO, false, false, false, style)
    }

    /// Current style.
    pub fn style(&self) -> Style {
        self.ivars().style.borrow().clone()
    }

    /// Changes the style and redraws.
    pub fn set_style(&self, style: Style) {
        *self.ivars().style.borrow_mut() = style;
        self.refresh_appearance();
    }

    /// Sets the per-appearance hook and runs it.
    pub fn set_on_appearance(&self, handler: Option<AppearanceHandler>) {
        *self.ivars().on_appearance.borrow_mut() = handler;
        self.refresh_appearance();
    }

    /// Sets the Command-R handler.
    pub fn set_on_refresh_shortcut(&self, handler: Option<Rc<dyn Fn()>>) {
        *self.ivars().on_refresh_shortcut.borrow_mut() = handler;
    }

    /// Re-applies the style for the current appearance.
    pub fn refresh_appearance(&self) {
        let style = self.ivars().style.borrow().clone();
        let hook = self.ivars().on_appearance.borrow().clone();
        if matches!(style, Style::None) && hook.is_none() {
            return;
        }
        let dark = hub_theme::is_dark(&self.effectiveAppearance());
        with_drawing_appearance(self, || {
            if let Some(layer) = self.layer() {
                match &style {
                    Style::None => {}
                    Style::WindowBackground | Style::FooterBar => {
                        let c = if dark {
                            NSColor::windowBackgroundColor()
                        } else {
                            hub_theme::light_window_bg()
                        };
                        layer.setBackgroundColor(Some(&cg(&c)));
                    }
                    Style::Fill {
                        color,
                        light_alpha,
                        dark_alpha,
                    } => {
                        let alpha = if dark { *dark_alpha } else { *light_alpha };
                        let c = if alpha < 1.0 {
                            with_alpha(color, alpha)
                        } else {
                            color.clone()
                        };
                        layer.setBackgroundColor(Some(&cg(&c)));
                    }
                    Style::Card { has_shadow } => {
                        let bg = if dark {
                            with_alpha(&NSColor::whiteColor(), 0.055)
                        } else {
                            NSColor::controlBackgroundColor()
                        };
                        layer.setBackgroundColor(Some(&cg(&bg)));
                        let border = if dark {
                            with_alpha(&NSColor::whiteColor(), 0.11)
                        } else {
                            with_alpha(&NSColor::labelColor(), 0.07)
                        };
                        layer.setBorderColor(Some(&cg(&border)));
                        if *has_shadow {
                            let shadow =
                                with_alpha(&NSColor::blackColor(), if dark { 0.28 } else { 0.04 });
                            layer.setShadowColor(Some(&cg(&shadow)));
                        }
                    }
                    Style::WarningBanner => {
                        let orange = NSColor::systemOrangeColor();
                        layer.setBackgroundColor(Some(&cg(&with_alpha(
                            &orange,
                            if dark { 0.10 } else { 0.065 },
                        ))));
                        layer.setBorderColor(Some(&cg(&with_alpha(&orange, 0.22))));
                        layer.setShadowOpacity(0.0);
                    }
                }
            }
            if let Some(hook) = &hook {
                hook(self, dark);
            }
        });
    }
}

/// What a [`CustomDrawView`] draws.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DrawContent {
    /// Three signal bars, `active` of them lit (orange when relayed, else green).
    SignalBars {
        /// Lit bars (0...3).
        active: usize,
        /// Connection goes through a relay.
        is_relayed: bool,
    },
    /// Circular progress ring, 0...1.
    ProgressRing(f64),
}

/// Instance variables of [`CustomDrawView`].
pub struct CustomDrawIvars {
    content: Cell<DrawContent>,
}

define_class!(
    // SAFETY: NSView has no subclassing requirements; no Drop.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CustomDrawIvars]
    /// Lightweight custom-drawn view for vector indicators.
    pub struct CustomDrawView;

    impl CustomDrawView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            match self.ivars().content.get() {
                DrawContent::SignalBars { active, is_relayed } => {
                    let active_color = if is_relayed { NSColor::systemOrangeColor() } else { NSColor::systemGreenColor() };
                    let inactive = with_alpha(&NSColor::labelColor(), 0.18);
                    for (idx, rect) in layout::signal_bar_rects().iter().enumerate() {
                        if idx < active { active_color.setFill() } else { inactive.setFill() }
                        let r = NSRect::new(NSPoint::new(rect.0, rect.1), NSSize::new(rect.2, rect.3));
                        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, 1.0, 1.0).fill();
                    }
                }
                DrawContent::ProgressRing(progress) => {
                    let b = self.bounds();
                    let center = NSPoint::new(b.origin.x + b.size.width / 2.0, b.origin.y + b.size.height / 2.0);
                    let radius = 6.5;
                    let track = NSBezierPath::bezierPath();
                    track.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle(center, radius, 0.0, 360.0);
                    track.setLineWidth(2.0);
                    with_alpha(&NSColor::labelColor(), 0.14).setStroke();
                    track.stroke();
                    let clamped = progress.clamp(0.04, 1.0);
                    let arc = NSBezierPath::bezierPath();
                    arc.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle_clockwise(
                        center,
                        radius,
                        90.0,
                        90.0 - clamped * 360.0,
                        true,
                    );
                    arc.setLineWidth(2.0);
                    arc.setLineCapStyle(NSLineCapStyle::Round);
                    NSColor::controlAccentColor().setStroke();
                    arc.stroke();
                }
            }
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            // SAFETY: no arguments, no return value.
            let _: () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
            self.setNeedsDisplay(true);
        }
    }

    unsafe impl NSObjectProtocol for CustomDrawView {}
);

impl CustomDrawView {
    /// Creates a fixed-size draw view.
    pub fn new(
        mtm: MainThreadMarker,
        width: f64,
        height: f64,
        content: DrawContent,
    ) -> Retained<CustomDrawView> {
        let this = Self::alloc(mtm).set_ivars(CustomDrawIvars {
            content: Cell::new(content),
        });
        // SAFETY: designated initializer of NSView.
        let view: Retained<CustomDrawView> =
            unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        view.setTranslatesAutoresizingMaskIntoConstraints(false);
        view.pin_size(Some(width), Some(height));
        view
    }

    /// Changes what is drawn.
    pub fn set_content(&self, content: DrawContent) {
        self.ivars().content.set(content);
        self.setNeedsDisplay(true);
    }
}

/// Color tone of an [`IconBadge`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Accent color.
    Accent,
    /// Secondary label color.
    Muted,
    /// Orange.
    Warning,
    /// Stronger orange background.
    WarningStrong,
    /// Green.
    Success,
}

impl Tone {
    /// Symbol tint.
    pub fn tint(self) -> Retained<NSColor> {
        match self {
            Tone::Accent => NSColor::controlAccentColor(),
            Tone::Muted => NSColor::secondaryLabelColor(),
            Tone::Warning | Tone::WarningStrong => NSColor::systemOrangeColor(),
            Tone::Success => NSColor::systemGreenColor(),
        }
    }

    /// Background alpha in light mode.
    pub fn bg_light_alpha(self) -> f64 {
        match self {
            Tone::Accent => 0.12,
            Tone::Muted => 0.10,
            Tone::Warning | Tone::Success => 0.11,
            Tone::WarningStrong => 0.14,
        }
    }

    /// Background alpha in dark mode.
    pub fn bg_dark_alpha(self) -> f64 {
        match self {
            Tone::Accent => 0.12,
            Tone::Muted => 0.10,
            Tone::Warning | Tone::Success => 0.18,
            Tone::WarningStrong => 0.22,
        }
    }
}

/// Themed rounded square with a centered SF Symbol.
#[derive(Clone)]
pub struct IconBadge {
    /// The badge view.
    pub view: Retained<ThemedView>,
    image_view: Retained<NSImageView>,
    symbol_size: f64,
    symbol_weight: Weight,
}

impl IconBadge {
    /// Creates a badge.
    pub fn new(
        mtm: MainThreadMarker,
        size: f64,
        corner_radius: f64,
        symbol: &str,
        symbol_size: f64,
        symbol_weight: Weight,
        tone: Tone,
    ) -> IconBadge {
        let view = ThemedView::with_style(mtm, Style::None);
        if let Some(layer) = view.layer() {
            layer.setCornerRadius(corner_radius);
            // SAFETY: reading an immutable QuartzCore constant.
            layer.setCornerCurve(unsafe { kCACornerCurveContinuous });
        }
        view.pin_size(Some(size), Some(size));
        let image_view = NSImageView::new(mtm);
        image_view.setTranslatesAutoresizingMaskIntoConstraints(false);
        image_view.setImageScaling(NSImageScaling::ScaleProportionallyDown);
        view.addSubview(&image_view);
        image_view.pin_center(&view);
        let badge = IconBadge {
            view,
            image_view,
            symbol_size,
            symbol_weight,
        };
        badge.configure(symbol, tone);
        badge
    }

    /// Changes symbol and tone.
    pub fn configure(&self, symbol: &str, tone: Tone) {
        self.image_view.setImage(
            hub_theme::symbol_image(symbol, self.symbol_size, self.symbol_weight).as_deref(),
        );
        self.image_view.setContentTintColor(Some(&tone.tint()));
        self.view.set_style(Style::Fill {
            color: tone.tint(),
            light_alpha: tone.bg_light_alpha(),
            dark_alpha: tone.bg_dark_alpha(),
        });
    }
}

/// Visual variant of a [`ModernButton`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    /// Accent gradient.
    Primary,
    /// Green gradient.
    Success,
    /// Neutral bordered.
    Secondary,
    /// Square neutral icon button.
    Icon,
}

struct ModernParts {
    variant: Cell<Variant>,
    compact: bool,
    is_loading: Cell<bool>,
    pressed: Cell<bool>,
    gradient: Retained<CAGradientLayer>,
    content_stack: Retained<NSStackView>,
    leading_icon: Retained<NSImageView>,
    title_label: Retained<NSTextField>,
    trailing_icon: Retained<NSImageView>,
    spinner: Retained<NSProgressIndicator>,
    min_width: RefCell<Option<Retained<NSLayoutConstraint>>>,
}

type ControlAppearance = Rc<dyn Fn(&HubActionControl, bool, bool)>;

/// Hover fill of a [`HubActionControl`]: color, alpha at rest, alpha while hovered.
pub type HoverFill = (Retained<NSColor>, f64, f64);

/// Instance variables of [`HubActionControl`].
pub struct HubActionControlIvars {
    on_click: RefCell<Option<Rc<dyn Fn()>>>,
    role: RefCell<Option<Retained<NSString>>>,
    label: RefCell<Option<String>>,
    value: Cell<Option<i64>>,
    focus_ring_corner_radius: Cell<f64>,
    is_pill: Cell<bool>,
    pointing_hand_cursor: Cell<bool>,
    tracks_hover: Cell<bool>,
    hover_fill: RefCell<Option<HoverFill>>,
    hover_label: RefCell<Option<Weak<NSTextField>>>,
    on_appearance: RefCell<Option<ControlAppearance>>,
    is_hovering: Cell<bool>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    modern: OnceCell<ModernParts>,
}

define_class!(
    // SAFETY: NSControl has no subclassing requirements; no Drop.
    #[unsafe(super(NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = HubActionControlIvars]
    /// Accessible, keyboard-focusable control used for every custom clickable control of the hub.
    pub struct HubActionControl;

    impl HubActionControl {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            self.isEnabled()
        }

        #[unsafe(method(canBecomeKeyView))]
        fn can_become_key_view(&self) -> bool {
            self.isEnabled() && !self.isHiddenOrHasHiddenAncestor()
        }

        #[unsafe(method(focusRingMaskBounds))]
        fn focus_ring_mask_bounds(&self) -> NSRect {
            self.bounds()
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            // SAFETY: no arguments, no return value.
            let _: () = unsafe { msg_send![super(self), layout] };
            if self.ivars().is_pill.get() {
                let radius = self.bounds().size.height / 2.0;
                if let Some(layer) = self.layer() {
                    layer.setCornerRadius(radius);
                }
                self.ivars().focus_ring_corner_radius.set(radius);
            }
            if let Some(parts) = self.ivars().modern.get() {
                CATransaction::begin();
                CATransaction::setDisableActions(true);
                parts.gradient.setFrame(self.bounds());
                CATransaction::commit();
            }
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            if self.ivars().pointing_hand_cursor.get() {
                self.addCursorRect_cursor(self.bounds(), &NSCursor::pointingHandCursor());
            }
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            // SAFETY: no arguments, no return value.
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            if !self.ivars().tracks_hover.get() {
                return;
            }
            if let Some(old) = self.ivars().tracking_area.borrow_mut().take() {
                self.removeTrackingArea(&old);
            }
            let options = NSTrackingAreaOptions::MouseEnteredAndExited
                | NSTrackingAreaOptions::ActiveInKeyWindow
                | NSTrackingAreaOptions::InVisibleRect;
            // SAFETY: the owner is this view, which outlives its own tracking areas.
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    self.bounds(),
                    options,
                    Some(self),
                    None,
                )
            };
            self.addTrackingArea(&area);
            *self.ivars().tracking_area.borrow_mut() = Some(area);
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            if !self.ivars().tracks_hover.get() {
                return;
            }
            if !self.ivars().is_hovering.get() {
                self.ivars().is_hovering.set(true);
                self.refresh_appearance();
            }
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            if !self.ivars().tracks_hover.get() {
                return;
            }
            if self.ivars().is_hovering.get() {
                self.ivars().is_hovering.set(false);
                self.refresh_appearance();
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {
            if !self.isEnabled() {
                return;
            }
            if self.ivars().modern.get().is_none() {
                self.perform_primary_action();
                return;
            }
            self.set_pressed(true);
            let Some(window) = self.window() else { return };
            let mask = NSEventMask::LeftMouseDragged | NSEventMask::LeftMouseUp;
            while let Some(next) = window.nextEventMatchingMask(mask) {
                let p = self.convertPoint_fromView(next.locationInWindow(), None);
                let inside = layout::rect_contains(self.bounds(), p);
                if next.r#type() == NSEventType::LeftMouseUp {
                    self.set_pressed(false);
                    if inside && self.isEnabled() {
                        self.perform_primary_action();
                    }
                    break;
                } else {
                    self.set_pressed(inside);
                }
            }
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            // SAFETY: no arguments, no return value.
            let _: () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
            self.refresh_appearance();
        }

        #[unsafe(method(drawFocusRingMask))]
        fn draw_focus_ring_mask(&self) {
            let r = self.ivars().focus_ring_corner_radius.get();
            let radius = if r > 0.0 { r } else { self.bounds().size.height / 2.0 };
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(self.bounds(), radius, radius).fill();
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if self.isEnabled() {
                if let Some(chars) = event.charactersIgnoringModifiers() {
                    let chars = chars.to_string();
                    if chars == " " || chars == "\r" || chars == "\u{3}" {
                        self.perform_primary_action();
                        return;
                    }
                }
            }
            // SAFETY: forwards the same event to the superclass.
            let _: () = unsafe { msg_send![super(self), keyDown: event] };
        }

        #[unsafe(method(setEnabled:))]
        fn set_enabled_override(&self, enabled: bool) {
            // SAFETY: forwards the flag to the superclass setter.
            let _: () = unsafe { msg_send![super(self), setEnabled: enabled] };
            if self.ivars().modern.get().is_some() {
                self.update_visuals();
            }
        }

        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            true
        }

        #[unsafe(method_id(accessibilityRole))]
        fn accessibility_role(&self) -> Option<Retained<NSString>> {
            self.ivars().role.borrow().clone()
        }

        #[unsafe(method_id(accessibilityLabel))]
        fn accessibility_label(&self) -> Option<Retained<NSString>> {
            self.resolved_accessibility_label().map(|s| NSString::from_str(&s))
        }

        #[unsafe(method_id(accessibilityValue))]
        fn accessibility_value(&self) -> Option<Retained<AnyObject>> {
            self.ivars()
                .value
                .get()
                .map(|v| Retained::into_super(Retained::into_super(Retained::into_super(NSNumber::new_i64(v)))))
        }

        #[unsafe(method(accessibilityPerformPress))]
        fn accessibility_perform_press(&self) -> bool {
            self.press()
        }
    }

    // SAFETY: the subclass keeps NSObject's protocol semantics.
    unsafe impl NSObjectProtocol for HubActionControl {}
);

impl HubActionControl {
    fn alloc_control(
        mtm: MainThreadMarker,
        modern: Option<ModernParts>,
    ) -> Retained<HubActionControl> {
        let cell = OnceCell::new();
        if let Some(parts) = modern {
            let _ = cell.set(parts);
        }
        let this = Self::alloc(mtm).set_ivars(HubActionControlIvars {
            on_click: RefCell::new(None),
            // SAFETY: reading an immutable AppKit constant.
            role: RefCell::new(Some(unsafe { NSAccessibilityButtonRole }.copy())),
            label: RefCell::new(None),
            value: Cell::new(None),
            focus_ring_corner_radius: Cell::new(8.0),
            is_pill: Cell::new(false),
            pointing_hand_cursor: Cell::new(false),
            tracks_hover: Cell::new(false),
            hover_fill: RefCell::new(None),
            hover_label: RefCell::new(None),
            on_appearance: RefCell::new(None),
            is_hovering: Cell::new(false),
            tracking_area: RefCell::new(None),
            modern: cell,
        });
        // SAFETY: designated initializer of NSControl.
        unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] }
    }

    /// Creates a plain action control.
    pub fn new(mtm: MainThreadMarker) -> Retained<HubActionControl> {
        Self::alloc_control(mtm, None)
    }

    /// Sets the click handler.
    pub fn set_on_click(&self, handler: Option<Rc<dyn Fn()>>) {
        *self.ivars().on_click.borrow_mut() = handler;
    }

    /// Current click handler.
    pub fn on_click(&self) -> Option<Rc<dyn Fn()>> {
        self.ivars().on_click.borrow().clone()
    }

    /// Sets the accessibility role.
    pub fn set_accessibility_role(&self, role: &NSString) {
        *self.ivars().role.borrow_mut() = Some(role.copy());
    }

    /// Sets the accessibility label (falls back to the tooltip when empty).
    pub fn set_accessibility_label_text(&self, label: Option<&str>) {
        *self.ivars().label.borrow_mut() = label.map(str::to_string);
    }

    /// Custom accessibility label.
    pub fn accessibility_label_text(&self) -> Option<String> {
        self.ivars().label.borrow().clone()
    }

    /// Sets the integer accessibility value.
    pub fn set_accessibility_value_int(&self, value: Option<i64>) {
        self.ivars().value.set(value);
    }

    /// Integer accessibility value.
    pub fn accessibility_value_int(&self) -> Option<i64> {
        self.ivars().value.get()
    }

    /// Sets the focus ring corner radius.
    pub fn set_focus_ring_corner_radius(&self, r: f64) {
        self.ivars().focus_ring_corner_radius.set(r);
    }

    /// Makes the control a pill whose radius follows its height.
    pub fn set_pill(&self, pill: bool) {
        self.ivars().is_pill.set(pill);
    }

    /// Shows the pointing-hand cursor over the control.
    pub fn set_pointing_hand_cursor(&self, on: bool) {
        self.ivars().pointing_hand_cursor.set(on);
        if let Some(w) = self.window() {
            w.invalidateCursorRectsForView(self);
        }
    }

    /// Tracks mouse hover.
    pub fn set_tracks_hover(&self, on: bool) {
        self.ivars().tracks_hover.set(on);
    }

    /// Background fill depending on hover.
    pub fn set_hover_fill(&self, fill: Option<HoverFill>) {
        *self.ivars().hover_fill.borrow_mut() = fill;
        self.refresh_appearance();
    }

    /// Label whose color follows hover.
    pub fn set_hover_label(&self, label: Option<&NSTextField>) {
        *self.ivars().hover_label.borrow_mut() = label.map(Weak::new);
    }

    /// Sets the per-appearance hook and runs it.
    pub fn set_on_appearance(&self, handler: Option<ControlAppearance>) {
        *self.ivars().on_appearance.borrow_mut() = handler;
        self.refresh_appearance();
    }

    /// Mouse is over the control.
    pub fn is_hovering(&self) -> bool {
        self.ivars().is_hovering.get()
    }

    /// The custom label, else the tooltip.
    fn resolved_accessibility_label(&self) -> Option<String> {
        if let Some(parts) = self.ivars().modern.get() {
            if let Some(label) = self.ivars().label.borrow().clone() {
                if !label.is_empty() {
                    return Some(label);
                }
            }
            let title = parts.title_label.stringValue().to_string();
            if !title.is_empty() {
                return Some(title);
            }
        }
        if let Some(label) = self.ivars().label.borrow().clone() {
            if !label.is_empty() {
                return Some(label);
            }
        }
        if let Some(tip) = self.toolTip() {
            let tip = tip.to_string();
            if !tip.is_empty() {
                return Some(tip);
            }
        }
        None
    }

    /// Accessibility press: runs the action when enabled.
    pub fn press(&self) -> bool {
        if !self.isEnabled() {
            return false;
        }
        self.perform_primary_action();
        true
    }

    /// Runs the click handler when enabled.
    pub fn perform_primary_action(&self) {
        if !self.isEnabled() {
            return;
        }
        let handler = self.ivars().on_click.borrow().clone();
        if let Some(handler) = handler {
            handler();
        }
    }

    /// Re-applies hover and appearance styling.
    pub fn refresh_appearance(&self) {
        if self.ivars().modern.get().is_some() {
            if !self.is_hovering() {
                self.set_pressed(false);
            }
            self.update_visuals();
            return;
        }
        let hovering = self.is_hovering();
        if let Some(label) = self
            .ivars()
            .hover_label
            .borrow()
            .as_ref()
            .and_then(|w| w.load())
        {
            label.setTextColor(Some(&*if hovering {
                NSColor::labelColor()
            } else {
                NSColor::secondaryLabelColor()
            }));
        }
        let fill = self.ivars().hover_fill.borrow().clone();
        let hook = self.ivars().on_appearance.borrow().clone();
        if fill.is_none() && hook.is_none() {
            return;
        }
        let dark = hub_theme::is_dark(&self.effectiveAppearance());
        with_drawing_appearance(self, || {
            if let Some((color, rest, hover)) = &fill {
                let alpha = if hovering { *hover } else { *rest };
                let c = if alpha > 0.0 {
                    with_alpha(color, alpha)
                } else {
                    NSColor::clearColor()
                };
                if let Some(layer) = self.layer() {
                    layer.setBackgroundColor(Some(&cg(&c)));
                }
            }
            if let Some(hook) = &hook {
                hook(self, dark, hovering);
            }
        });
    }

    fn set_pressed(&self, pressed: bool) {
        if let Some(parts) = self.ivars().modern.get() {
            if parts.pressed.get() != pressed {
                parts.pressed.set(pressed);
                self.update_visuals();
            }
        }
    }

    fn update_visuals(&self) {
        let Some(parts) = self.ivars().modern.get() else {
            return;
        };
        let dark = hub_theme::is_dark(&self.effectiveAppearance());
        let variant = parts.variant.get();
        let tinted = variant == Variant::Primary || variant == Variant::Success;
        let hovering = self.is_hovering();
        let pressed = parts.pressed.get();
        let enabled = self.isEnabled();
        with_drawing_appearance(self, || {
            let Some(layer) = self.layer() else { return };
            CATransaction::begin();
            CATransaction::setDisableActions(true);

            let fg = if tinted {
                NSColor::whiteColor()
            } else {
                NSColor::labelColor()
            };
            parts.title_label.setTextColor(Some(&fg));
            parts.leading_icon.setContentTintColor(Some(&fg));
            parts.trailing_icon.setContentTintColor(Some(&fg));

            if !enabled && tinted {
                let muted = if dark {
                    with_alpha(&NSColor::whiteColor(), 0.28)
                } else {
                    with_alpha(&NSColor::labelColor(), 0.22)
                };
                parts.gradient.setHidden(true);
                layer.setBackgroundColor(Some(&cg(&muted)));
                layer.setBorderColor(Some(&cg(&with_alpha(&NSColor::whiteColor(), 0.14))));
                layer.setShadowOpacity(0.0);
                self.setAlphaValue(1.0);
            } else if tinted {
                let tint = if variant == Variant::Success {
                    hub_theme::success_green()
                } else {
                    NSColor::controlAccentColor()
                };
                let (top, bottom) = layout::modern_gradient_alphas(pressed, hovering);
                parts.gradient.setHidden(false);
                let colors = [cg(&with_alpha(&tint, top)), cg(&with_alpha(&tint, bottom))];
                let objs: Vec<&AnyObject> = colors
                    .iter()
                    // SAFETY: CGColor is a CF type that is toll-free bridged to an Objective-C object.
                    .map(|c| unsafe { &*(Retained::as_ptr(c) as *const AnyObject) })
                    .collect();
                let array = NSArray::from_slice(&objs);
                // SAFETY: CAGradientLayer.colors expects an array of CGColorRef.
                unsafe { parts.gradient.setColors(Some(&array)) };
                layer.setBackgroundColor(Some(&cg(&NSColor::clearColor())));
                layer.setBorderColor(Some(&cg(&with_alpha(&NSColor::whiteColor(), 0.18))));
                layer.setShadowColor(Some(&cg(&with_alpha(
                    &tint,
                    if hovering { 0.28 } else { 0.18 },
                ))));
                layer.setShadowRadius(if parts.compact { 4.0 } else { 6.0 });
                layer.setShadowOffset(CGSize::new(0.0, -1.0));
                layer.setShadowOpacity(1.0);
                self.setAlphaValue(1.0);
            } else {
                parts.gradient.setHidden(true);
                if dark {
                    let a = if pressed {
                        0.14
                    } else if hovering {
                        0.11
                    } else {
                        0.08
                    };
                    layer.setBackgroundColor(Some(&cg(&with_alpha(&NSColor::whiteColor(), a))));
                    layer.setBorderColor(Some(&cg(&with_alpha(
                        &NSColor::whiteColor(),
                        if hovering { 0.22 } else { 0.14 },
                    ))));
                } else {
                    let base = NSColor::controlBackgroundColor();
                    let overlay = if pressed {
                        0.09
                    } else if hovering {
                        0.05
                    } else {
                        0.0
                    };
                    let blended = if overlay > 0.0 {
                        base.blendedColorWithFraction_ofColor(overlay, &NSColor::labelColor())
                            .unwrap_or(base.clone())
                    } else {
                        base.clone()
                    };
                    layer.setBackgroundColor(Some(&cg(&blended)));
                    layer.setBorderColor(Some(&cg(&with_alpha(
                        &NSColor::labelColor(),
                        if hovering { 0.16 } else { 0.10 },
                    ))));
                }
                layer.setShadowColor(Some(&cg(&with_alpha(&NSColor::blackColor(), 0.04))));
                layer.setShadowRadius(2.0);
                layer.setShadowOffset(CGSize::new(0.0, -1.0));
                layer.setShadowOpacity(1.0);
                self.setAlphaValue(if enabled { 1.0 } else { 0.45 });
            }
            CATransaction::commit();
        });
    }
}

/// Rounded push button with gradient, icons and a loading spinner.
#[derive(Clone)]
pub struct ModernButton {
    /// The control.
    pub control: Retained<HubActionControl>,
}

impl ModernButton {
    /// Creates a button.
    pub fn new(
        mtm: MainThreadMarker,
        variant: Variant,
        compact: bool,
        min_width: Option<f64>,
        title: &str,
        leading_symbol: Option<&str>,
        trailing_symbol: Option<&str>,
    ) -> ModernButton {
        let title_label = hub_theme::make_label(
            mtm,
            title,
            if compact { 12.5 } else { 13.0 },
            Weight::Semibold,
            false,
            &NSColor::whiteColor(),
            true,
        );
        let content_stack = NSStackView::new(mtm);
        let parts = ModernParts {
            variant: Cell::new(variant),
            compact,
            is_loading: Cell::new(false),
            pressed: Cell::new(false),
            gradient: CAGradientLayer::new(),
            content_stack: content_stack.clone(),
            leading_icon: NSImageView::new(mtm),
            title_label: title_label.clone(),
            trailing_icon: NSImageView::new(mtm),
            spinner: NSProgressIndicator::new(mtm),
            min_width: RefCell::new(None),
        };
        let control = HubActionControl::alloc_control(mtm, Some(parts));
        let parts = control.ivars().modern.get().map(|p| {
            (
                p.gradient.clone(),
                p.leading_icon.clone(),
                p.trailing_icon.clone(),
                p.spinner.clone(),
            )
        });
        let Some((gradient, leading_icon, trailing_icon, spinner)) = parts else {
            return ModernButton { control };
        };
        control.ivars().tracks_hover.set(true);
        control.setWantsLayer(true);
        control.setTranslatesAutoresizingMaskIntoConstraints(false);

        let radius = if compact { 8.0 } else { 9.0 };
        control.set_focus_ring_corner_radius(radius);
        if let Some(layer) = control.layer() {
            layer.setCornerRadius(radius);
            // SAFETY: reading an immutable QuartzCore constant.
            layer.setCornerCurve(unsafe { kCACornerCurveContinuous });
            layer.setBorderWidth(1.0);
            layer.setMasksToBounds(false);
            gradient.setCornerRadius(radius);
            // SAFETY: reading an immutable QuartzCore constant.
            gradient.setCornerCurve(unsafe { kCACornerCurveContinuous });
            gradient.setStartPoint(CGPoint::new(0.5, 1.0));
            gradient.setEndPoint(CGPoint::new(0.5, 0.0));
            layer.insertSublayer_atIndex(&gradient, 0);
        }

        content_stack.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
        content_stack.setAlignment(NSLayoutAttribute::CenterY);
        content_stack.setSpacing(if trailing_symbol.is_some() { 4.0 } else { 6.0 });
        content_stack
            .setHuggingPriority_forOrientation(1000.0, NSLayoutConstraintOrientation::Horizontal);
        content_stack.setTranslatesAutoresizingMaskIntoConstraints(false);
        control.addSubview(&content_stack);

        for iv in [&leading_icon, &trailing_icon] {
            iv.setTranslatesAutoresizingMaskIntoConstraints(false);
            iv.setImageScaling(NSImageScaling::ScaleProportionallyDown);
            iv.setContentHuggingPriority_forOrientation(
                1000.0,
                NSLayoutConstraintOrientation::Horizontal,
            );
        }
        content_stack.addArrangedSubview(&leading_icon);
        content_stack.addArrangedSubview(&title_label);
        content_stack.addArrangedSubview(&trailing_icon);

        spinner.setStyle(NSProgressIndicatorStyle::Spinning);
        spinner.setControlSize(NSControlSize::Mini);
        spinner.setTranslatesAutoresizingMaskIntoConstraints(false);
        spinner.setHidden(true);
        control.addSubview(&spinner);

        title_label.setContentHuggingPriority_forOrientation(
            1000.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        title_label.setContentCompressionResistancePriority_forOrientation(
            1000.0,
            NSLayoutConstraintOrientation::Horizontal,
        );

        let h_pad = layout::modern_h_pad(variant == Variant::Icon, compact);
        let height = if compact { 28.0 } else { 34.0 };
        let hug_leading = content_stack
            .leadingAnchor()
            .constraintEqualToAnchor_constant(&control.leadingAnchor(), h_pad);
        hug_leading.setPriority(999.0);
        let hug_trailing = content_stack
            .trailingAnchor()
            .constraintEqualToAnchor_constant(&control.trailingAnchor(), -h_pad);
        hug_trailing.setPriority(999.0);
        let mut constraints = vec![
            control.heightAnchor().constraintEqualToConstant(height),
            content_stack
                .centerXAnchor()
                .constraintEqualToAnchor(&control.centerXAnchor()),
            content_stack
                .centerYAnchor()
                .constraintEqualToAnchor(&control.centerYAnchor()),
            content_stack
                .leadingAnchor()
                .constraintGreaterThanOrEqualToAnchor_constant(&control.leadingAnchor(), h_pad),
            content_stack
                .trailingAnchor()
                .constraintLessThanOrEqualToAnchor_constant(&control.trailingAnchor(), -h_pad),
            hug_leading,
            hug_trailing,
            spinner
                .centerXAnchor()
                .constraintEqualToAnchor(&control.centerXAnchor()),
            spinner
                .centerYAnchor()
                .constraintEqualToAnchor(&control.centerYAnchor()),
        ];
        let mw = min_width.or(if variant == Variant::Icon {
            Some(36.0)
        } else {
            None
        });
        if let Some(mw) = mw {
            let c = control
                .widthAnchor()
                .constraintGreaterThanOrEqualToConstant(mw);
            if let Some(parts) = control.ivars().modern.get() {
                *parts.min_width.borrow_mut() = Some(c.clone());
            }
            constraints.push(c);
        }
        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&constraints));

        control.setContentHuggingPriority_forOrientation(
            1000.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        control.setContentCompressionResistancePriority_forOrientation(
            1000.0,
            NSLayoutConstraintOrientation::Horizontal,
        );

        let button = ModernButton { control };
        button.configure(title, leading_symbol, trailing_symbol);
        button.control.update_visuals();
        button
    }

    fn parts(&self) -> Option<&ModernParts> {
        self.control.ivars().modern.get()
    }

    /// Sets the click handler.
    pub fn set_on_click(&self, handler: Option<Rc<dyn Fn()>>) {
        self.control.set_on_click(handler);
    }

    /// Current variant.
    pub fn variant(&self) -> Variant {
        self.parts()
            .map(|p| p.variant.get())
            .unwrap_or(Variant::Secondary)
    }

    /// Changes the variant and redraws when it differs.
    pub fn set_variant(&self, variant: Variant) {
        if let Some(p) = self.parts() {
            if p.variant.get() != variant {
                p.variant.set(variant);
                self.control.update_visuals();
            }
        }
    }

    /// Loading state shows a spinner instead of the content.
    pub fn set_loading(&self, loading: bool) {
        let Some(p) = self.parts() else { return };
        if p.is_loading.get() == loading {
            return;
        }
        p.is_loading.set(loading);
        p.content_stack.setHidden(loading);
        p.spinner.setHidden(!loading);
        if loading {
            // SAFETY: no sender argument is required.
            unsafe { p.spinner.startAnimation(None) };
        } else {
            // SAFETY: no sender argument is required.
            unsafe { p.spinner.stopAnimation(None) };
        }
        self.control.update_visuals();
    }

    /// Loading state.
    pub fn is_loading(&self) -> bool {
        self.parts().map(|p| p.is_loading.get()).unwrap_or(false)
    }

    /// Enables or disables the button.
    pub fn set_enabled(&self, enabled: bool) {
        self.control.setEnabled(enabled);
    }

    /// Shows or hides the button.
    pub fn set_hidden(&self, hidden: bool) {
        self.control.setHidden(hidden);
    }

    /// Current title.
    pub fn title(&self) -> String {
        self.parts()
            .map(|p| p.title_label.stringValue().to_string())
            .unwrap_or_default()
    }

    /// Makes the minimum width fit the widest of `titles` (with optional icons) and returns it.
    pub fn set_stable_width(
        &self,
        titles: &[String],
        leading_symbols: &[&str],
        trailing_symbols: &[&str],
        min_width: f64,
    ) -> f64 {
        let Some(p) = self.parts() else {
            return min_width;
        };
        let size = if p.compact { 12.5 } else { 13.0 };
        let font = p
            .title_label
            .font()
            .unwrap_or_else(|| hub_theme::system_font(size, Weight::Semibold, false));
        let max_text = titles
            .iter()
            .map(|t| text_width(t, &font).ceil())
            .fold(0.0, f64::max);
        let max_leading = leading_symbols
            .iter()
            .filter_map(|s| {
                hub_theme::symbol_image(s, size, Weight::Semibold).map(|i| i.size().width)
            })
            .fold(0.0, f64::max);
        let max_trailing = trailing_symbols
            .iter()
            .filter_map(|s| hub_theme::symbol_image(s, 10.0, Weight::Bold).map(|i| i.size().width))
            .fold(0.0, f64::max);
        let h_pad = layout::modern_h_pad(p.variant.get() == Variant::Icon, p.compact);
        let target = layout::stable_width_target(
            max_text,
            max_leading,
            max_trailing,
            p.content_stack.spacing(),
            h_pad,
            min_width,
        );
        let existing = p.min_width.borrow().clone();
        match existing {
            Some(c) => c.setConstant(target),
            None => {
                let c = self
                    .control
                    .widthAnchor()
                    .constraintGreaterThanOrEqualToConstant(target);
                c.setActive(true);
                *p.min_width.borrow_mut() = Some(c);
            }
        }
        target
    }

    /// Sets title and icons.
    pub fn configure(
        &self,
        title: &str,
        leading_symbol: Option<&str>,
        trailing_symbol: Option<&str>,
    ) {
        let Some(p) = self.parts() else { return };
        p.title_label.setStringValue(&NSString::from_str(title));
        p.title_label.setHidden(title.is_empty());
        let size = if p.compact { 12.5 } else { 13.0 };
        match leading_symbol {
            Some(sym) => {
                p.leading_icon
                    .setImage(hub_theme::symbol_image(sym, size, Weight::Semibold).as_deref());
                p.leading_icon.setHidden(false);
            }
            None => p.leading_icon.setHidden(true),
        }
        match trailing_symbol {
            Some(sym) => {
                p.trailing_icon
                    .setImage(hub_theme::symbol_image(sym, 10.0, Weight::Bold).as_deref());
                p.trailing_icon.setHidden(false);
            }
            None => p.trailing_icon.setHidden(true),
        }
        self.control.update_visuals();
    }
}

/// Width of `text` drawn in `font`.
pub(crate) fn text_width(text: &str, font: &objc2_app_kit::NSFont) -> f64 {
    let s = NSString::from_str(text);
    // SAFETY: reading an immutable AppKit constant.
    let key = unsafe { objc2_app_kit::NSFontAttributeName };
    let attrs: Retained<NSDictionary<NSString, AnyObject>> =
        NSDictionary::from_slices(&[key], &[font as &AnyObject]);
    // SAFETY: the dictionary holds an NSFont under NSFontAttributeName, as the method expects.
    let size = unsafe { s.sizeWithAttributes(Some(&attrs)) };
    size.width
}

type ActionHandler = Rc<dyn Fn(Option<&AnyObject>)>;

/// Instance variables of [`ActionTarget`].
pub struct ActionTargetIvars {
    handler: RefCell<Option<ActionHandler>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ActionTargetIvars]
    /// Target-action and notification receiver that forwards to a Rust closure.
    pub struct ActionTarget;

    impl ActionTarget {
        #[unsafe(method(invoke:))]
        fn invoke(&self, sender: Option<&AnyObject>) {
            let handler = self.ivars().handler.borrow().clone();
            if let Some(handler) = handler {
                handler(sender);
            }
        }
    }

    // SAFETY: the subclass keeps NSObject's protocol semantics.
    unsafe impl NSObjectProtocol for ActionTarget {}
);

impl ActionTarget {
    /// Creates a target calling `f` with the sender.
    pub fn new(
        mtm: MainThreadMarker,
        f: impl Fn(Option<&AnyObject>) + 'static,
    ) -> Retained<ActionTarget> {
        let this = Self::alloc(mtm).set_ivars(ActionTargetIvars {
            handler: RefCell::new(Some(Rc::new(f))),
        });
        // SAFETY: NSObject's init.
        unsafe { msg_send![super(this), init] }
    }

    /// Selector to use as the action.
    pub fn action() -> objc2::runtime::Sel {
        sel!(invoke:)
    }

    /// Drops the closure.
    pub fn clear(&self) {
        *self.ivars().handler.borrow_mut() = None;
    }

    /// Wires `control` to this target.
    pub fn attach(&self, control: &NSControl) {
        // SAFETY: the target is retained by the caller for as long as the control may fire.
        unsafe {
            control.setTarget(Some(self));
            control.setAction(Some(Self::action()));
        }
    }
}
