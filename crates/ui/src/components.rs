//! Theme helpers, layout helpers and the composite hub components (share tab button,
//! permissions banner, peer row).

use std::cell::RefCell;
use std::rc::{Rc, Weak as RcWeak};
use std::time::SystemTime;

use objc2::rc::{Retained, Weak};
use objc2::runtime::NSObjectProtocol;
use objc2::{define_class, msg_send, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibilityRadioButtonRole, NSColor, NSImageView, NSLayoutAttribute, NSLayoutConstraint,
    NSLayoutConstraintOrientation, NSLayoutPriority, NSResponder, NSStackView, NSTextField,
    NSUserInterfaceLayoutOrientation, NSView,
};
use objc2_core_foundation::CGSize;
use objc2_foundation::{MainThreadMarker, NSArray, NSObject, NSString};
use objc2_quartz_core::kCACornerCurveContinuous;

use crate::controls::{
    cg, with_alpha, ActionButton, CanvasView, DrawContent, GlyphBadge, PaintedView, Style,
    TapControl, Tone, Variant,
};
use crate::language::UiLanguage;
use crate::layout::{self, ROW_BUTTON_MIN_WIDTH};
use crate::model::{HomeState, Machine, WakeNote};
use crate::palette;

/// Font weight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weight {
    /// Regular.
    Regular,
    /// Medium.
    Medium,
    /// Semibold.
    Semibold,
    /// Bold.
    Bold,
}

impl Weight {
    /// AppKit weight value.
    pub fn value(self) -> f64 {
        // SAFETY: reading immutable AppKit constants.
        unsafe {
            match self {
                Weight::Regular => objc2_app_kit::NSFontWeightRegular,
                Weight::Medium => objc2_app_kit::NSFontWeightMedium,
                Weight::Semibold => objc2_app_kit::NSFontWeightSemibold,
                Weight::Bold => objc2_app_kit::NSFontWeightBold,
            }
        }
    }
}

/// Required layout priority.
pub const REQUIRED: NSLayoutPriority = 1000.0;
/// Default low layout priority.
pub const PRIORITY_LOW: NSLayoutPriority = 250.0;
/// Default high layout priority.
pub const DEFAULT_HIGH: NSLayoutPriority = 750.0;

/// Appearance and theme helpers.
pub mod skin {
    use super::*;

    /// Color of success states (mint).
    pub fn success_green() -> Retained<NSColor> {
        palette::mint()
    }

    /// Light-mode window background.
    pub fn light_window_bg() -> Retained<NSColor> {
        palette::rgb(0xf6f5ff)
    }

    /// True when `appearance` best matches Dark Aqua.
    pub fn uses_dark(appearance: &objc2_app_kit::NSAppearance) -> bool {
        // SAFETY: reading immutable AppKit constants.
        let (dark, aqua) = unsafe {
            (
                objc2_app_kit::NSAppearanceNameDarkAqua,
                objc2_app_kit::NSAppearanceNameAqua,
            )
        };
        let names = NSArray::from_slice(&[dark, aqua]);
        appearance
            .bestMatchFromAppearancesWithNames(&names)
            .map(|m| &*m == dark)
            .unwrap_or(false)
    }

    /// System (or monospaced system) font.
    pub fn plain_font(
        size: f64,
        weight: Weight,
        monospaced: bool,
    ) -> Retained<objc2_app_kit::NSFont> {
        if monospaced {
            objc2_app_kit::NSFont::monospacedSystemFontOfSize_weight(size, weight.value())
        } else {
            objc2_app_kit::NSFont::systemFontOfSize_weight(size, weight.value())
        }
    }

    /// Rounded system font, used for the product name, headings and buttons.
    pub fn rounded_font(size: f64, weight: Weight) -> Retained<objc2_app_kit::NSFont> {
        let base = objc2_app_kit::NSFont::systemFontOfSize_weight(size, weight.value());
        // SAFETY: reading an immutable AppKit constant.
        let design = unsafe { objc2_app_kit::NSFontDescriptorSystemDesignRounded };
        base.fontDescriptor()
            .fontDescriptorWithDesign(design)
            .and_then(|d| objc2_app_kit::NSFont::fontWithDescriptor_size(&d, size))
            .unwrap_or(base)
    }

    /// System font with monospaced digits, used for ports and addresses.
    pub fn digits_font(size: f64, weight: Weight) -> Retained<objc2_app_kit::NSFont> {
        objc2_app_kit::NSFont::monospacedDigitSystemFontOfSize_weight(size, weight.value())
    }

    /// Single-line label in the rounded font.
    pub fn heading(
        mtm: MainThreadMarker,
        text: &str,
        size: f64,
        weight: Weight,
        color: &NSColor,
    ) -> Retained<NSTextField> {
        let label = label(mtm, text, size, weight, color);
        label.setFont(Some(&rounded_font(size, weight)));
        label
    }

    /// Non-editable label.
    pub fn text_label(
        mtm: MainThreadMarker,
        text: &str,
        size: f64,
        weight: Weight,
        monospaced: bool,
        color: &NSColor,
        one_line: bool,
    ) -> Retained<NSTextField> {
        let label = NSTextField::labelWithString(&NSString::from_str(text), mtm);
        label.setFont(Some(&plain_font(size, weight, monospaced)));
        label.setTextColor(Some(color));
        label.setEditable(false);
        label.setSelectable(false);
        label.setBezeled(false);
        label.setDrawsBackground(false);
        label.setTranslatesAutoresizingMaskIntoConstraints(false);
        if one_line {
            label.setMaximumNumberOfLines(1);
            label.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
            if let Some(cell) = label.cell() {
                cell.setUsesSingleLineMode(true);
            }
            label.setContentCompressionResistancePriority_forOrientation(
                PRIORITY_LOW,
                NSLayoutConstraintOrientation::Horizontal,
            );
        } else {
            label.setMaximumNumberOfLines(0);
            label.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByWordWrapping);
            if let Some(cell) = label.cell() {
                cell.setWraps(true);
            }
        }
        label
    }

    /// Label with the common defaults (regular, not monospaced, label color, single line).
    pub fn label(
        mtm: MainThreadMarker,
        text: &str,
        size: f64,
        weight: Weight,
        color: &NSColor,
    ) -> Retained<NSTextField> {
        text_label(mtm, text, size, weight, false, color, true)
    }

    /// SF Symbol image at a point size and weight. `name` may list alternatives separated by
    /// `|`; the first one this system has is used.
    pub fn glyph_image(
        name: &str,
        size: f64,
        weight: Weight,
    ) -> Option<Retained<objc2_app_kit::NSImage>> {
        let config = objc2_app_kit::NSImageSymbolConfiguration::configurationWithPointSize_weight(
            size,
            weight.value(),
        );
        let image = name.split('|').find_map(|candidate| {
            objc2_app_kit::NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str(candidate),
                None,
            )
        })?;
        image.imageWithSymbolConfiguration(&config)
    }

    /// Image view showing a tinted symbol.
    pub fn glyph_image_view(
        mtm: MainThreadMarker,
        name: &str,
        size: f64,
        weight: Weight,
        tint: &NSColor,
    ) -> Retained<NSImageView> {
        let iv = NSImageView::new(mtm);
        iv.setTranslatesAutoresizingMaskIntoConstraints(false);
        iv.setImage(glyph_image(name, size, weight).as_deref());
        iv.setContentTintColor(Some(tint));
        iv
    }

    /// Stack view; a vertical stack with "width" alignment pins every arranged view full width.
    pub fn stack_of(
        mtm: MainThreadMarker,
        views: &[&NSView],
        orientation: NSUserInterfaceLayoutOrientation,
        alignment: StackAlignment,
        spacing: f64,
    ) -> Retained<NSStackView> {
        if orientation == NSUserInterfaceLayoutOrientation::Vertical
            && alignment == StackAlignment::Width
        {
            let stack = FillStackView::new(mtm);
            stack.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
            stack.setAlignment(NSLayoutAttribute::Leading);
            stack.setSpacing(spacing);
            stack.setTranslatesAutoresizingMaskIntoConstraints(false);
            for v in views {
                stack.addArrangedSubview(v);
            }
            return Retained::into_super(stack);
        }
        let array = NSArray::from_slice(views);
        let stack = NSStackView::stackViewWithViews(&array, mtm);
        stack.setOrientation(orientation);
        stack.setAlignment(alignment.attribute());
        stack.setSpacing(spacing);
        stack.setTranslatesAutoresizingMaskIntoConstraints(false);
        stack
    }

    /// Horizontal stack.
    pub fn hstack(
        mtm: MainThreadMarker,
        views: &[&NSView],
        alignment: StackAlignment,
        spacing: f64,
    ) -> Retained<NSStackView> {
        stack_of(
            mtm,
            views,
            NSUserInterfaceLayoutOrientation::Horizontal,
            alignment,
            spacing,
        )
    }

    /// Vertical stack.
    pub fn vstack(
        mtm: MainThreadMarker,
        views: &[&NSView],
        alignment: StackAlignment,
        spacing: f64,
    ) -> Retained<NSStackView> {
        stack_of(
            mtm,
            views,
            NSUserInterfaceLayoutOrientation::Vertical,
            alignment,
            spacing,
        )
    }

    /// Flexible spacer.
    pub fn flex_spacer(
        mtm: MainThreadMarker,
        width_floor: f64,
        priority: NSLayoutPriority,
    ) -> Retained<NSView> {
        let spacer = NSView::new(mtm);
        spacer.setTranslatesAutoresizingMaskIntoConstraints(false);
        spacer.setContentHuggingPriority_forOrientation(
            priority,
            NSLayoutConstraintOrientation::Horizontal,
        );
        spacer.setContentCompressionResistancePriority_forOrientation(
            priority,
            NSLayoutConstraintOrientation::Horizontal,
        );
        if width_floor > 0.0 {
            spacer
                .widthAnchor()
                .constraintGreaterThanOrEqualToConstant(width_floor)
                .setActive(true);
        }
        spacer
    }

    /// 1-pt divider, optionally inset from the leading edge.
    pub fn hairline_rule(
        mtm: MainThreadMarker,
        alpha: f64,
        leading_inset: f64,
    ) -> Retained<NSView> {
        let alpha = (alpha * 2.0).clamp(0.0, 1.0);
        let line = PaintedView::with_style(mtm, Style::fill(palette::hairline(), alpha));
        line.fix_size(None, Some(1.0));
        if leading_inset <= 0.0 {
            return Retained::into_super(line);
        }
        let container = NSView::new(mtm);
        container.setTranslatesAutoresizingMaskIntoConstraints(false);
        container.addSubview(&line);
        line.inset_in(&container, 0.0, leading_inset, 0.0, 0.0);
        container
    }

    /// Card (or warning banner) with rounded continuous corners and an optional shadow.
    pub fn card_view(
        mtm: MainThreadMarker,
        as_warning: bool,
        rounding_radius: f64,
        casts_shadow: bool,
    ) -> Retained<PaintedView> {
        let style = if as_warning {
            Style::WarningBanner
        } else {
            Style::Card { casts_shadow }
        };
        let card = PaintedView::with_style(mtm, style);
        if let Some(layer) = card.layer() {
            layer.setCornerRadius(rounding_radius);
            // SAFETY: reading an immutable QuartzCore constant.
            layer.setCornerCurve(unsafe { kCACornerCurveContinuous });
            layer.setBorderWidth(1.0);
            layer.setMasksToBounds(false);
            if casts_shadow && !as_warning {
                layer.setShadowRadius(6.0);
                layer.setShadowOffset(CGSize::new(0.0, -2.0));
                layer.setShadowOpacity(1.0);
            }
        }
        card
    }

    /// Round dot.
    pub fn round_dot(
        mtm: MainThreadMarker,
        size: f64,
        color: Retained<NSColor>,
    ) -> Retained<PaintedView> {
        let dot = PaintedView::with_style(mtm, Style::fill(color, 1.0));
        if let Some(layer) = dot.layer() {
            layer.setCornerRadius(size / 2.0);
        }
        dot.fix_size(Some(size), Some(size));
        dot
    }
}

/// Cross-axis alignment of a stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StackAlignment {
    /// Leading edges.
    Leading,
    /// Vertical centers.
    CenterY,
    /// Full width (vertical stacks only).
    Width,
}

impl StackAlignment {
    fn attribute(self) -> NSLayoutAttribute {
        match self {
            StackAlignment::Leading => NSLayoutAttribute::Leading,
            StackAlignment::CenterY => NSLayoutAttribute::CenterY,
            StackAlignment::Width => NSLayoutAttribute::Width,
        }
    }
}

/// Instance variables of [`FillStackView`].
pub struct FillStackIvars {
    tracked: RefCell<Vec<Weak<NSView>>>,
}

define_class!(
    // SAFETY: NSStackView has no subclassing requirements; no Drop.
    #[unsafe(super(NSStackView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = FillStackIvars]
    /// Vertical stack that pins every arranged view to its full width.
    pub struct FillStackView;

    impl FillStackView {
        #[unsafe(method(addArrangedSubview:))]
        fn add_arranged_subview(&self, view: &NSView) {
            self.track(view);
            // SAFETY: forwards the view to the superclass.
            let _: () = unsafe { msg_send![super(self), addArrangedSubview: view] };
            self.span_width(view);
        }

        #[unsafe(method(insertArrangedSubview:atIndex:))]
        fn insert_arranged_subview(&self, view: &NSView, index: isize) {
            self.track(view);
            // SAFETY: forwards the arguments to the superclass.
            let _: () = unsafe { msg_send![super(self), insertArrangedSubview: view, atIndex: index] };
            self.span_width(view);
        }

        #[unsafe(method(removeArrangedSubview:))]
        fn remove_arranged_subview(&self, view: &NSView) {
            self.ivars().tracked.borrow_mut().retain(|w| match w.load() {
                Some(v) => !std::ptr::eq(&*v, view),
                None => false,
            });
            // SAFETY: forwards the view to the superclass.
            let _: () = unsafe { msg_send![super(self), removeArrangedSubview: view] };
        }

        #[unsafe(method(didAddSubview:))]
        fn did_add_subview(&self, subview: &NSView) {
            // SAFETY: forwards the view to the superclass.
            let _: () = unsafe { msg_send![super(self), didAddSubview: subview] };
            let tracked = self
                .ivars()
                .tracked
                .borrow()
                .iter()
                .any(|w| w.load().is_some_and(|v| std::ptr::eq(&*v, subview)));
            if tracked {
                self.span_width(subview);
            }
        }
    }

    // SAFETY: the subclass keeps NSObject's protocol semantics.
    unsafe impl NSObjectProtocol for FillStackView {}
);

impl FillStackView {
    fn new(mtm: MainThreadMarker) -> Retained<FillStackView> {
        let this = Self::alloc(mtm).set_ivars(FillStackIvars {
            tracked: RefCell::new(Vec::new()),
        });
        // SAFETY: designated initializer of NSView.
        unsafe { msg_send![super(this), initWithFrame: objc2_foundation::NSRect::ZERO] }
    }

    fn track(&self, view: &NSView) {
        let mut tracked = self.ivars().tracked.borrow_mut();
        tracked.retain(|w| w.load().is_some());
        if !tracked
            .iter()
            .any(|w| w.load().is_some_and(|v| std::ptr::eq(&*v, view)))
        {
            tracked.push(Weak::new(view));
        }
    }

    fn span_width(&self, view: &NSView) {
        // SAFETY: reading the superview of a live view on the main thread.
        let is_child = unsafe { view.superview() }.is_some_and(|s| std::ptr::eq(&*s, &***self));
        if !is_child {
            return;
        }
        let c = [
            view.leadingAnchor()
                .constraintEqualToAnchor(&self.leadingAnchor()),
            view.trailingAnchor()
                .constraintEqualToAnchor(&self.trailingAnchor()),
        ];
        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&c));
    }
}

/// Auto Layout pinning helpers.
pub trait Anchoring {
    /// Pins the four edges to `other` with insets.
    fn inset_in(&self, other: &NSView, top: f64, leading: f64, bottom: f64, trailing: f64);
    /// Pins with horizontal and vertical insets.
    fn inset_hv(&self, other: &NSView, horizontal: f64, vertical: f64) {
        self.inset_in(other, vertical, horizontal, vertical, horizontal);
    }
    /// Pins with one inset.
    fn inset_all(&self, other: &NSView, inset: f64) {
        self.inset_in(other, inset, inset, inset, inset);
    }
    /// Fixed width and/or height.
    fn fix_size(&self, width: Option<f64>, height: Option<f64>);
    /// Centers in `other`.
    fn center_in(&self, other: &NSView);
}

impl Anchoring for NSView {
    fn inset_in(&self, other: &NSView, top: f64, leading: f64, bottom: f64, trailing: f64) {
        let c = [
            self.leadingAnchor()
                .constraintEqualToAnchor_constant(&other.leadingAnchor(), leading),
            self.trailingAnchor()
                .constraintEqualToAnchor_constant(&other.trailingAnchor(), -trailing),
            self.topAnchor()
                .constraintEqualToAnchor_constant(&other.topAnchor(), top),
            self.bottomAnchor()
                .constraintEqualToAnchor_constant(&other.bottomAnchor(), -bottom),
        ];
        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&c));
    }

    fn fix_size(&self, width: Option<f64>, height: Option<f64>) {
        if let Some(w) = width {
            self.widthAnchor()
                .constraintEqualToConstant(w)
                .setActive(true);
        }
        if let Some(h) = height {
            self.heightAnchor()
                .constraintEqualToConstant(h)
                .setActive(true);
        }
    }

    fn center_in(&self, other: &NSView) {
        let c = [
            self.centerXAnchor()
                .constraintEqualToAnchor(&other.centerXAnchor()),
            self.centerYAnchor()
                .constraintEqualToAnchor(&other.centerYAnchor()),
        ];
        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&c));
    }
}

fn bars_view(mtm: MainThreadMarker, via_derp: bool, ping_ms: Option<i64>) -> Retained<CanvasView> {
    CanvasView::new(
        mtm,
        10.5,
        10.0,
        DrawContent::SignalBars {
            active: layout::lit_bars(via_derp, ping_ms),
            via_derp,
        },
    )
}

fn set_text(label: &NSTextField, text: &str) {
    label.setStringValue(&NSString::from_str(text));
}

/// Symbol of a desktop Mac.
const DESKTOP_SYMBOL: &str = "display";
/// Symbol of a portable Mac.
const LAPTOP_SYMBOL: &str = "macbook|laptopcomputer";

/// Symbol for a device type ("desktop", anything else is a laptop).
pub(crate) fn device_symbol(mac_kind: &str) -> &'static str {
    if mac_kind == "desktop" {
        DESKTOP_SYMBOL
    } else {
        LAPTOP_SYMBOL
    }
}

fn set_tooltip(view: &NSView, tip: Option<&str>) {
    view.setToolTip(tip.map(NSString::from_str).as_deref());
}

/// Segment of the share tab control.
#[derive(Clone)]
pub struct ShareModeButton {
    /// The control.
    pub control: Retained<TapControl>,
    dot: Retained<PaintedView>,
    label: Retained<NSTextField>,
}

impl ShareModeButton {
    /// Creates a tab segment.
    pub fn new(mtm: MainThreadMarker, title: &str, on_select: Rc<dyn Fn()>) -> ShareModeButton {
        let control = TapControl::new(mtm);
        let dot = skin::round_dot(mtm, 6.0, palette::mint());
        let label = skin::heading(mtm, title, 12.0, Weight::Medium, &palette::secondary());
        label.setContentHuggingPriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );
        label.setContentCompressionResistancePriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );
        control.setWantsLayer(true);
        control.setTranslatesAutoresizingMaskIntoConstraints(false);
        // SAFETY: reading an immutable AppKit constant.
        control.set_accessibility_role(unsafe { NSAccessibilityRadioButtonRole });
        control.set_accessibility_label_text(Some(title));
        control.set_accessibility_value_int(Some(0));
        control.set_pill_shape(true);
        control.set_click_action(Some(on_select));

        let stack = skin::hstack(mtm, &[&dot, &label], StackAlignment::CenterY, 6.0);
        control.addSubview(&stack);
        stack.inset_hv(&control, 12.0, 5.0);

        control.set_restyle_hook(Some(Rc::new(
            |ctrl: &TapControl, dark: bool, _hover: bool| {
                let Some(layer) = ctrl.layer() else { return };
                let bg = if ctrl.accessibility_value_int() == Some(1) {
                    with_alpha(&palette::accent(), if dark { 0.26 } else { 0.16 })
                } else {
                    NSColor::clearColor()
                };
                layer.setBackgroundColor(Some(&cg(&bg)));
            },
        )));
        ShareModeButton {
            control,
            dot,
            label,
        }
    }

    /// Updates selection and the mint "active" dot.
    pub fn update(&self, selected: bool, active: bool) {
        self.control
            .set_accessibility_value_int(Some(if selected { 1 } else { 0 }));
        self.label.setFont(Some(&skin::rounded_font(
            12.0,
            if selected {
                Weight::Semibold
            } else {
                Weight::Medium
            },
        )));
        self.label.setTextColor(Some(&*if selected {
            palette::text()
        } else {
            palette::secondary()
        }));
        let dot_color = if active {
            palette::mint()
        } else {
            palette::faint()
        };
        self.dot.set_style(Style::fill(dot_color, 1.0));
        self.control.apply_skin();
    }
}

struct GrantRow {
    view: Retained<NSView>,
    state_icon: Retained<NSImageView>,
    title_text: Retained<NSTextField>,
    detail_text: Retained<NSTextField>,
    allowed_text: Retained<NSTextField>,
    allow_button: ActionButton,
}

impl GrantRow {
    fn new(mtm: MainThreadMarker, on_grant: Rc<dyn Fn()>) -> GrantRow {
        let state_icon =
            skin::glyph_image_view(mtm, "circle", 16.0, Weight::Medium, &palette::amber());
        state_icon.setContentHuggingPriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );
        state_icon.setContentCompressionResistancePriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );
        let title_text = skin::label(mtm, "", 13.0, Weight::Semibold, &palette::text());
        let detail_text = skin::label(mtm, "", 11.5, Weight::Regular, &palette::secondary());
        let allowed_text = skin::heading(mtm, "", 12.0, Weight::Semibold, &palette::mint());
        let allow_button = ActionButton::new(
            mtm,
            Variant::Primary,
            true,
            None,
            &UiLanguage::shared().t("perm.grant"),
            None,
            None,
        );
        allowed_text.setContentHuggingPriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );
        allowed_text.setContentCompressionResistancePriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );

        let view = NSView::new(mtm);
        view.setTranslatesAutoresizingMaskIntoConstraints(false);
        title_text.setContentCompressionResistancePriority_forOrientation(
            PRIORITY_LOW,
            NSLayoutConstraintOrientation::Horizontal,
        );
        detail_text.setContentCompressionResistancePriority_forOrientation(
            PRIORITY_LOW,
            NSLayoutConstraintOrientation::Horizontal,
        );
        allow_button.set_click_action(Some(on_grant));

        let text_column = skin::vstack(
            mtm,
            &[&title_text, &detail_text],
            StackAlignment::Leading,
            1.0,
        );
        let spacer = skin::flex_spacer(mtm, 8.0, 1.0);
        let row = skin::hstack(
            mtm,
            &[
                &state_icon,
                &text_column,
                &spacer,
                &allowed_text,
                &allow_button.control,
            ],
            StackAlignment::CenterY,
            10.0,
        );
        view.addSubview(&row);
        row.inset_hv(&view, 0.0, 9.0);
        view.heightAnchor()
            .constraintGreaterThanOrEqualToConstant(46.0)
            .setActive(true);
        GrantRow {
            view,
            state_icon,
            title_text,
            detail_text,
            allowed_text,
            allow_button,
        }
    }

    fn update(
        &self,
        title: &str,
        subtitle: &str,
        granted: bool,
        call_to_action: bool,
        allowed_title: &str,
        allow_title: &str,
    ) {
        self.state_icon.setImage(
            skin::glyph_image(
                if granted {
                    "checkmark.circle.fill"
                } else {
                    "circle"
                },
                16.0,
                Weight::Medium,
            )
            .as_deref(),
        );
        self.state_icon.setContentTintColor(Some(&*if granted {
            palette::mint()
        } else {
            palette::amber()
        }));
        set_text(&self.title_text, title);
        self.title_text.setTextColor(Some(&*if granted {
            palette::secondary()
        } else {
            palette::text()
        }));
        set_text(&self.detail_text, subtitle);
        set_text(&self.allowed_text, allowed_title);
        self.allow_button.set_variant(if call_to_action {
            Variant::Primary
        } else {
            Variant::Secondary
        });
        self.allow_button.configure(allow_title, None, None);
        self.allowed_text.setHidden(!granted);
        self.allow_button.set_hidden(granted);
    }
}

/// Checklist asking for Screen Recording and Accessibility.
pub struct GrantsBanner {
    /// The banner view.
    pub view: Retained<PaintedView>,
    banner_title: Retained<NSTextField>,
    capture_grant: GrantRow,
    control_grant: GrantRow,
}

impl GrantsBanner {
    /// Creates the banner; `grant_action` gets "screen" or "control".
    pub fn new(mtm: MainThreadMarker, grant_action: Rc<dyn Fn(&str)>) -> GrantsBanner {
        let view = skin::card_view(mtm, true, 16.0, false);
        let banner_title = skin::heading(mtm, "", 14.0, Weight::Semibold, &palette::text());
        let header_icon = skin::glyph_image_view(
            mtm,
            "lock.shield.fill",
            15.0,
            Weight::Semibold,
            &palette::amber(),
        );
        header_icon.setContentHuggingPriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );
        let req = grant_action.clone();
        let capture_grant = GrantRow::new(mtm, Rc::new(move || req("screen")));
        let req = grant_action;
        let control_grant = GrantRow::new(mtm, Rc::new(move || req("control")));

        let banner_head = skin::hstack(
            mtm,
            &[&header_icon, &banner_title],
            StackAlignment::CenterY,
            8.0,
        );
        let header_divider = skin::hairline_rule(mtm, 0.5, 0.0);
        let divider = skin::hairline_rule(mtm, 0.5, 26.0);
        let grant_rows = skin::vstack(
            mtm,
            &[&capture_grant.view, &divider, &control_grant.view],
            StackAlignment::Width,
            0.0,
        );
        let banner_stack = skin::vstack(
            mtm,
            &[&banner_head, &header_divider, &grant_rows],
            StackAlignment::Width,
            10.0,
        );
        banner_stack.setCustomSpacing_afterView(2.0, &header_divider);
        view.addSubview(&banner_stack);
        banner_stack.inset_in(&view, 14.0, 18.0, 6.0, 18.0);
        GrantsBanner {
            view,
            banner_title,
            capture_grant,
            control_grant,
        }
    }

    /// Updates texts and granted states.
    pub fn update(&self, state: &HomeState, lang: &UiLanguage) {
        set_text(&self.banner_title, &lang.t("perm.title"));
        self.capture_grant.update(
            &lang.t("perm.screenName"),
            &lang.t("perm.screenDesc"),
            state.can_capture,
            !state.can_capture,
            &lang.t("perm.granted"),
            &lang.t("perm.grant"),
        );
        self.control_grant.update(
            &lang.t("perm.accessibilityName"),
            &lang.t("perm.accessibilityDesc"),
            state.accessibility,
            state.can_capture && !state.accessibility,
            &lang.t("perm.granted"),
            &lang.t("perm.grant"),
        );
    }
}

/// Which subtitle line a peer row shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtitleKind {
    /// Dot + status text.
    Plain,
    /// Amber relay bars + "DERP" + help icon.
    Derp,
    /// Signal bars + latency.
    Speed,
}

/// Texts computed for a peer row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineSubtitle {
    /// Main status text.
    pub base: String,
    /// Text of the relay line.
    pub derp_caption: String,
    /// Connection is relayed.
    pub via_derp: bool,
    /// This Mac is viewing the peer.
    pub viewing_it: bool,
}

/// Computes the subtitle texts of a peer row.
pub fn machine_subtitle(
    machine: &Machine,
    incoming: bool,
    lang: &UiLanguage,
    now: SystemTime,
) -> MachineSubtitle {
    let viewing_it = machine.available && machine.viewing && !incoming;
    let via_derp = machine
        .path_kind
        .as_deref()
        .is_some_and(|p| p.starts_with("relay:"));
    let derp_region = if via_derp {
        machine
            .path_kind
            .as_deref()
            .map(|p| p[6..].trim().to_string())
            .unwrap_or_default()
    } else {
        String::new()
    };
    let derp_tag = if derp_region.is_empty() {
        "DERP".to_string()
    } else {
        format!("DERP ({derp_region})")
    };
    let base = if incoming {
        lang.t("devices.controlling")
    } else if !machine.available {
        match machine.seen_at {
            Some(last) => format!(
                "{} · {}",
                lang.t("devices.offline"),
                lang.time_ago(last, now)
            ),
            None => lang.t("devices.offline"),
        }
    } else if viewing_it {
        match machine.ping_ms {
            Some(ms) => format!("{} · {} ms", lang.t("devices.connected"), ms),
            None => lang.t("devices.connected"),
        }
    } else if let Some(ms) = machine.ping_ms {
        format!("{ms} ms")
    } else if via_derp {
        String::new()
    } else {
        lang.t("devices.online")
    };
    let derp_caption = if base.is_empty() {
        derp_tag
    } else {
        format!("{base} · {derp_tag}")
    };
    MachineSubtitle {
        base,
        derp_caption,
        via_derp,
        viewing_it,
    }
}

/// Per-peer state passed to a row.
#[derive(Clone, Debug, Default)]
pub struct MachineRowState {
    /// Peer controls this Mac.
    pub incoming: bool,
    /// Viewer is being opened.
    pub opening_now: bool,
    /// Wake is being sent.
    pub waking_now: bool,
    /// Feedback of the last wake.
    pub wake_note: Option<WakeNote>,
    /// URL just copied.
    pub link_copied: bool,
}

struct MachineRowCore {
    shown_machine: RefCell<Machine>,
    sized_for_language: RefCell<Option<String>>,
}

/// Peer callbacks of a row.
pub struct MachineRowActions {
    /// Connect / Show.
    pub open_action: Rc<dyn Fn(&Machine)>,
    /// Wake.
    pub wake_action: Rc<dyn Fn(&Machine)>,
    /// Name clicked: copy URL.
    pub copy_link_action: Rc<dyn Fn(&Machine)>,
    /// Relay help clicked.
    pub help_action: Rc<dyn Fn()>,
}

/// One device of the "My Devices" list.
pub struct MachineRow {
    /// Row view.
    pub view: Retained<NSView>,
    inner: Rc<MachineRowCore>,
    badge: GlyphBadge,
    name_text: Retained<NSTextField>,
    state_dot: Retained<PaintedView>,
    name_control: Retained<TapControl>,
    state_text: Retained<NSTextField>,
    plain_line: Retained<NSStackView>,
    derp_bars: Retained<CanvasView>,
    derp_text: Retained<NSTextField>,
    derp_line: Retained<TapControl>,
    speed_bars: Retained<CanvasView>,
    speed_text: Retained<NSTextField>,
    speed_line: Retained<NSStackView>,
    open_button: ActionButton,
    rouse_button: ActionButton,
}

impl MachineRow {
    /// Creates a row and fills it.
    pub fn new(
        mtm: MainThreadMarker,
        machine: &Machine,
        row_state: &MachineRowState,
        actions: MachineRowActions,
    ) -> MachineRow {
        let lang = UiLanguage::shared();
        let inner = Rc::new(MachineRowCore {
            shown_machine: RefCell::new(machine.clone()),
            sized_for_language: RefCell::new(None),
        });
        let badge = GlyphBadge::new(
            mtm,
            36.0,
            18.0,
            LAPTOP_SYMBOL,
            15.0,
            Weight::Medium,
            if machine.available {
                Tone::Accent
            } else {
                Tone::Muted
            },
        );
        let name_text = skin::label(mtm, &machine.name, 14.0, Weight::Semibold, &palette::text());
        let state_dot = skin::round_dot(mtm, 6.0, palette::accent());
        let state_text = skin::label(mtm, "", 12.0, Weight::Regular, &palette::secondary());
        let plain_line = skin::hstack(
            mtm,
            &[&state_dot, &state_text],
            StackAlignment::CenterY,
            5.0,
        );

        let derp_bars = bars_view(mtm, true, machine.ping_ms);
        let derp_text = skin::label(mtm, "DERP", 12.0, Weight::Regular, &palette::amber());
        let help_glyph =
            skin::glyph_image_view(mtm, "info.circle", 11.0, Weight::Medium, &palette::amber());
        help_glyph.setContentHuggingPriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );
        help_glyph.setContentCompressionResistancePriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );
        let derp_line = TapControl::new(mtm);
        derp_line.setTranslatesAutoresizingMaskIntoConstraints(false);
        derp_line.set_ring_rounding(4.0);
        derp_line.set_hand_cursor(true);
        derp_line.set_click_action(Some(actions.help_action.clone()));
        let derp_stack = skin::hstack(
            mtm,
            &[&derp_bars, &derp_text, &help_glyph],
            StackAlignment::CenterY,
            5.0,
        );
        derp_line.addSubview(&derp_stack);
        derp_stack.inset_all(&derp_line, 0.0);

        let speed_bars = bars_view(mtm, false, machine.ping_ms);
        let speed_text = skin::label(mtm, "", 12.0, Weight::Regular, &palette::secondary());
        let speed_line = skin::hstack(
            mtm,
            &[&speed_bars, &speed_text],
            StackAlignment::CenterY,
            5.0,
        );

        let open_button = ActionButton::new(
            mtm,
            Variant::Primary,
            true,
            Some(ROW_BUTTON_MIN_WIDTH),
            &lang.t("devices.connect"),
            None,
            None,
        );
        let rouse_button = ActionButton::new(
            mtm,
            Variant::Secondary,
            true,
            Some(ROW_BUTTON_MIN_WIDTH),
            &lang.t("devices.wake"),
            None,
            None,
        );

        let view = NSView::new(mtm);
        view.setTranslatesAutoresizingMaskIntoConstraints(false);
        name_text.setContentCompressionResistancePriority_forOrientation(
            PRIORITY_LOW,
            NSLayoutConstraintOrientation::Horizontal,
        );
        let name_control = TapControl::new(mtm);
        name_control.setTranslatesAutoresizingMaskIntoConstraints(false);
        name_control.set_ring_rounding(4.0);
        name_control.addSubview(&name_text);
        name_text.inset_all(&name_control, 0.0);

        let weak: RcWeak<MachineRowCore> = Rc::downgrade(&inner);
        let copy = actions.copy_link_action.clone();
        name_control.set_click_action(Some(Rc::new(move || {
            if let Some(inner) = weak.upgrade() {
                let machine = inner.shown_machine.borrow().clone();
                copy(&machine);
            }
        })));
        let weak: RcWeak<MachineRowCore> = Rc::downgrade(&inner);
        let connect = actions.open_action.clone();
        open_button.set_click_action(Some(Rc::new(move || {
            if let Some(inner) = weak.upgrade() {
                let machine = inner.shown_machine.borrow().clone();
                connect(&machine);
            }
        })));
        let weak: RcWeak<MachineRowCore> = Rc::downgrade(&inner);
        let wake = actions.wake_action.clone();
        rouse_button.set_click_action(Some(Rc::new(move || {
            if let Some(inner) = weak.upgrade() {
                let machine = inner.shown_machine.borrow().clone();
                wake(&machine);
            }
        })));

        let text_column = skin::vstack(
            mtm,
            &[&name_control, &plain_line, &derp_line, &speed_line],
            StackAlignment::Leading,
            2.0,
        );
        let spacer = skin::flex_spacer(mtm, 0.0, 1.0);
        let row = skin::hstack(
            mtm,
            &[
                &badge.view,
                &text_column,
                &spacer,
                &open_button.control,
                &rouse_button.control,
            ],
            StackAlignment::CenterY,
            12.0,
        );
        view.addSubview(&row);
        row.inset_hv(&view, 18.0, 12.0);

        let this = MachineRow {
            view,
            inner,
            badge,
            name_text,
            state_dot,
            name_control,
            state_text,
            plain_line,
            derp_bars,
            derp_text,
            derp_line,
            speed_bars,
            speed_text,
            speed_line,
            open_button,
            rouse_button,
        };
        this.update(machine, row_state, &lang);
        this
    }

    /// Connect / Show button.
    pub fn open_button(&self) -> &ActionButton {
        &self.open_button
    }

    /// Wake button.
    pub fn rouse_button(&self) -> &ActionButton {
        &self.rouse_button
    }

    /// Refreshes the row for new peer data.
    pub fn update(&self, machine: &Machine, rs: &MachineRowState, lang: &UiLanguage) {
        *self.inner.shown_machine.borrow_mut() = machine.clone();
        let sub = machine_subtitle(machine, rs.incoming, lang, SystemTime::now());

        self.badge.configure(
            device_symbol(machine.mac_kind.as_deref().unwrap_or("")),
            if machine.available {
                Tone::Accent
            } else {
                Tone::Muted
            },
        );
        set_text(&self.name_text, &machine.name);
        self.name_control.setEnabled(machine.url.is_some());
        self.name_control.set_hand_cursor(machine.url.is_some());
        set_tooltip(&self.name_control, machine.url.as_deref());
        self.name_control
            .set_accessibility_label_text(Some(&machine.name));

        let mode;
        let mut state_tip: Option<String> = None;
        if rs.link_copied {
            self.state_dot.set_style(Style::fill(palette::mint(), 1.0));
            self.state_text.setTextColor(Some(&palette::mint()));
            set_text(&self.state_text, &lang.t("share.copied"));
            mode = SubtitleKind::Plain;
        } else if let (false, Some(fb)) = (machine.available, &rs.wake_note) {
            let color = if fb.is_failure {
                palette::amber()
            } else {
                palette::mint()
            };
            self.state_dot.set_style(Style::fill(color.clone(), 1.0));
            self.state_text.setTextColor(Some(&color));
            set_text(&self.state_text, &fb.message);
            state_tip = Some(fb.detail.clone().unwrap_or_else(|| fb.message.clone()));
            mode = SubtitleKind::Plain;
        } else if rs.incoming || !machine.available {
            let dot = if rs.incoming {
                palette::accent()
            } else {
                palette::faint()
            };
            self.state_dot.set_style(Style::fill(dot, 1.0));
            self.state_text.setTextColor(Some(&palette::secondary()));
            set_text(&self.state_text, &sub.base);
            mode = SubtitleKind::Plain;
        } else if sub.via_derp {
            self.derp_bars.redraw_with(DrawContent::SignalBars {
                active: layout::lit_bars(true, machine.ping_ms),
                via_derp: true,
            });
            set_text(&self.derp_text, &sub.derp_caption);
            self.derp_line
                .set_accessibility_label_text(Some(&sub.derp_caption));
            mode = SubtitleKind::Derp;
        } else {
            self.speed_bars.redraw_with(DrawContent::SignalBars {
                active: layout::lit_bars(false, machine.ping_ms),
                via_derp: false,
            });
            self.speed_text.setTextColor(Some(&*if sub.viewing_it {
                palette::mint()
            } else {
                palette::secondary()
            }));
            set_text(&self.speed_text, &sub.base);
            mode = SubtitleKind::Speed;
        }
        set_tooltip(&self.state_text, state_tip.as_deref());
        self.plain_line.setHidden(mode != SubtitleKind::Plain);
        self.derp_line.setHidden(mode != SubtitleKind::Derp);
        self.speed_line.setHidden(mode != SubtitleKind::Speed);

        let code = lang.active_code();
        let needs_width = self.inner.sized_for_language.borrow().as_deref() != Some(code.as_str());
        if needs_width {
            *self.inner.sized_for_language.borrow_mut() = Some(code);
            let titles = [
                lang.t("devices.connect"),
                lang.t("devices.show"),
                lang.t("devices.wake"),
            ];
            let unified = self
                .open_button
                .reserve_width(&titles, &[], &[], ROW_BUTTON_MIN_WIDTH);
            self.rouse_button.reserve_width(&titles, &[], &[], unified);
        }

        let offer_wake = !machine.available && machine.is_wakeable();
        self.open_button.set_hidden(!machine.available);
        self.rouse_button.set_hidden(!offer_wake);
        if machine.available {
            self.open_button.set_variant(if sub.viewing_it {
                Variant::Secondary
            } else {
                Variant::Primary
            });
            self.open_button.configure(
                &lang.t(if sub.viewing_it {
                    "devices.show"
                } else {
                    "devices.connect"
                }),
                None,
                None,
            );
            self.open_button.set_loading(rs.opening_now);
            self.open_button.set_enabled(!rs.opening_now);
        } else if offer_wake {
            self.rouse_button
                .configure(&lang.t("devices.wake"), None, None);
            self.rouse_button.set_loading(rs.waking_now);
            self.rouse_button.set_enabled(!rs.waking_now);
        }
    }
}
