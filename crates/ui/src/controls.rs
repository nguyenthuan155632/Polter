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

use crate::components::{skin, Anchoring, Weight};
use crate::layout;
use crate::palette;

/// Background style of a [`PaintedView`].
#[derive(Clone, Debug)]
pub enum Style {
    /// No background.
    None,
    /// Window background.
    WindowBackground,
    /// Solid color with separate light and dark alphas.
    Fill {
        /// Base color.
        color: Retained<NSColor>,
        /// Alpha in light mode.
        day_alpha: f64,
        /// Alpha in dark mode.
        night_alpha: f64,
    },
    /// Card background and border, with an optional shadow color.
    Card {
        /// Card has a shadow.
        casts_shadow: bool,
    },
    /// Amber-tinted warning banner.
    WarningBanner,
    /// Background of the header and footer bands.
    FooterBar,
}

impl Style {
    /// Fill with one alpha for both appearances.
    pub fn fill(color: Retained<NSColor>, alpha: f64) -> Style {
        Style::Fill {
            color,
            day_alpha: alpha,
            night_alpha: alpha,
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

type AppearanceHandler = Rc<dyn Fn(&PaintedView, bool)>;

/// Instance variables of [`PaintedView`].
pub struct ThemedViewIvars {
    flipped: bool,
    pill: bool,
    style: RefCell<Style>,
    restyle_hook: RefCell<Option<AppearanceHandler>>,
    reload_shortcut: RefCell<Option<Rc<dyn Fn()>>>,
}

define_class!(
    // SAFETY: NSView has no subclassing requirements; PaintedView does not implement Drop.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ThemedViewIvars]
    /// Appearance-reactive view used for cards, dividers, dots, pills, flipped containers and the root view.
    pub struct PaintedView;

    impl PaintedView {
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
            let handler = self.ivars().reload_shortcut.borrow().clone();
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
            self.apply_skin();
        }
    }

    unsafe impl NSObjectProtocol for PaintedView {}
);

impl PaintedView {
    /// Creates a themed view.
    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        flipped: bool,
        pill: bool,
        uses_autoresizing: bool,
        style: Style,
    ) -> Retained<PaintedView> {
        let this = Self::alloc(mtm).set_ivars(ThemedViewIvars {
            flipped,
            pill,
            style: RefCell::new(style),
            restyle_hook: RefCell::new(None),
            reload_shortcut: RefCell::new(None),
        });
        // SAFETY: `initWithFrame:` is NSView's designated initializer.
        let view: Retained<PaintedView> = unsafe { msg_send![super(this), initWithFrame: frame] };
        view.setWantsLayer(true);
        view.setTranslatesAutoresizingMaskIntoConstraints(uses_autoresizing);
        view.apply_skin();
        view
    }

    /// Themed view with a style, using Auto Layout.
    pub fn with_style(mtm: MainThreadMarker, style: Style) -> Retained<PaintedView> {
        Self::new(mtm, NSRect::ZERO, false, false, false, style)
    }

    /// Current style.
    pub fn style(&self) -> Style {
        self.ivars().style.borrow().clone()
    }

    /// Changes the style and redraws.
    pub fn set_style(&self, style: Style) {
        *self.ivars().style.borrow_mut() = style;
        self.apply_skin();
    }

    /// Sets the per-appearance hook and runs it.
    pub fn set_restyle_hook(&self, handler: Option<AppearanceHandler>) {
        *self.ivars().restyle_hook.borrow_mut() = handler;
        self.apply_skin();
    }

    /// Sets the Command-R handler.
    pub fn set_reload_shortcut(&self, handler: Option<Rc<dyn Fn()>>) {
        *self.ivars().reload_shortcut.borrow_mut() = handler;
    }

    /// Re-applies the style for the current appearance.
    pub fn apply_skin(&self) {
        let style = self.ivars().style.borrow().clone();
        let hook = self.ivars().restyle_hook.borrow().clone();
        if matches!(style, Style::None) && hook.is_none() {
            return;
        }
        let dark = skin::uses_dark(&self.effectiveAppearance());
        with_drawing_appearance(self, || {
            if let Some(layer) = self.layer() {
                match &style {
                    Style::None => {}
                    Style::WindowBackground => {
                        layer.setBackgroundColor(Some(&cg(&palette::window())));
                    }
                    Style::FooterBar => {
                        layer.setBackgroundColor(Some(&cg(&palette::band())));
                    }
                    Style::Fill {
                        color,
                        day_alpha,
                        night_alpha,
                    } => {
                        let alpha = if dark { *night_alpha } else { *day_alpha };
                        let c = if alpha < 1.0 {
                            with_alpha(color, alpha)
                        } else {
                            color.clone()
                        };
                        layer.setBackgroundColor(Some(&cg(&c)));
                    }
                    Style::Card { casts_shadow } => {
                        layer.setBackgroundColor(Some(&cg(&palette::card())));
                        layer.setBorderColor(Some(&cg(&palette::hairline())));
                        if *casts_shadow {
                            let shadow = if dark {
                                with_alpha(&NSColor::blackColor(), 0.32)
                            } else {
                                with_alpha(&palette::accent(), 0.10)
                            };
                            layer.setShadowColor(Some(&cg(&shadow)));
                        }
                    }
                    Style::WarningBanner => {
                        let amber = palette::amber();
                        layer.setBackgroundColor(Some(&cg(&with_alpha(
                            &amber,
                            if dark { 0.09 } else { 0.08 },
                        ))));
                        layer.setBorderColor(Some(&cg(&with_alpha(&amber, 0.30))));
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

/// What a [`CanvasView`] draws.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DrawContent {
    /// Three signal bars, `active` of them lit (amber when relayed, else mint).
    SignalBars {
        /// Lit bars (0...3).
        active: usize,
        /// Connection goes through a relay.
        via_derp: bool,
    },
    /// Circular progress ring, 0...1.
    ProgressRing(f64),
}

/// Instance variables of [`CanvasView`].
pub struct CustomDrawIvars {
    content: Cell<DrawContent>,
}

define_class!(
    // SAFETY: NSView has no subclassing requirements; no Drop.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CustomDrawIvars]
    /// Lightweight custom-drawn view for vector indicators.
    pub struct CanvasView;

    impl CanvasView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            match self.ivars().content.get() {
                DrawContent::SignalBars { active, via_derp } => {
                    let lit_color = if via_derp { palette::amber() } else { palette::mint() };
                    let inactive = palette::hairline();
                    for (idx, rect) in layout::signal_bar_rects().iter().enumerate() {
                        if idx < active { lit_color.setFill() } else { inactive.setFill() }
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
                    palette::hairline().setStroke();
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
                    palette::accent().setStroke();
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

    unsafe impl NSObjectProtocol for CanvasView {}
);

impl CanvasView {
    /// Creates a fixed-size draw view.
    pub fn new(
        mtm: MainThreadMarker,
        width: f64,
        height: f64,
        content: DrawContent,
    ) -> Retained<CanvasView> {
        let this = Self::alloc(mtm).set_ivars(CustomDrawIvars {
            content: Cell::new(content),
        });
        // SAFETY: designated initializer of NSView.
        let view: Retained<CanvasView> =
            unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        view.setTranslatesAutoresizingMaskIntoConstraints(false);
        view.fix_size(Some(width), Some(height));
        view
    }

    /// Changes what is drawn.
    pub fn redraw_with(&self, content: DrawContent) {
        self.ivars().content.set(content);
        self.setNeedsDisplay(true);
    }
}

/// Color tone of an [`GlyphBadge`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Accent color.
    Accent,
    /// Secondary label color.
    Muted,
    /// Amber.
    Warning,
    /// Stronger amber background.
    WarningStrong,
    /// Mint.
    Success,
}

impl Tone {
    /// Symbol tint.
    pub fn tint(self) -> Retained<NSColor> {
        match self {
            Tone::Accent => palette::accent(),
            Tone::Muted => palette::secondary(),
            Tone::Warning | Tone::WarningStrong => palette::amber(),
            Tone::Success => palette::mint(),
        }
    }

    /// Background alpha in light mode.
    pub fn day_fill(self) -> f64 {
        match self {
            Tone::Accent => 0.12,
            Tone::Muted => 0.12,
            Tone::Warning | Tone::Success => 0.13,
            Tone::WarningStrong => 0.18,
        }
    }

    /// Background alpha in dark mode.
    pub fn night_fill(self) -> f64 {
        match self {
            Tone::Accent => 0.16,
            Tone::Muted => 0.12,
            Tone::Warning | Tone::Success => 0.16,
            Tone::WarningStrong => 0.22,
        }
    }
}

/// Themed rounded square with a centered SF Symbol.
#[derive(Clone)]
pub struct GlyphBadge {
    /// The badge view.
    pub view: Retained<PaintedView>,
    glyph_view: Retained<NSImageView>,
    glyph_size: f64,
    glyph_weight: Weight,
}

impl GlyphBadge {
    /// Creates a badge.
    pub fn new(
        mtm: MainThreadMarker,
        size: f64,
        rounding_radius: f64,
        symbol: &str,
        glyph_size: f64,
        glyph_weight: Weight,
        tone: Tone,
    ) -> GlyphBadge {
        let view = PaintedView::with_style(mtm, Style::None);
        if let Some(layer) = view.layer() {
            layer.setCornerRadius(rounding_radius);
            // SAFETY: reading an immutable QuartzCore constant.
            layer.setCornerCurve(unsafe { kCACornerCurveContinuous });
        }
        view.fix_size(Some(size), Some(size));
        let glyph_view = NSImageView::new(mtm);
        glyph_view.setTranslatesAutoresizingMaskIntoConstraints(false);
        glyph_view.setImageScaling(NSImageScaling::ScaleProportionallyDown);
        view.addSubview(&glyph_view);
        glyph_view.center_in(&view);
        let badge = GlyphBadge {
            view,
            glyph_view,
            glyph_size,
            glyph_weight,
        };
        badge.configure(symbol, tone);
        badge
    }

    /// Changes symbol and tone.
    pub fn configure(&self, symbol: &str, tone: Tone) {
        self.glyph_view
            .setImage(skin::glyph_image(symbol, self.glyph_size, self.glyph_weight).as_deref());
        self.glyph_view.setContentTintColor(Some(&tone.tint()));
        self.view.set_style(Style::Fill {
            color: tone.tint(),
            day_alpha: tone.day_fill(),
            night_alpha: tone.night_fill(),
        });
    }
}

/// Visual variant of a [`ActionButton`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    /// Accent gradient.
    Primary,
    /// Mint gradient.
    Success,
    /// Neutral bordered.
    Secondary,
    /// Round neutral icon button.
    Icon,
}

struct ModernParts {
    variant: Cell<Variant>,
    compact: bool,
    shows_spinner: Cell<bool>,
    pressed: Cell<bool>,
    gradient: Retained<CAGradientLayer>,
    inner_stack: Retained<NSStackView>,
    leading_icon: Retained<NSImageView>,
    title_text: Retained<NSTextField>,
    trailing_icon: Retained<NSImageView>,
    spinner: Retained<NSProgressIndicator>,
    width_floor: RefCell<Option<Retained<NSLayoutConstraint>>>,
}

type ControlAppearance = Rc<dyn Fn(&TapControl, bool, bool)>;

/// Hover fill of a [`TapControl`]: color, alpha at rest, alpha while hovered.
pub type HoverWash = (Retained<NSColor>, f64, f64);

/// Instance variables of [`TapControl`].
pub struct TapControlIvars {
    click_action: RefCell<Option<Rc<dyn Fn()>>>,
    role: RefCell<Option<Retained<NSString>>>,
    label: RefCell<Option<String>>,
    value: Cell<Option<i64>>,
    ring_rounding: Cell<f64>,
    pill_shape: Cell<bool>,
    hand_cursor: Cell<bool>,
    hover_tracking: Cell<bool>,
    hover_wash: RefCell<Option<HoverWash>>,
    hover_text: RefCell<Option<Weak<NSTextField>>>,
    restyle_hook: RefCell<Option<ControlAppearance>>,
    pointer_inside: Cell<bool>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    modern: OnceCell<ModernParts>,
}

define_class!(
    // SAFETY: NSControl has no subclassing requirements; no Drop.
    #[unsafe(super(NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = TapControlIvars]
    /// Accessible, keyboard-focusable control used for every custom clickable control of the hub.
    pub struct TapControl;

    impl TapControl {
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
            if self.ivars().pill_shape.get() {
                let radius = self.bounds().size.height / 2.0;
                if let Some(layer) = self.layer() {
                    layer.setCornerRadius(radius);
                }
                self.ivars().ring_rounding.set(radius);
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
            if self.ivars().hand_cursor.get() {
                self.addCursorRect_cursor(self.bounds(), &NSCursor::pointingHandCursor());
            }
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            // SAFETY: no arguments, no return value.
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            if !self.ivars().hover_tracking.get() {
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
            if !self.ivars().hover_tracking.get() {
                return;
            }
            if !self.ivars().pointer_inside.get() {
                self.ivars().pointer_inside.set(true);
                self.apply_skin();
            }
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            if !self.ivars().hover_tracking.get() {
                return;
            }
            if self.ivars().pointer_inside.get() {
                self.ivars().pointer_inside.set(false);
                self.apply_skin();
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {
            if !self.isEnabled() {
                return;
            }
            if self.ivars().modern.get().is_none() {
                self.fire_click();
                return;
            }
            self.set_pressed(true);
            let Some(window) = self.window() else { return };
            let mask = NSEventMask::LeftMouseDragged | NSEventMask::LeftMouseUp;
            while let Some(next) = window.nextEventMatchingMask(mask) {
                let p = self.convertPoint_fromView(next.locationInWindow(), None);
                let inside = layout::rect_holds(self.bounds(), p);
                if next.r#type() == NSEventType::LeftMouseUp {
                    self.set_pressed(false);
                    if inside && self.isEnabled() {
                        self.fire_click();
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
            self.apply_skin();
        }

        #[unsafe(method(drawFocusRingMask))]
        fn draw_focus_ring_mask(&self) {
            let r = self.ivars().ring_rounding.get();
            let radius = if r > 0.0 { r } else { self.bounds().size.height / 2.0 };
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(self.bounds(), radius, radius).fill();
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if self.isEnabled() {
                if let Some(chars) = event.charactersIgnoringModifiers() {
                    let chars = chars.to_string();
                    if chars == " " || chars == "\r" || chars == "\u{3}" {
                        self.fire_click();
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
                self.apply_look();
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
    unsafe impl NSObjectProtocol for TapControl {}
);

impl TapControl {
    fn alloc_control(mtm: MainThreadMarker, modern: Option<ModernParts>) -> Retained<TapControl> {
        let cell = OnceCell::new();
        if let Some(parts) = modern {
            let _ = cell.set(parts);
        }
        let this = Self::alloc(mtm).set_ivars(TapControlIvars {
            click_action: RefCell::new(None),
            // SAFETY: reading an immutable AppKit constant.
            role: RefCell::new(Some(unsafe { NSAccessibilityButtonRole }.copy())),
            label: RefCell::new(None),
            value: Cell::new(None),
            ring_rounding: Cell::new(8.0),
            pill_shape: Cell::new(false),
            hand_cursor: Cell::new(false),
            hover_tracking: Cell::new(false),
            hover_wash: RefCell::new(None),
            hover_text: RefCell::new(None),
            restyle_hook: RefCell::new(None),
            pointer_inside: Cell::new(false),
            tracking_area: RefCell::new(None),
            modern: cell,
        });
        // SAFETY: designated initializer of NSControl.
        unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] }
    }

    /// Creates a plain action control.
    pub fn new(mtm: MainThreadMarker) -> Retained<TapControl> {
        Self::alloc_control(mtm, None)
    }

    /// Sets the click handler.
    pub fn set_click_action(&self, handler: Option<Rc<dyn Fn()>>) {
        *self.ivars().click_action.borrow_mut() = handler;
    }

    /// Current click handler.
    pub fn click_action(&self) -> Option<Rc<dyn Fn()>> {
        self.ivars().click_action.borrow().clone()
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
    pub fn set_ring_rounding(&self, r: f64) {
        self.ivars().ring_rounding.set(r);
    }

    /// Makes the control a pill whose radius follows its height.
    pub fn set_pill_shape(&self, pill: bool) {
        self.ivars().pill_shape.set(pill);
    }

    /// Shows the pointing-hand cursor over the control.
    pub fn set_hand_cursor(&self, on: bool) {
        self.ivars().hand_cursor.set(on);
        if let Some(w) = self.window() {
            w.invalidateCursorRectsForView(self);
        }
    }

    /// Tracks mouse hover.
    pub fn set_tracks_hover(&self, on: bool) {
        self.ivars().hover_tracking.set(on);
    }

    /// Background fill depending on hover.
    pub fn set_hover_fill(&self, fill: Option<HoverWash>) {
        *self.ivars().hover_wash.borrow_mut() = fill;
        self.apply_skin();
    }

    /// Label whose color follows hover.
    pub fn set_hover_label(&self, label: Option<&NSTextField>) {
        *self.ivars().hover_text.borrow_mut() = label.map(Weak::new);
    }

    /// Sets the per-appearance hook and runs it.
    pub fn set_restyle_hook(&self, handler: Option<ControlAppearance>) {
        *self.ivars().restyle_hook.borrow_mut() = handler;
        self.apply_skin();
    }

    /// Mouse is over the control.
    pub fn pointer_inside(&self) -> bool {
        self.ivars().pointer_inside.get()
    }

    /// The custom label, else the tooltip.
    fn resolved_accessibility_label(&self) -> Option<String> {
        if let Some(parts) = self.ivars().modern.get() {
            if let Some(label) = self.ivars().label.borrow().clone() {
                if !label.is_empty() {
                    return Some(label);
                }
            }
            let title = parts.title_text.stringValue().to_string();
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
        self.fire_click();
        true
    }

    /// Runs the click handler when enabled.
    pub fn fire_click(&self) {
        if !self.isEnabled() {
            return;
        }
        let handler = self.ivars().click_action.borrow().clone();
        if let Some(handler) = handler {
            handler();
        }
    }

    /// Re-applies hover and appearance styling.
    pub fn apply_skin(&self) {
        if self.ivars().modern.get().is_some() {
            if !self.pointer_inside() {
                self.set_pressed(false);
            }
            self.apply_look();
            return;
        }
        let hovering = self.pointer_inside();
        if let Some(label) = self
            .ivars()
            .hover_text
            .borrow()
            .as_ref()
            .and_then(|w| w.load())
        {
            label.setTextColor(Some(&*if hovering {
                palette::text()
            } else {
                palette::secondary()
            }));
        }
        let fill = self.ivars().hover_wash.borrow().clone();
        let hook = self.ivars().restyle_hook.borrow().clone();
        if fill.is_none() && hook.is_none() {
            return;
        }
        let dark = skin::uses_dark(&self.effectiveAppearance());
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
                self.apply_look();
            }
        }
    }

    fn apply_look(&self) {
        let Some(parts) = self.ivars().modern.get() else {
            return;
        };
        let dark = skin::uses_dark(&self.effectiveAppearance());
        let variant = parts.variant.get();
        let tinted = variant == Variant::Primary || variant == Variant::Success;
        let hovering = self.pointer_inside();
        let pressed = parts.pressed.get();
        let enabled = self.isEnabled();
        with_drawing_appearance(self, || {
            let Some(layer) = self.layer() else { return };
            CATransaction::begin();
            CATransaction::setDisableActions(true);

            let fg = if !tinted {
                palette::text()
            } else if enabled {
                palette::on_accent()
            } else {
                palette::secondary()
            };
            parts.title_text.setTextColor(Some(&fg));
            parts.leading_icon.setContentTintColor(Some(&fg));
            parts.trailing_icon.setContentTintColor(Some(&fg));

            if !enabled && tinted {
                parts.gradient.setHidden(true);
                layer.setBackgroundColor(Some(&cg(&palette::raised())));
                layer.setBorderColor(Some(&cg(&palette::hairline())));
                layer.setShadowOpacity(0.0);
                self.setAlphaValue(1.0);
            } else if tinted {
                let tint = if variant == Variant::Success {
                    palette::mint()
                } else {
                    palette::accent()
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
                layer.setBorderColor(Some(&cg(&NSColor::clearColor())));
                layer.setShadowColor(Some(&cg(&with_alpha(
                    &tint,
                    match (dark, hovering) {
                        (true, true) => 0.42,
                        (true, false) => 0.28,
                        (false, true) => 0.34,
                        (false, false) => 0.22,
                    },
                ))));
                layer.setShadowRadius(if parts.compact { 5.0 } else { 8.0 });
                layer.setShadowOffset(CGSize::new(0.0, -1.0));
                layer.setShadowOpacity(1.0);
                self.setAlphaValue(1.0);
            } else {
                parts.gradient.setHidden(true);
                let bg = if pressed {
                    palette::raised_pressed()
                } else if hovering {
                    palette::raised_hover()
                } else {
                    palette::raised()
                };
                layer.setBackgroundColor(Some(&cg(&bg)));
                layer.setBorderColor(Some(&cg(&palette::hairline())));
                layer.setShadowOpacity(0.0);
                self.setAlphaValue(if enabled { 1.0 } else { 0.45 });
            }
            CATransaction::commit();
        });
    }
}

/// Pill-shaped push button with gradient, icons and a loading spinner.
#[derive(Clone)]
pub struct ActionButton {
    /// The control.
    pub control: Retained<TapControl>,
}

impl ActionButton {
    /// Creates a button.
    pub fn new(
        mtm: MainThreadMarker,
        variant: Variant,
        compact: bool,
        width_floor: Option<f64>,
        title: &str,
        lead_glyph: Option<&str>,
        tail_glyph: Option<&str>,
    ) -> ActionButton {
        let title_text = skin::text_label(
            mtm,
            title,
            if compact { 12.5 } else { 13.0 },
            Weight::Semibold,
            false,
            &palette::on_accent(),
            true,
        );
        title_text.setFont(Some(&skin::rounded_font(
            if compact { 12.5 } else { 13.0 },
            Weight::Semibold,
        )));
        let inner_stack = NSStackView::new(mtm);
        let parts = ModernParts {
            variant: Cell::new(variant),
            compact,
            shows_spinner: Cell::new(false),
            pressed: Cell::new(false),
            gradient: CAGradientLayer::new(),
            inner_stack: inner_stack.clone(),
            leading_icon: NSImageView::new(mtm),
            title_text: title_text.clone(),
            trailing_icon: NSImageView::new(mtm),
            spinner: NSProgressIndicator::new(mtm),
            width_floor: RefCell::new(None),
        };
        let control = TapControl::alloc_control(mtm, Some(parts));
        let parts = control.ivars().modern.get().map(|p| {
            (
                p.gradient.clone(),
                p.leading_icon.clone(),
                p.trailing_icon.clone(),
                p.spinner.clone(),
            )
        });
        let Some((gradient, leading_icon, trailing_icon, spinner)) = parts else {
            return ActionButton { control };
        };
        control.ivars().hover_tracking.set(true);
        control.setWantsLayer(true);
        control.setTranslatesAutoresizingMaskIntoConstraints(false);

        let height = if compact { 28.0 } else { 34.0 };
        let radius = height / 2.0;
        control.set_ring_rounding(radius);
        if let Some(layer) = control.layer() {
            layer.setCornerRadius(radius);
            layer.setBorderWidth(1.0);
            layer.setMasksToBounds(false);
            gradient.setCornerRadius(radius);
            gradient.setStartPoint(CGPoint::new(0.5, 1.0));
            gradient.setEndPoint(CGPoint::new(0.5, 0.0));
            layer.insertSublayer_atIndex(&gradient, 0);
        }

        inner_stack.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
        inner_stack.setAlignment(NSLayoutAttribute::CenterY);
        inner_stack.setSpacing(if tail_glyph.is_some() { 4.0 } else { 6.0 });
        inner_stack
            .setHuggingPriority_forOrientation(1000.0, NSLayoutConstraintOrientation::Horizontal);
        inner_stack.setTranslatesAutoresizingMaskIntoConstraints(false);
        control.addSubview(&inner_stack);

        for iv in [&leading_icon, &trailing_icon] {
            iv.setTranslatesAutoresizingMaskIntoConstraints(false);
            iv.setImageScaling(NSImageScaling::ScaleProportionallyDown);
            iv.setContentHuggingPriority_forOrientation(
                1000.0,
                NSLayoutConstraintOrientation::Horizontal,
            );
        }
        inner_stack.addArrangedSubview(&leading_icon);
        inner_stack.addArrangedSubview(&title_text);
        inner_stack.addArrangedSubview(&trailing_icon);

        spinner.setStyle(NSProgressIndicatorStyle::Spinning);
        spinner.setControlSize(NSControlSize::Mini);
        spinner.setTranslatesAutoresizingMaskIntoConstraints(false);
        spinner.setHidden(true);
        control.addSubview(&spinner);

        title_text.setContentHuggingPriority_forOrientation(
            1000.0,
            NSLayoutConstraintOrientation::Horizontal,
        );
        title_text.setContentCompressionResistancePriority_forOrientation(
            1000.0,
            NSLayoutConstraintOrientation::Horizontal,
        );

        let side_pad = layout::modern_h_pad(variant == Variant::Icon, compact);
        let snug_leading = inner_stack
            .leadingAnchor()
            .constraintEqualToAnchor_constant(&control.leadingAnchor(), side_pad);
        snug_leading.setPriority(999.0);
        let snug_trailing = inner_stack
            .trailingAnchor()
            .constraintEqualToAnchor_constant(&control.trailingAnchor(), -side_pad);
        snug_trailing.setPriority(999.0);
        let mut constraints = vec![
            control.heightAnchor().constraintEqualToConstant(height),
            inner_stack
                .centerXAnchor()
                .constraintEqualToAnchor(&control.centerXAnchor()),
            inner_stack
                .centerYAnchor()
                .constraintEqualToAnchor(&control.centerYAnchor()),
            inner_stack
                .leadingAnchor()
                .constraintGreaterThanOrEqualToAnchor_constant(&control.leadingAnchor(), side_pad),
            inner_stack
                .trailingAnchor()
                .constraintLessThanOrEqualToAnchor_constant(&control.trailingAnchor(), -side_pad),
            snug_leading,
            snug_trailing,
            spinner
                .centerXAnchor()
                .constraintEqualToAnchor(&control.centerXAnchor()),
            spinner
                .centerYAnchor()
                .constraintEqualToAnchor(&control.centerYAnchor()),
        ];
        let mw = width_floor.or(if variant == Variant::Icon {
            Some(height)
        } else {
            None
        });
        if let Some(mw) = mw {
            let c = control
                .widthAnchor()
                .constraintGreaterThanOrEqualToConstant(mw);
            if let Some(parts) = control.ivars().modern.get() {
                *parts.width_floor.borrow_mut() = Some(c.clone());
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

        let button = ActionButton { control };
        button.configure(title, lead_glyph, tail_glyph);
        button.control.apply_look();
        button
    }

    fn parts(&self) -> Option<&ModernParts> {
        self.control.ivars().modern.get()
    }

    /// Sets the click handler.
    pub fn set_click_action(&self, handler: Option<Rc<dyn Fn()>>) {
        self.control.set_click_action(handler);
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
                self.control.apply_look();
            }
        }
    }

    /// Loading state shows a spinner instead of the content.
    pub fn set_loading(&self, loading: bool) {
        let Some(p) = self.parts() else { return };
        if p.shows_spinner.get() == loading {
            return;
        }
        p.shows_spinner.set(loading);
        p.inner_stack.setHidden(loading);
        p.spinner.setHidden(!loading);
        if loading {
            // SAFETY: no sender argument is required.
            unsafe { p.spinner.startAnimation(None) };
        } else {
            // SAFETY: no sender argument is required.
            unsafe { p.spinner.stopAnimation(None) };
        }
        self.control.apply_look();
    }

    /// Loading state.
    pub fn shows_spinner(&self) -> bool {
        self.parts().map(|p| p.shows_spinner.get()).unwrap_or(false)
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
            .map(|p| p.title_text.stringValue().to_string())
            .unwrap_or_default()
    }

    /// Makes the minimum width fit the widest of `titles` (with optional icons) and returns it.
    pub fn reserve_width(
        &self,
        titles: &[String],
        lead_glyphs: &[&str],
        tail_glyphs: &[&str],
        width_floor: f64,
    ) -> f64 {
        let Some(p) = self.parts() else {
            return width_floor;
        };
        let size = if p.compact { 12.5 } else { 13.0 };
        let font = p
            .title_text
            .font()
            .unwrap_or_else(|| skin::rounded_font(size, Weight::Semibold));
        let max_text = titles
            .iter()
            .map(|t| text_width(t, &font).ceil())
            .fold(0.0, f64::max);
        let max_leading = lead_glyphs
            .iter()
            .filter_map(|s| skin::glyph_image(s, size, Weight::Semibold).map(|i| i.size().width))
            .fold(0.0, f64::max);
        let max_trailing = tail_glyphs
            .iter()
            .filter_map(|s| skin::glyph_image(s, 10.0, Weight::Bold).map(|i| i.size().width))
            .fold(0.0, f64::max);
        let side_pad = layout::modern_h_pad(p.variant.get() == Variant::Icon, p.compact);
        let target = layout::stable_width_target(
            max_text,
            max_leading,
            max_trailing,
            p.inner_stack.spacing(),
            side_pad,
            width_floor,
        );
        let existing = p.width_floor.borrow().clone();
        match existing {
            Some(c) => c.setConstant(target),
            None => {
                let c = self
                    .control
                    .widthAnchor()
                    .constraintGreaterThanOrEqualToConstant(target);
                c.setActive(true);
                *p.width_floor.borrow_mut() = Some(c);
            }
        }
        target
    }

    /// Sets title and icons.
    pub fn configure(&self, title: &str, lead_glyph: Option<&str>, tail_glyph: Option<&str>) {
        let Some(p) = self.parts() else { return };
        p.title_text.setStringValue(&NSString::from_str(title));
        p.title_text.setHidden(title.is_empty());
        let size = if p.compact { 12.5 } else { 13.0 };
        match lead_glyph {
            Some(sym) => {
                p.leading_icon
                    .setImage(skin::glyph_image(sym, size, Weight::Semibold).as_deref());
                p.leading_icon.setHidden(false);
            }
            None => p.leading_icon.setHidden(true),
        }
        match tail_glyph {
            Some(sym) => {
                p.trailing_icon
                    .setImage(skin::glyph_image(sym, 10.0, Weight::Bold).as_deref());
                p.trailing_icon.setHidden(false);
            }
            None => p.trailing_icon.setHidden(true),
        }
        self.control.apply_look();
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
