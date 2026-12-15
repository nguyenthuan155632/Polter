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
    cg, with_alpha, CustomDrawView, DrawContent, HubActionControl, IconBadge, ModernButton, Style,
    ThemedView, Tone, Variant,
};
use crate::language::AppLanguage;
use crate::layout::{self, ACTION_PILL_MIN_WIDTH};
use crate::model::{DesktopPeer, HubState, WakeFeedback};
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
pub const DEFAULT_LOW: NSLayoutPriority = 250.0;
/// Default high layout priority.
pub const DEFAULT_HIGH: NSLayoutPriority = 750.0;

/// Appearance and theme helpers.
pub mod hub_theme {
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
    pub fn is_dark(appearance: &objc2_app_kit::NSAppearance) -> bool {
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
    pub fn system_font(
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
    pub fn make_label(
        mtm: MainThreadMarker,
        text: &str,
        size: f64,
        weight: Weight,
        monospaced: bool,
        color: &NSColor,
        single_line: bool,
    ) -> Retained<NSTextField> {
        let label = NSTextField::labelWithString(&NSString::from_str(text), mtm);
        label.setFont(Some(&system_font(size, weight, monospaced)));
        label.setTextColor(Some(color));
        label.setEditable(false);
        label.setSelectable(false);
        label.setBezeled(false);
        label.setDrawsBackground(false);
        label.setTranslatesAutoresizingMaskIntoConstraints(false);
        if single_line {
            label.setMaximumNumberOfLines(1);
            label.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
            if let Some(cell) = label.cell() {
                cell.setUsesSingleLineMode(true);
            }
            label.setContentCompressionResistancePriority_forOrientation(
                DEFAULT_LOW,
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
        make_label(mtm, text, size, weight, false, color, true)
    }

    /// SF Symbol image at a point size and weight. `name` may list alternatives separated by
    /// `|`; the first one this system has is used.
    pub fn symbol_image(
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
    pub fn make_symbol_view(
        mtm: MainThreadMarker,
        name: &str,
        size: f64,
        weight: Weight,
        tint: &NSColor,
    ) -> Retained<NSImageView> {
        let iv = NSImageView::new(mtm);
        iv.setTranslatesAutoresizingMaskIntoConstraints(false);
        iv.setImage(symbol_image(name, size, weight).as_deref());
        iv.setContentTintColor(Some(tint));
        iv
    }

    /// Stack view; a vertical stack with "width" alignment pins every arranged view full width.
    pub fn make_stack(
        mtm: MainThreadMarker,
        views: &[&NSView],
        orientation: NSUserInterfaceLayoutOrientation,
        alignment: StackAlignment,
        spacing: f64,
    ) -> Retained<NSStackView> {
        if orientation == NSUserInterfaceLayoutOrientation::Vertical
            && alignment == StackAlignment::Width
        {
            let stack = FullWidthStackView::new(mtm);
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
        make_stack(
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
        make_stack(
            mtm,
            views,
            NSUserInterfaceLayoutOrientation::Vertical,
            alignment,
            spacing,
        )
    }

    /// Flexible spacer.
    pub fn make_spacer(
        mtm: MainThreadMarker,
        min_width: f64,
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
        if min_width > 0.0 {
            spacer
                .widthAnchor()
                .constraintGreaterThanOrEqualToConstant(min_width)
                .setActive(true);
        }
        spacer
    }

    /// 1-pt divider, optionally inset from the leading edge.
    pub fn make_divider(mtm: MainThreadMarker, alpha: f64, leading_inset: f64) -> Retained<NSView> {
        let alpha = (alpha * 2.0).clamp(0.0, 1.0);
        let line = ThemedView::with_style(mtm, Style::fill(palette::hairline(), alpha));
        line.pin_size(None, Some(1.0));
        if leading_inset <= 0.0 {
            return Retained::into_super(line);
        }
        let container = NSView::new(mtm);
        container.setTranslatesAutoresizingMaskIntoConstraints(false);
        container.addSubview(&line);
        line.pin_edges(&container, 0.0, leading_inset, 0.0, 0.0);
        container
    }

    /// Card (or warning banner) with rounded continuous corners and an optional shadow.
    pub fn make_card(
        mtm: MainThreadMarker,
        warning_banner: bool,
        corner_radius: f64,
        has_shadow: bool,
    ) -> Retained<ThemedView> {
        let style = if warning_banner {
            Style::WarningBanner
        } else {
            Style::Card { has_shadow }
        };
        let card = ThemedView::with_style(mtm, style);
        if let Some(layer) = card.layer() {
            layer.setCornerRadius(corner_radius);
            // SAFETY: reading an immutable QuartzCore constant.
            layer.setCornerCurve(unsafe { kCACornerCurveContinuous });
            layer.setBorderWidth(1.0);
            layer.setMasksToBounds(false);
            if has_shadow && !warning_banner {
                layer.setShadowRadius(6.0);
                layer.setShadowOffset(CGSize::new(0.0, -2.0));
                layer.setShadowOpacity(1.0);
            }
        }
        card
    }

    /// Round dot.
    pub fn make_dot(
        mtm: MainThreadMarker,
        size: f64,
        color: Retained<NSColor>,
    ) -> Retained<ThemedView> {
        let dot = ThemedView::with_style(mtm, Style::fill(color, 1.0));
        if let Some(layer) = dot.layer() {
            layer.setCornerRadius(size / 2.0);
        }
        dot.pin_size(Some(size), Some(size));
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

/// Instance variables of [`FullWidthStackView`].
pub struct FullWidthIvars {
    tracked: RefCell<Vec<Weak<NSView>>>,
}

define_class!(
    // SAFETY: NSStackView has no subclassing requirements; no Drop.
    #[unsafe(super(NSStackView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = FullWidthIvars]
    /// Vertical stack that pins every arranged view to its full width.
    pub struct FullWidthStackView;

    impl FullWidthStackView {
        #[unsafe(method(addArrangedSubview:))]
        fn add_arranged_subview(&self, view: &NSView) {
            self.track(view);
            // SAFETY: forwards the view to the superclass.
            let _: () = unsafe { msg_send![super(self), addArrangedSubview: view] };
            self.pin_full_width(view);
        }

        #[unsafe(method(insertArrangedSubview:atIndex:))]
        fn insert_arranged_subview(&self, view: &NSView, index: isize) {
            self.track(view);
            // SAFETY: forwards the arguments to the superclass.
            let _: () = unsafe { msg_send![super(self), insertArrangedSubview: view, atIndex: index] };
            self.pin_full_width(view);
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
                self.pin_full_width(subview);
            }
        }
    }

    // SAFETY: the subclass keeps NSObject's protocol semantics.
    unsafe impl NSObjectProtocol for FullWidthStackView {}
);

impl FullWidthStackView {
    fn new(mtm: MainThreadMarker) -> Retained<FullWidthStackView> {
        let this = Self::alloc(mtm).set_ivars(FullWidthIvars {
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

    fn pin_full_width(&self, view: &NSView) {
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
pub trait PinExt {
    /// Pins the four edges to `other` with insets.
    fn pin_edges(&self, other: &NSView, top: f64, leading: f64, bottom: f64, trailing: f64);
    /// Pins with horizontal and vertical insets.
    fn pin_edges_hv(&self, other: &NSView, horizontal: f64, vertical: f64) {
        self.pin_edges(other, vertical, horizontal, vertical, horizontal);
    }
    /// Pins with one inset.
    fn pin_edges_inset(&self, other: &NSView, inset: f64) {
        self.pin_edges(other, inset, inset, inset, inset);
    }
    /// Fixed width and/or height.
    fn pin_size(&self, width: Option<f64>, height: Option<f64>);
    /// Centers in `other`.
    fn pin_center(&self, other: &NSView);
}

impl PinExt for NSView {
    fn pin_edges(&self, other: &NSView, top: f64, leading: f64, bottom: f64, trailing: f64) {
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

    fn pin_size(&self, width: Option<f64>, height: Option<f64>) {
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

    fn pin_center(&self, other: &NSView) {
        let c = [
            self.centerXAnchor()
                .constraintEqualToAnchor(&other.centerXAnchor()),
            self.centerYAnchor()
                .constraintEqualToAnchor(&other.centerYAnchor()),
        ];
        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&c));
    }
}

fn make_signal_bars_view(
    mtm: MainThreadMarker,
    is_relayed: bool,
    latency_ms: Option<i64>,
) -> Retained<CustomDrawView> {
    CustomDrawView::new(
        mtm,
        10.5,
        10.0,
        DrawContent::SignalBars {
            active: layout::signal_bar_count(is_relayed, latency_ms),
            is_relayed,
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
pub(crate) fn device_symbol(device_type: &str) -> &'static str {
    if device_type == "desktop" {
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
pub struct ShareTabButton {
    /// The control.
    pub control: Retained<HubActionControl>,
    dot: Retained<ThemedView>,
    label: Retained<NSTextField>,
}

impl ShareTabButton {
    /// Creates a tab segment.
    pub fn new(mtm: MainThreadMarker, title: &str, on_select: Rc<dyn Fn()>) -> ShareTabButton {
        let control = HubActionControl::new(mtm);
        let dot = hub_theme::make_dot(mtm, 6.0, palette::mint());
        let label = hub_theme::heading(mtm, title, 12.0, Weight::Medium, &palette::secondary());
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
        control.set_pill(true);
        control.set_on_click(Some(on_select));

        let stack = hub_theme::hstack(mtm, &[&dot, &label], StackAlignment::CenterY, 6.0);
        control.addSubview(&stack);
        stack.pin_edges_hv(&control, 12.0, 5.0);

        control.set_on_appearance(Some(Rc::new(
            |ctrl: &HubActionControl, dark: bool, _hover: bool| {
                let Some(layer) = ctrl.layer() else { return };
                let bg = if ctrl.accessibility_value_int() == Some(1) {
                    with_alpha(&palette::accent(), if dark { 0.26 } else { 0.16 })
                } else {
                    NSColor::clearColor()
                };
                layer.setBackgroundColor(Some(&cg(&bg)));
            },
        )));
        ShareTabButton {
            control,
            dot,
            label,
        }
    }

    /// Updates selection and the mint "active" dot.
    pub fn update(&self, selected: bool, active: bool) {
        self.control
            .set_accessibility_value_int(Some(if selected { 1 } else { 0 }));
        self.label.setFont(Some(&hub_theme::rounded_font(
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
        self.control.refresh_appearance();
    }
}

struct PermissionRow {
    view: Retained<NSView>,
    state_icon: Retained<NSImageView>,
    title_label: Retained<NSTextField>,
    subtitle_label: Retained<NSTextField>,
    granted_text: Retained<NSTextField>,
    grant_button: ModernButton,
}

impl PermissionRow {
    fn new(mtm: MainThreadMarker, on_grant: Rc<dyn Fn()>) -> PermissionRow {
        let state_icon =
            hub_theme::make_symbol_view(mtm, "circle", 16.0, Weight::Medium, &palette::amber());
        state_icon.setContentHuggingPriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );
        state_icon.setContentCompressionResistancePriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );
        let title_label = hub_theme::label(mtm, "", 13.0, Weight::Semibold, &palette::text());
        let subtitle_label =
            hub_theme::label(mtm, "", 11.5, Weight::Regular, &palette::secondary());
        let granted_text = hub_theme::heading(mtm, "", 12.0, Weight::Semibold, &palette::mint());
        let grant_button = ModernButton::new(
            mtm,
            Variant::Primary,
            true,
            None,
            &AppLanguage::shared().t("perm.grant"),
            None,
            None,
        );
        granted_text.setContentHuggingPriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );
        granted_text.setContentCompressionResistancePriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );

        let view = NSView::new(mtm);
        view.setTranslatesAutoresizingMaskIntoConstraints(false);
        title_label.setContentCompressionResistancePriority_forOrientation(
            DEFAULT_LOW,
            NSLayoutConstraintOrientation::Horizontal,
        );
        subtitle_label.setContentCompressionResistancePriority_forOrientation(
            DEFAULT_LOW,
            NSLayoutConstraintOrientation::Horizontal,
        );
        grant_button.set_on_click(Some(on_grant));

        let text_stack = hub_theme::vstack(
            mtm,
            &[&title_label, &subtitle_label],
            StackAlignment::Leading,
            1.0,
        );
        let spacer = hub_theme::make_spacer(mtm, 8.0, 1.0);
        let row = hub_theme::hstack(
            mtm,
            &[
                &state_icon,
                &text_stack,
                &spacer,
                &granted_text,
                &grant_button.control,
            ],
            StackAlignment::CenterY,
            10.0,
        );
        view.addSubview(&row);
        row.pin_edges_hv(&view, 0.0, 9.0);
        view.heightAnchor()
            .constraintGreaterThanOrEqualToConstant(46.0)
            .setActive(true);
        PermissionRow {
            view,
            state_icon,
            title_label,
            subtitle_label,
            granted_text,
            grant_button,
        }
    }

    fn update(
        &self,
        title: &str,
        subtitle: &str,
        granted: bool,
        primary_cta: bool,
        granted_label: &str,
        grant_label: &str,
    ) {
        self.state_icon.setImage(
            hub_theme::symbol_image(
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
        set_text(&self.title_label, title);
        self.title_label.setTextColor(Some(&*if granted {
            palette::secondary()
        } else {
            palette::text()
        }));
        set_text(&self.subtitle_label, subtitle);
        set_text(&self.granted_text, granted_label);
        self.grant_button.set_variant(if primary_cta {
            Variant::Primary
        } else {
            Variant::Secondary
        });
        self.grant_button.configure(grant_label, None, None);
        self.granted_text.setHidden(!granted);
        self.grant_button.set_hidden(granted);
    }
}

/// Checklist asking for Screen Recording and Accessibility.
pub struct PermissionsBanner {
    /// The banner view.
    pub view: Retained<ThemedView>,
    header_title: Retained<NSTextField>,
    screen_row: PermissionRow,
    access_row: PermissionRow,
}

impl PermissionsBanner {
    /// Creates the banner; `on_request_permission` gets "screen" or "control".
    pub fn new(
        mtm: MainThreadMarker,
        on_request_permission: Rc<dyn Fn(&str)>,
    ) -> PermissionsBanner {
        let view = hub_theme::make_card(mtm, true, 16.0, false);
        let header_title = hub_theme::heading(mtm, "", 14.0, Weight::Semibold, &palette::text());
        let header_icon = hub_theme::make_symbol_view(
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
        let req = on_request_permission.clone();
        let screen_row = PermissionRow::new(mtm, Rc::new(move || req("screen")));
        let req = on_request_permission;
        let access_row = PermissionRow::new(mtm, Rc::new(move || req("control")));

        let header_row = hub_theme::hstack(
            mtm,
            &[&header_icon, &header_title],
            StackAlignment::CenterY,
            8.0,
        );
        let header_divider = hub_theme::make_divider(mtm, 0.5, 0.0);
        let divider = hub_theme::make_divider(mtm, 0.5, 26.0);
        let rows_stack = hub_theme::vstack(
            mtm,
            &[&screen_row.view, &divider, &access_row.view],
            StackAlignment::Width,
            0.0,
        );
        let main_stack = hub_theme::vstack(
            mtm,
            &[&header_row, &header_divider, &rows_stack],
            StackAlignment::Width,
            10.0,
        );
        main_stack.setCustomSpacing_afterView(2.0, &header_divider);
        view.addSubview(&main_stack);
        main_stack.pin_edges(&view, 14.0, 18.0, 6.0, 18.0);
        PermissionsBanner {
            view,
            header_title,
            screen_row,
            access_row,
        }
    }

    /// Updates texts and granted states.
    pub fn update(&self, state: &HubState, lang: &AppLanguage) {
        set_text(&self.header_title, &lang.t("perm.title"));
        self.screen_row.update(
            &lang.t("perm.screenName"),
            &lang.t("perm.screenDesc"),
            state.screen_recording,
            !state.screen_recording,
            &lang.t("perm.granted"),
            &lang.t("perm.grant"),
        );
        self.access_row.update(
            &lang.t("perm.accessibilityName"),
            &lang.t("perm.accessibilityDesc"),
            state.accessibility,
            state.screen_recording && !state.accessibility,
            &lang.t("perm.granted"),
            &lang.t("perm.grant"),
        );
    }
}

/// Which subtitle line a peer row shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtitleMode {
    /// Dot + status text.
    Status,
    /// Amber relay bars + "DERP" + help icon.
    Relay,
    /// Signal bars + latency.
    Direct,
}

/// Texts computed for a peer row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerSubtitle {
    /// Main status text.
    pub base: String,
    /// Text of the relay line.
    pub relay_text: String,
    /// Connection is relayed.
    pub is_relayed: bool,
    /// This Mac is viewing the peer.
    pub is_viewing: bool,
}

/// Computes the subtitle texts of a peer row.
pub fn peer_subtitle(
    peer: &DesktopPeer,
    incoming: bool,
    lang: &AppLanguage,
    now: SystemTime,
) -> PeerSubtitle {
    let is_viewing = peer.available && peer.viewing && !incoming;
    let is_relayed = peer
        .network_path
        .as_deref()
        .is_some_and(|p| p.starts_with("relay:"));
    let relay_region = if is_relayed {
        peer.network_path
            .as_deref()
            .map(|p| p[6..].trim().to_string())
            .unwrap_or_default()
    } else {
        String::new()
    };
    let relay_tag = if relay_region.is_empty() {
        "DERP".to_string()
    } else {
        format!("DERP ({relay_region})")
    };
    let base = if incoming {
        lang.t("devices.controlling")
    } else if !peer.available {
        match peer.last_seen {
            Some(last) => format!(
                "{} · {}",
                lang.t("devices.offline"),
                lang.relative_time(last, now)
            ),
            None => lang.t("devices.offline"),
        }
    } else if is_viewing {
        match peer.latency_ms {
            Some(ms) => format!("{} · {} ms", lang.t("devices.connected"), ms),
            None => lang.t("devices.connected"),
        }
    } else if let Some(ms) = peer.latency_ms {
        format!("{ms} ms")
    } else if is_relayed {
        String::new()
    } else {
        lang.t("devices.online")
    };
    let relay_text = if base.is_empty() {
        relay_tag
    } else {
        format!("{base} · {relay_tag}")
    };
    PeerSubtitle {
        base,
        relay_text,
        is_relayed,
        is_viewing,
    }
}

/// Per-peer state passed to a row.
#[derive(Clone, Debug, Default)]
pub struct PeerRowState {
    /// Peer controls this Mac.
    pub incoming: bool,
    /// Viewer is being opened.
    pub is_connecting: bool,
    /// Wake is being sent.
    pub is_waking: bool,
    /// Feedback of the last wake.
    pub wake_feedback: Option<WakeFeedback>,
    /// URL just copied.
    pub copied_url: bool,
}

struct PeerRowInner {
    current_peer: RefCell<DesktopPeer>,
    last_stable_width_lang: RefCell<Option<String>>,
}

/// Peer callbacks of a row.
pub struct PeerRowActions {
    /// Connect / Show.
    pub on_connect: Rc<dyn Fn(&DesktopPeer)>,
    /// Wake.
    pub on_wake: Rc<dyn Fn(&DesktopPeer)>,
    /// Name clicked: copy URL.
    pub on_copy_url: Rc<dyn Fn(&DesktopPeer)>,
    /// Relay help clicked.
    pub on_open_troubleshooting: Rc<dyn Fn()>,
}

/// One device of the "My Devices" list.
pub struct PeerRow {
    /// Row view.
    pub view: Retained<NSView>,
    inner: Rc<PeerRowInner>,
    badge: IconBadge,
    name_label: Retained<NSTextField>,
    status_dot: Retained<ThemedView>,
    name_button: Retained<HubActionControl>,
    status_label: Retained<NSTextField>,
    status_subtitle_stack: Retained<NSStackView>,
    relay_bars: Retained<CustomDrawView>,
    relay_label: Retained<NSTextField>,
    relay_subtitle_button: Retained<HubActionControl>,
    direct_bars: Retained<CustomDrawView>,
    direct_label: Retained<NSTextField>,
    direct_subtitle_stack: Retained<NSStackView>,
    connect_button: ModernButton,
    wake_button: ModernButton,
}

impl PeerRow {
    /// Creates a row and fills it.
    pub fn new(
        mtm: MainThreadMarker,
        peer: &DesktopPeer,
        row_state: &PeerRowState,
        actions: PeerRowActions,
    ) -> PeerRow {
        let lang = AppLanguage::shared();
        let inner = Rc::new(PeerRowInner {
            current_peer: RefCell::new(peer.clone()),
            last_stable_width_lang: RefCell::new(None),
        });
        let badge = IconBadge::new(
            mtm,
            36.0,
            18.0,
            LAPTOP_SYMBOL,
            15.0,
            Weight::Medium,
            if peer.available {
                Tone::Accent
            } else {
                Tone::Muted
            },
        );
        let name_label =
            hub_theme::label(mtm, &peer.name, 14.0, Weight::Semibold, &palette::text());
        let status_dot = hub_theme::make_dot(mtm, 6.0, palette::accent());
        let status_label = hub_theme::label(mtm, "", 12.0, Weight::Regular, &palette::secondary());
        let status_subtitle_stack = hub_theme::hstack(
            mtm,
            &[&status_dot, &status_label],
            StackAlignment::CenterY,
            5.0,
        );

        let relay_bars = make_signal_bars_view(mtm, true, peer.latency_ms);
        let relay_label = hub_theme::label(mtm, "DERP", 12.0, Weight::Regular, &palette::amber());
        let q_icon = hub_theme::make_symbol_view(
            mtm,
            "info.circle",
            11.0,
            Weight::Medium,
            &palette::amber(),
        );
        q_icon.setContentHuggingPriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );
        q_icon.setContentCompressionResistancePriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );
        let relay_subtitle_button = HubActionControl::new(mtm);
        relay_subtitle_button.setTranslatesAutoresizingMaskIntoConstraints(false);
        relay_subtitle_button.set_focus_ring_corner_radius(4.0);
        relay_subtitle_button.set_pointing_hand_cursor(true);
        relay_subtitle_button.set_on_click(Some(actions.on_open_troubleshooting.clone()));
        let relay_stack = hub_theme::hstack(
            mtm,
            &[&relay_bars, &relay_label, &q_icon],
            StackAlignment::CenterY,
            5.0,
        );
        relay_subtitle_button.addSubview(&relay_stack);
        relay_stack.pin_edges_inset(&relay_subtitle_button, 0.0);

        let direct_bars = make_signal_bars_view(mtm, false, peer.latency_ms);
        let direct_label = hub_theme::label(mtm, "", 12.0, Weight::Regular, &palette::secondary());
        let direct_subtitle_stack = hub_theme::hstack(
            mtm,
            &[&direct_bars, &direct_label],
            StackAlignment::CenterY,
            5.0,
        );

        let connect_button = ModernButton::new(
            mtm,
            Variant::Primary,
            true,
            Some(ACTION_PILL_MIN_WIDTH),
            &lang.t("devices.connect"),
            None,
            None,
        );
        let wake_button = ModernButton::new(
            mtm,
            Variant::Secondary,
            true,
            Some(ACTION_PILL_MIN_WIDTH),
            &lang.t("devices.wake"),
            None,
            None,
        );

        let view = NSView::new(mtm);
        view.setTranslatesAutoresizingMaskIntoConstraints(false);
        name_label.setContentCompressionResistancePriority_forOrientation(
            DEFAULT_LOW,
            NSLayoutConstraintOrientation::Horizontal,
        );
        let name_button = HubActionControl::new(mtm);
        name_button.setTranslatesAutoresizingMaskIntoConstraints(false);
        name_button.set_focus_ring_corner_radius(4.0);
        name_button.addSubview(&name_label);
        name_label.pin_edges_inset(&name_button, 0.0);

        let weak: RcWeak<PeerRowInner> = Rc::downgrade(&inner);
        let copy = actions.on_copy_url.clone();
        name_button.set_on_click(Some(Rc::new(move || {
            if let Some(inner) = weak.upgrade() {
                let peer = inner.current_peer.borrow().clone();
                copy(&peer);
            }
        })));
        let weak: RcWeak<PeerRowInner> = Rc::downgrade(&inner);
        let connect = actions.on_connect.clone();
        connect_button.set_on_click(Some(Rc::new(move || {
            if let Some(inner) = weak.upgrade() {
                let peer = inner.current_peer.borrow().clone();
                connect(&peer);
            }
        })));
        let weak: RcWeak<PeerRowInner> = Rc::downgrade(&inner);
        let wake = actions.on_wake.clone();
        wake_button.set_on_click(Some(Rc::new(move || {
            if let Some(inner) = weak.upgrade() {
                let peer = inner.current_peer.borrow().clone();
                wake(&peer);
            }
        })));

        let text_stack = hub_theme::vstack(
            mtm,
            &[
                &name_button,
                &status_subtitle_stack,
                &relay_subtitle_button,
                &direct_subtitle_stack,
            ],
            StackAlignment::Leading,
            2.0,
        );
        let spacer = hub_theme::make_spacer(mtm, 0.0, 1.0);
        let row = hub_theme::hstack(
            mtm,
            &[
                &badge.view,
                &text_stack,
                &spacer,
                &connect_button.control,
                &wake_button.control,
            ],
            StackAlignment::CenterY,
            12.0,
        );
        view.addSubview(&row);
        row.pin_edges_hv(&view, 18.0, 12.0);

        let this = PeerRow {
            view,
            inner,
            badge,
            name_label,
            status_dot,
            name_button,
            status_label,
            status_subtitle_stack,
            relay_bars,
            relay_label,
            relay_subtitle_button,
            direct_bars,
            direct_label,
            direct_subtitle_stack,
            connect_button,
            wake_button,
        };
        this.update(peer, row_state, &lang);
        this
    }

    /// Connect / Show button.
    pub fn connect_button(&self) -> &ModernButton {
        &self.connect_button
    }

    /// Wake button.
    pub fn wake_button(&self) -> &ModernButton {
        &self.wake_button
    }

    /// Refreshes the row for new peer data.
    pub fn update(&self, peer: &DesktopPeer, rs: &PeerRowState, lang: &AppLanguage) {
        *self.inner.current_peer.borrow_mut() = peer.clone();
        let sub = peer_subtitle(peer, rs.incoming, lang, SystemTime::now());

        self.badge.configure(
            device_symbol(peer.device_type.as_deref().unwrap_or("")),
            if peer.available {
                Tone::Accent
            } else {
                Tone::Muted
            },
        );
        set_text(&self.name_label, &peer.name);
        self.name_button.setEnabled(peer.url.is_some());
        self.name_button
            .set_pointing_hand_cursor(peer.url.is_some());
        set_tooltip(&self.name_button, peer.url.as_deref());
        self.name_button
            .set_accessibility_label_text(Some(&peer.name));

        let mode;
        let mut status_tooltip: Option<String> = None;
        if rs.copied_url {
            self.status_dot.set_style(Style::fill(palette::mint(), 1.0));
            self.status_label.setTextColor(Some(&palette::mint()));
            set_text(&self.status_label, &lang.t("share.copied"));
            mode = SubtitleMode::Status;
        } else if let (false, Some(fb)) = (peer.available, &rs.wake_feedback) {
            let color = if fb.is_error {
                palette::amber()
            } else {
                palette::mint()
            };
            self.status_dot.set_style(Style::fill(color.clone(), 1.0));
            self.status_label.setTextColor(Some(&color));
            set_text(&self.status_label, &fb.message);
            status_tooltip = Some(fb.detail.clone().unwrap_or_else(|| fb.message.clone()));
            mode = SubtitleMode::Status;
        } else if rs.incoming || !peer.available {
            let dot = if rs.incoming {
                palette::accent()
            } else {
                palette::faint()
            };
            self.status_dot.set_style(Style::fill(dot, 1.0));
            self.status_label.setTextColor(Some(&palette::secondary()));
            set_text(&self.status_label, &sub.base);
            mode = SubtitleMode::Status;
        } else if sub.is_relayed {
            self.relay_bars.set_content(DrawContent::SignalBars {
                active: layout::signal_bar_count(true, peer.latency_ms),
                is_relayed: true,
            });
            set_text(&self.relay_label, &sub.relay_text);
            self.relay_subtitle_button
                .set_accessibility_label_text(Some(&sub.relay_text));
            mode = SubtitleMode::Relay;
        } else {
            self.direct_bars.set_content(DrawContent::SignalBars {
                active: layout::signal_bar_count(false, peer.latency_ms),
                is_relayed: false,
            });
            self.direct_label.setTextColor(Some(&*if sub.is_viewing {
                palette::mint()
            } else {
                palette::secondary()
            }));
            set_text(&self.direct_label, &sub.base);
            mode = SubtitleMode::Direct;
        }
        set_tooltip(&self.status_label, status_tooltip.as_deref());
        self.status_subtitle_stack
            .setHidden(mode != SubtitleMode::Status);
        self.relay_subtitle_button
            .setHidden(mode != SubtitleMode::Relay);
        self.direct_subtitle_stack
            .setHidden(mode != SubtitleMode::Direct);

        let code = lang.resolved_code();
        let needs_width =
            self.inner.last_stable_width_lang.borrow().as_deref() != Some(code.as_str());
        if needs_width {
            *self.inner.last_stable_width_lang.borrow_mut() = Some(code);
            let titles = [
                lang.t("devices.connect"),
                lang.t("devices.show"),
                lang.t("devices.wake"),
            ];
            let unified =
                self.connect_button
                    .set_stable_width(&titles, &[], &[], ACTION_PILL_MIN_WIDTH);
            self.wake_button
                .set_stable_width(&titles, &[], &[], unified);
        }

        let show_wake = !peer.available && peer.can_wake();
        self.connect_button.set_hidden(!peer.available);
        self.wake_button.set_hidden(!show_wake);
        if peer.available {
            self.connect_button.set_variant(if sub.is_viewing {
                Variant::Secondary
            } else {
                Variant::Primary
            });
            self.connect_button.configure(
                &lang.t(if sub.is_viewing {
                    "devices.show"
                } else {
                    "devices.connect"
                }),
                None,
                None,
            );
            self.connect_button.set_loading(rs.is_connecting);
            self.connect_button.set_enabled(!rs.is_connecting);
        } else if show_wake {
            self.wake_button
                .configure(&lang.t("devices.wake"), None, None);
            self.wake_button.set_loading(rs.is_waking);
            self.wake_button.set_enabled(!rs.is_waking);
        }
    }
}
