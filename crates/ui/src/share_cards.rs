//! QR badge, port editor popover and the Tailscale and Direct share cards.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak as RcWeak};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::MainThreadOnly;
use objc2_app_kit::{
    NSColor, NSControlSize, NSControlStateValueOff, NSControlStateValueOn, NSImageView,
    NSLayoutConstraint, NSLayoutConstraintOrientation, NSMenu, NSMenuItem, NSPopover,
    NSPopoverBehavior, NSStackView, NSSwitch, NSTextField, NSTextFieldBezelStyle, NSView,
    NSViewController, NSWorkspace,
};
use objc2_core_foundation::{CFRetained, CGRect};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGColor, CGColorSpace, CGContext, CGImage,
    CGImageAlphaInfo, CGLineJoin, CGMutablePath, CGPath,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRectEdge, NSString, NSURL};
use objc2_quartz_core::{kCAFilterLinear, kCAFilterTrilinear, kCAGravityResizeAspect};

use crate::components::{hub_theme, PinExt, StackAlignment, Weight, DEFAULT_LOW, REQUIRED};
use crate::controls::{
    cg, ActionTarget, HubActionControl, IconBadge, ModernButton, Style, ThemedView, Tone, Variant,
};
use crate::language::AppLanguage;
use crate::layout::{self, OuterCorner, QR_BADGE_SIZE, QR_CANVAS_SIZE, QR_PLATE_INSET};
use crate::model::{
    is_simple_tailscale_prerequisite, AiCopyTarget, DirectNetworkInterface, Done, HubState,
    QrEncoder, QrMatrix, DEFAULT_DIRECT_PORT, LOCAL_PORT, REMOTE_PORT,
};
use crate::palette;

/// Admin console page where HTTPS certificates are enabled.
pub const TAILSCALE_DNS_CONSOLE_URL: &str = "https://login.tailscale.com/admin/dns";

fn set_text(label: &NSTextField, text: &str) {
    label.setStringValue(&NSString::from_str(text));
}

/// Opens `url` with the default handler.
pub fn open_url(url: &str) {
    if let Some(u) = NSURL::URLWithString(&NSString::from_str(url)) {
        NSWorkspace::sharedWorkspace().openURL(&u);
    }
}

fn one_corner_path(
    rect: (f64, f64, f64, f64),
    corner: OuterCorner,
    radius: f64,
) -> CFRetained<CGMutablePath> {
    let (x, y, w, h) = rect;
    let (min_x, min_y, max_x, max_y) = (x, y, x + w, y + h);
    let tl = if corner == OuterCorner::TopLeft {
        radius
    } else {
        0.0
    };
    let tr = if corner == OuterCorner::TopRight {
        radius
    } else {
        0.0
    };
    let bl = if corner == OuterCorner::BottomLeft {
        radius
    } else {
        0.0
    };
    let p = CGMutablePath::new();
    // SAFETY: a null transform pointer is allowed; the path is valid.
    unsafe {
        CGMutablePath::move_to_point(Some(&p), std::ptr::null(), min_x + tl, max_y);
        CGMutablePath::add_arc_to_point(Some(&p), std::ptr::null(), max_x, max_y, max_x, min_y, tr);
        CGMutablePath::add_arc_to_point(
            Some(&p),
            std::ptr::null(),
            max_x,
            min_y,
            min_x,
            min_y,
            0.0,
        );
        CGMutablePath::add_arc_to_point(Some(&p), std::ptr::null(), min_x, min_y, min_x, max_y, bl);
        CGMutablePath::add_arc_to_point(Some(&p), std::ptr::null(), min_x, max_y, max_x, max_y, tl);
    }
    CGMutablePath::close_subpath(Some(&p));
    p
}

/// Renders `matrix` as a 352x352 QR bitmap with rounded outer finder corners.
pub fn make_qr_image(matrix: &QrMatrix) -> Option<CFRetained<CGImage>> {
    let n = matrix.size;
    if n < 21 || matrix.modules.len() != n * n {
        return None;
    }
    let (min_x, min_y, q) = layout::qr_crop(n, |x, y| matrix.get(x, y))?;
    let side = QR_CANVAS_SIZE as usize;
    let space = CGColorSpace::new_device_rgb()?;
    // SAFETY: a null data pointer lets CoreGraphics allocate the bitmap.
    let ctx = unsafe {
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            side,
            side,
            8,
            0,
            Some(&space),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }?;
    let c = Some(&*ctx);
    CGContext::set_allows_antialiasing(c, true);
    CGContext::set_should_antialias(c, true);
    let fg = CGColor::new_srgb(0.063, 0.059, 0.133, 1.0);
    CGContext::set_fill_color_with_color(c, Some(&fg));
    CGContext::set_stroke_color_with_color(c, Some(&fg));

    for y in 0..q {
        for x in 0..q {
            if layout::qr_is_finder(x, y, q) {
                continue;
            }
            if matrix.get(min_x + x, min_y + y) {
                let (rx, ry, rw, rh) = layout::qr_module_rect(x, y, q);
                CGContext::fill_rect(
                    c,
                    CGRect::new(
                        objc2_core_foundation::CGPoint::new(rx, ry),
                        objc2_core_foundation::CGSize::new(rw, rh),
                    ),
                );
            }
        }
    }

    let m = QR_CANVAS_SIZE / q as f64;
    CGContext::set_line_join(c, CGLineJoin::Miter);
    for (fx, fy, corner) in layout::qr_finders(q) {
        let (ring, core) = layout::qr_finder_rects(fx, fy, q);
        CGContext::set_line_width(c, m);
        let ring_path = one_corner_path(ring, corner, 2.0 * m);
        CGContext::add_path(c, Some(as_path(&ring_path)));
        CGContext::stroke_path(c);
        let core_path = one_corner_path(core, corner, m);
        CGContext::add_path(c, Some(as_path(&core_path)));
        CGContext::fill_path(c);
    }
    CGBitmapContextCreateImage(c)
}

fn as_path(p: &CGMutablePath) -> &CGPath {
    p
}

/// Layer-backed view that shows an image crisply scaled.
pub fn make_crisp_view(mtm: MainThreadMarker) -> Retained<NSView> {
    let view = NSView::new(mtm);
    view.setWantsLayer(true);
    view.setTranslatesAutoresizingMaskIntoConstraints(false);
    if let Some(layer) = view.layer() {
        // SAFETY: reading immutable QuartzCore constants.
        unsafe {
            layer.setMagnificationFilter(kCAFilterLinear);
            layer.setMinificationFilter(kCAFilterTrilinear);
            layer.setContentsGravity(kCAGravityResizeAspect);
        }
    }
    view
}

/// Sets (or clears) the layer contents of a crisp view.
pub fn set_crisp_image(image: Option<&CGImage>, view: &NSView) {
    if let Some(layer) = view.layer() {
        // SAFETY: CGImage is a CF type, toll-free bridged to an Objective-C object, which is
        // what CALayer.contents expects.
        unsafe {
            let obj = image.map(|i| &*(i as *const CGImage as *const AnyObject));
            layer.setContents(obj);
        }
    }
}

/// QR code of a share URL on a rounded light plate.
pub struct QrCodeBadge {
    /// Badge view.
    pub view: Retained<ThemedView>,
    qr_view: Retained<NSView>,
    current_url: RefCell<Option<String>>,
    encoder: QrEncoder,
}

impl QrCodeBadge {
    /// Creates an empty badge; `encoder` turns a URL into a QR matrix.
    pub fn new(mtm: MainThreadMarker, encoder: QrEncoder) -> QrCodeBadge {
        let view = ThemedView::with_style(mtm, Style::fill(palette::qr_plate(), 1.0));
        let qr_view = make_crisp_view(mtm);
        view.pin_size(Some(QR_BADGE_SIZE), Some(QR_BADGE_SIZE));
        if let Some(layer) = view.layer() {
            layer.setCornerRadius(16.0);
            // SAFETY: reading an immutable QuartzCore constant.
            layer.setCornerCurve(unsafe { objc2_quartz_core::kCACornerCurveContinuous });
            layer.setBorderWidth(1.0);
        }
        view.addSubview(&qr_view);
        qr_view.pin_center(&view);
        let side = QR_BADGE_SIZE - 2.0 * QR_PLATE_INSET;
        qr_view.pin_size(Some(side), Some(side));
        view.set_on_appearance(Some(Rc::new(|plate: &ThemedView, dark: bool| {
            if let Some(layer) = plate.layer() {
                let border = if dark {
                    NSColor::clearColor()
                } else {
                    palette::hairline()
                };
                layer.setBorderColor(Some(&cg(&border)));
            }
        })));
        QrCodeBadge {
            view,
            qr_view,
            current_url: RefCell::new(None),
            encoder,
        }
    }

    /// Shows the QR for `url`, or hides the badge.
    pub fn update(&self, url: Option<&str>) {
        match url {
            Some(url) => {
                if self.current_url.borrow().as_deref() != Some(url) {
                    *self.current_url.borrow_mut() = Some(url.to_string());
                    let image = (self.encoder)(url).and_then(|m| make_qr_image(&m));
                    set_crisp_image(image.as_deref(), &self.qr_view);
                    self.view.setHidden(image.is_none());
                }
            }
            None => {
                *self.current_url.borrow_mut() = None;
                set_crisp_image(None, &self.qr_view);
                self.view.setHidden(true);
            }
        }
    }
}

/// Symbol of the copy-link buttons.
const COPY_SYMBOL: &str = "square.on.square";
/// Symbol of the direct network.
const DIRECT_SYMBOL: &str = "point.3.connected.trianglepath.dotted|network";

/// Secondary line of a share card; wraps onto up to three lines within `max_width`.
fn wrapping_subtitle(mtm: MainThreadMarker, max_width: f64) -> Retained<NSTextField> {
    let label = hub_theme::make_label(
        mtm,
        "",
        12.5,
        Weight::Regular,
        false,
        &palette::secondary(),
        false,
    );
    label.setMaximumNumberOfLines(3);
    label.setPreferredMaxLayoutWidth(max_width);
    label
}

/// Pill-shaped on/off control.
struct PillToggle {
    control: Retained<HubActionControl>,
    knob: Retained<ThemedView>,
    knob_leading: Retained<NSLayoutConstraint>,
}

impl PillToggle {
    const WIDTH: f64 = 40.0;
    const HEIGHT: f64 = 24.0;
    const KNOB: f64 = 18.0;

    fn new(mtm: MainThreadMarker) -> PillToggle {
        let control = HubActionControl::new(mtm);
        control.setWantsLayer(true);
        control.setTranslatesAutoresizingMaskIntoConstraints(false);
        control.set_pill(true);
        // SAFETY: reading an immutable AppKit constant.
        control.set_accessibility_role(unsafe { objc2_app_kit::NSAccessibilityCheckBoxRole });
        control.set_accessibility_value_int(Some(0));
        control.pin_size(Some(Self::WIDTH), Some(Self::HEIGHT));
        control.setContentHuggingPriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );
        let knob = ThemedView::new(
            mtm,
            objc2_foundation::NSRect::ZERO,
            false,
            true,
            false,
            Style::fill(palette::secondary(), 1.0),
        );
        knob.pin_size(Some(Self::KNOB), Some(Self::KNOB));
        control.addSubview(&knob);
        let inset = (Self::HEIGHT - Self::KNOB) / 2.0;
        let knob_leading = knob
            .leadingAnchor()
            .constraintEqualToAnchor_constant(&control.leadingAnchor(), inset);
        knob_leading.setActive(true);
        knob.centerYAnchor()
            .constraintEqualToAnchor(&control.centerYAnchor())
            .setActive(true);
        control.set_on_appearance(Some(Rc::new(
            |ctrl: &HubActionControl, _dark: bool, _hovering: bool| {
                let Some(layer) = ctrl.layer() else { return };
                let track = if ctrl.accessibility_value_int() == Some(1) {
                    palette::accent()
                } else {
                    palette::raised_pressed()
                };
                layer.setBackgroundColor(Some(&cg(&track)));
            },
        )));
        PillToggle {
            control,
            knob,
            knob_leading,
        }
    }

    fn is_on(&self) -> bool {
        self.control.accessibility_value_int() == Some(1)
    }

    fn set_on(&self, on: bool) {
        self.control
            .set_accessibility_value_int(Some(if on { 1 } else { 0 }));
        let inset = (Self::HEIGHT - Self::KNOB) / 2.0;
        self.knob_leading.setConstant(if on {
            Self::WIDTH - Self::KNOB - inset
        } else {
            inset
        });
        self.knob.set_style(Style::fill(
            if on {
                palette::on_accent()
            } else {
                palette::secondary()
            },
            1.0,
        ));
        self.control.refresh_appearance();
    }
}

fn configure_share_copy_button(button: &ModernButton, copied: bool, lang: &AppLanguage) {
    button.set_variant(if copied {
        Variant::Success
    } else {
        Variant::Primary
    });
    button.set_stable_width(
        &[lang.t("share.copyLink"), lang.t("share.copied")],
        &[COPY_SYMBOL, "checkmark"],
        &[],
        0.0,
    );
    button.configure(
        &if copied {
            lang.t("share.copied")
        } else {
            lang.t("share.copyLink")
        },
        Some(if copied { "checkmark" } else { COPY_SYMBOL }),
        None,
    );
}

/// Shows "Copy for AI" or "Copied" on an AI troubleshooting button.
pub fn configure_ai_copy_button(button: &ModernButton, copied: bool, lang: &AppLanguage) {
    button.set_variant(if copied {
        Variant::Success
    } else {
        Variant::Secondary
    });
    button.configure(
        &if copied {
            lang.t("ai.copied")
        } else {
            lang.t("ai.copy")
        },
        Some(if copied { "checkmark" } else { "sparkles" }),
        None,
    );
}

/// Parses a port typed in the editor; `None` when invalid or reserved.
pub fn validate_port(text: &str) -> Option<u16> {
    let num: i64 = text.trim().parse().ok()?;
    if !(1024..=65535).contains(&num) || num == LOCAL_PORT as i64 || num == REMOTE_PORT as i64 {
        return None;
    }
    Some(num as u16)
}

type ApplyPort = Rc<dyn Fn(u16, Done<Option<String>>)>;

/// Content of the port editor popover.
pub struct PortEditor {
    /// Controller hosting the editor view.
    pub controller: Retained<NSViewController>,
    me: RcWeak<PortEditor>,
    view: Retained<NSView>,
    text_field: Retained<NSTextField>,
    apply_button: ModernButton,
    footnote_label: Retained<NSTextField>,
    is_applying: Cell<bool>,
    apply_gen: Cell<u64>,
    on_apply_port: ApplyPort,
    on_dismiss: Rc<dyn Fn()>,
    _target: Retained<ActionTarget>,
}

impl PortEditor {
    /// Builds the editor.
    pub fn new(
        mtm: MainThreadMarker,
        initial_port: u16,
        on_apply_port: ApplyPort,
        on_dismiss: Rc<dyn Fn()>,
    ) -> Rc<PortEditor> {
        let lang = AppLanguage::shared();
        Rc::new_cyclic(|me: &RcWeak<PortEditor>| {
            let container = NSView::new(mtm);
            container.setTranslatesAutoresizingMaskIntoConstraints(false);
            let title_label = hub_theme::heading(
                mtm,
                &lang.t("direct.portTitle"),
                13.0,
                Weight::Semibold,
                &palette::text(),
            );

            let text_field = NSTextField::new(mtm);
            text_field.setTranslatesAutoresizingMaskIntoConstraints(false);
            text_field.setBezelStyle(NSTextFieldBezelStyle::RoundedBezel);
            text_field.setFont(Some(&hub_theme::digits_font(12.5, Weight::Regular)));
            text_field
                .setPlaceholderString(Some(&NSString::from_str(&DEFAULT_DIRECT_PORT.to_string())));
            text_field.setStringValue(&NSString::from_str(&initial_port.to_string()));
            let weak = me.clone();
            let target = ActionTarget::new(mtm, move |_| {
                if let Some(this) = weak.upgrade() {
                    this.submit_draft();
                }
            });
            target.attach(&text_field);
            if let Some(cell) = text_field.cell() {
                cell.setSendsActionOnEndEditing(false);
            }
            text_field.pin_size(Some(96.0), None);

            let apply_button = ModernButton::new(mtm, Variant::Primary, true, None, "", None, None);
            apply_button.configure(&lang.t("direct.portApply"), None, None);
            let weak = me.clone();
            apply_button.set_on_click(Some(Rc::new(move || {
                if let Some(this) = weak.upgrade() {
                    this.submit_draft();
                }
            })));

            let input_row = hub_theme::hstack(
                mtm,
                &[&text_field, &apply_button.control],
                StackAlignment::CenterY,
                8.0,
            );
            let footnote_label = hub_theme::make_label(
                mtm,
                &lang.t("direct.portHint"),
                11.0,
                Weight::Regular,
                false,
                &palette::secondary(),
                false,
            );
            footnote_label.setPreferredMaxLayoutWidth(196.0);

            let stack = hub_theme::vstack(
                mtm,
                &[&title_label, &input_row, &footnote_label],
                StackAlignment::Leading,
                10.0,
            );
            container.addSubview(&stack);
            container.pin_size(Some(224.0), None);
            stack.pin_edges_inset(&container, 14.0);

            let controller = NSViewController::new(mtm);
            controller.setView(&container);
            PortEditor {
                controller,
                me: me.clone(),
                view: container,
                text_field,
                apply_button,
                footnote_label,
                is_applying: Cell::new(false),
                apply_gen: Cell::new(0),
                on_apply_port,
                on_dismiss,
                _target: target,
            }
        })
    }

    /// Cancels a pending apply (the popover is going away).
    pub fn cancel(&self) {
        self.apply_gen.set(self.apply_gen.get() + 1);
    }

    /// Shows an error under the field, or the hint when `None`.
    pub fn set_error(&self, message: Option<&str>) {
        match message {
            Some(m) => {
                set_text(&self.footnote_label, m);
                self.footnote_label.setTextColor(Some(&palette::amber()));
            }
            None => {
                set_text(
                    &self.footnote_label,
                    &AppLanguage::shared().t("direct.portHint"),
                );
                self.footnote_label
                    .setTextColor(Some(&palette::secondary()));
            }
        }
    }

    /// Validates the typed port and applies it.
    pub fn submit_draft(&self) {
        if self.is_applying.get() {
            return;
        }
        let lang = AppLanguage::shared();
        let Some(port) = validate_port(&self.text_field.stringValue().to_string()) else {
            self.set_error(Some(&lang.t("direct.portInvalid")));
            return;
        };
        self.is_applying.set(true);
        self.apply_button.set_enabled(false);
        self.cancel();
        let gen = self.apply_gen.get();
        let weak = self.me.clone();
        (self.on_apply_port)(
            port,
            Box::new(move |err| {
                let Some(this) = weak.upgrade() else { return };
                this.is_applying.set(false);
                this.apply_button.set_enabled(true);
                if this.apply_gen.get() != gen || this.view.window().is_none() {
                    return;
                }
                match err {
                    Some(e) => this.set_error(Some(&e)),
                    None => {
                        this.set_error(None);
                        (this.on_dismiss)();
                    }
                }
            }),
        );
    }
}

/// Card sharing the Tailscale URL.
pub struct TailscaleShareCard {
    /// Card view.
    pub view: Retained<NSView>,
    device_name_label: Retained<NSTextField>,
    subtitle_label: Retained<NSTextField>,
    address_well: Retained<ThemedView>,
    address_label: Retained<NSTextField>,
    console_button: ModernButton,
    ai_copy_button: ModernButton,
    copy_button: ModernButton,
    qr_badge: QrCodeBadge,
}

impl TailscaleShareCard {
    /// Builds the card; `local_device_type` picks the desktop or laptop icon.
    pub fn new(
        mtm: MainThreadMarker,
        local_device_type: &str,
        encoder: QrEncoder,
    ) -> TailscaleShareCard {
        let lang = AppLanguage::shared();
        let device_icon = hub_theme::make_symbol_view(
            mtm,
            crate::components::device_symbol(local_device_type),
            14.0,
            Weight::Semibold,
            &palette::accent(),
        );
        device_icon.setContentHuggingPriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );
        device_icon.setContentCompressionResistancePriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );
        let view = NSView::new(mtm);
        view.setTranslatesAutoresizingMaskIntoConstraints(false);
        let device_name_label =
            hub_theme::heading(mtm, "", 17.0, Weight::Semibold, &palette::text());
        let subtitle_label = wrapping_subtitle(mtm, 284.0);
        let address_well = ThemedView::new(
            mtm,
            objc2_foundation::NSRect::ZERO,
            false,
            true,
            false,
            Style::fill(palette::raised(), 1.0),
        );
        let address_label = hub_theme::label(mtm, "", 12.0, Weight::Medium, &palette::text());
        address_label.setFont(Some(&hub_theme::digits_font(12.0, Weight::Medium)));
        address_label.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
        address_well.addSubview(&address_label);
        address_label.pin_edges_hv(&address_well, 11.0, 5.0);
        device_name_label.setContentCompressionResistancePriority_forOrientation(
            DEFAULT_LOW,
            NSLayoutConstraintOrientation::Horizontal,
        );
        subtitle_label.setContentCompressionResistancePriority_forOrientation(
            DEFAULT_LOW,
            NSLayoutConstraintOrientation::Horizontal,
        );
        let console_button = ModernButton::new(
            mtm,
            Variant::Secondary,
            true,
            None,
            &lang.t("tailscale.openConsole"),
            None,
            None,
        );
        let ai_copy_button = ModernButton::new(
            mtm,
            Variant::Secondary,
            true,
            None,
            &lang.t("ai.copy"),
            None,
            None,
        );
        let copy_button = ModernButton::new(mtm, Variant::Primary, false, None, "", None, None);
        let qr_badge = QrCodeBadge::new(mtm, encoder);

        let name_row = hub_theme::hstack(
            mtm,
            &[&device_icon, &device_name_label],
            StackAlignment::CenterY,
            7.0,
        );

        console_button.set_on_click(Some(Rc::new(|| open_url(TAILSCALE_DNS_CONSOLE_URL))));
        ai_copy_button.set_hidden(true);

        let text_stack = hub_theme::vstack(
            mtm,
            &[
                &name_row,
                &subtitle_label,
                &address_well,
                &console_button.control,
                &ai_copy_button.control,
                &copy_button.control,
            ],
            StackAlignment::Leading,
            12.0,
        );
        text_stack.setCustomSpacing_afterView(3.0, &name_row);
        let spacer = hub_theme::make_spacer(mtm, 0.0, 1.0);
        let main_row = hub_theme::hstack(
            mtm,
            &[&qr_badge.view, &text_stack, &spacer],
            StackAlignment::CenterY,
            18.0,
        );
        view.addSubview(&main_row);
        main_row.pin_edges_inset(&view, 0.0);
        TailscaleShareCard {
            view,
            device_name_label,
            subtitle_label,
            address_well,
            address_label,
            console_button,
            ai_copy_button,
            copy_button,
            qr_badge,
        }
    }

    /// Copy Link handler.
    pub fn set_on_copy_link(&self, f: Option<Rc<dyn Fn()>>) {
        self.copy_button.set_on_click(f);
    }

    /// Copy for AI handler.
    pub fn set_on_copy_error_for_ai(&self, f: Option<Rc<dyn Fn()>>) {
        self.ai_copy_button.set_on_click(f);
    }

    /// Refreshes the card.
    pub fn update(&self, state: &HubState, lang: &AppLanguage) {
        let https_required = state
            .network_error
            .as_deref()
            .is_some_and(|e| e.contains("login.tailscale.com/admin/dns"));
        let show_ai = state
            .network_error
            .as_deref()
            .map(|e| !is_simple_tailscale_prerequisite(e))
            .unwrap_or(false);

        set_text(&self.device_name_label, &state.device_name);
        if let Some(error) = &state.network_error {
            let text = if https_required {
                lang.t("tailscale.httpsRequired")
            } else if show_ai {
                lang.t("ai.tailscaleFailed")
            } else {
                error.clone()
            };
            set_text(&self.subtitle_label, &text);
            self.subtitle_label.setTextColor(Some(&palette::amber()));
        } else if state.remote_url.is_some() {
            set_text(&self.subtitle_label, &lang.t("share.scanOrCopy"));
            self.subtitle_label
                .setTextColor(Some(&palette::secondary()));
        } else {
            set_text(&self.subtitle_label, &lang.t("share.connecting"));
            self.subtitle_label
                .setTextColor(Some(&palette::secondary()));
        }

        self.console_button.set_hidden(!https_required);
        if https_required {
            self.console_button.configure(
                &lang.t("tailscale.openConsole"),
                Some("arrow.up.forward"),
                None,
            );
        }

        self.ai_copy_button.set_hidden(!show_ai);
        if show_ai {
            configure_ai_copy_button(
                &self.ai_copy_button,
                state.ai_copied_target == Some(AiCopyTarget::Tailscale),
                lang,
            );
        }

        let has_url = state.remote_url.is_some();
        set_text(
            &self.address_label,
            state.remote_url.as_deref().unwrap_or(""),
        );
        self.address_well
            .setHidden(!has_url || state.network_error.is_some());
        self.copy_button.set_hidden(!has_url);
        if has_url {
            configure_share_copy_button(&self.copy_button, state.copied, lang);
        }
        self.qr_badge.update(state.remote_url.as_deref());
    }
}

/// Callbacks of the direct share card.
#[derive(Default)]
pub struct DirectCardCallbacks {
    /// Switch toggled.
    pub on_toggle_enabled: Option<Rc<dyn Fn(bool)>>,
    /// Interface picked.
    pub on_select_address: Option<Rc<dyn Fn(String)>>,
    /// Copy Link.
    pub on_copy_link: Option<Rc<dyn Fn()>>,
    /// Rotate token.
    pub on_rotate_token: Option<Rc<dyn Fn()>>,
    /// Apply a new port; completion gets an error message or `None`.
    pub on_set_port: Option<ApplyPort>,
}

/// Card for the direct (LAN / VPN) network.
pub struct DirectShareCard {
    /// Card view.
    pub view: Retained<NSView>,
    /// Port pill (opens the port editor).
    pub port_pill: Retained<HubActionControl>,
    me: RcWeak<DirectShareCard>,
    mtm: MainThreadMarker,
    icon_badge: IconBadge,
    title_label: Retained<NSTextField>,
    port_label: Retained<NSTextField>,
    subtitle_label: Retained<NSTextField>,
    enable_switch: Retained<NSSwitch>,
    enable_toggle: PillToggle,
    expanded_stack: Retained<NSStackView>,
    no_interface_label: Retained<NSTextField>,
    interface_picker: Retained<HubActionControl>,
    interface_label: Retained<NSTextField>,
    interface_chevron: Retained<NSImageView>,
    copy_button: ModernButton,
    rotate_button: ModernButton,
    ai_copy_button: ModernButton,
    ai_row: Retained<NSStackView>,
    qr_badge: QrCodeBadge,
    callbacks: RefCell<DirectCardCallbacks>,
    current_interfaces: RefCell<Vec<DirectNetworkInterface>>,
    selected_interface_address: RefCell<Option<String>>,
    current_port: Cell<u16>,
    port_popover: RefCell<Option<(Retained<NSPopover>, Rc<PortEditor>)>>,
    _switch_target: Retained<ActionTarget>,
    menu_target: Retained<ActionTarget>,
}

impl DirectShareCard {
    /// Builds the card.
    pub fn new(mtm: MainThreadMarker, encoder: QrEncoder) -> Rc<DirectShareCard> {
        let lang = AppLanguage::shared();
        Rc::new_cyclic(|me: &RcWeak<DirectShareCard>| {
            let view = NSView::new(mtm);
            view.setTranslatesAutoresizingMaskIntoConstraints(false);
            let icon_badge = IconBadge::new(
                mtm,
                36.0,
                18.0,
                DIRECT_SYMBOL,
                15.0,
                Weight::Medium,
                Tone::Accent,
            );
            let title_label = hub_theme::heading(mtm, "", 15.0, Weight::Semibold, &palette::text());
            let port_pill = HubActionControl::new(mtm);
            let port_label = hub_theme::label(mtm, "", 11.5, Weight::Medium, &palette::secondary());
            port_label.setFont(Some(&hub_theme::digits_font(11.5, Weight::Medium)));
            let subtitle_label = wrapping_subtitle(mtm, 300.0);
            let enable_switch = NSSwitch::new(mtm);

            port_pill.setWantsLayer(true);
            port_pill.setTranslatesAutoresizingMaskIntoConstraints(false);
            port_pill.set_pill(true);
            port_pill.set_tracks_hover(true);
            port_pill.set_accessibility_label_text(Some(&lang.t("direct.portTitle")));
            port_label.setContentCompressionResistancePriority_forOrientation(
                REQUIRED,
                NSLayoutConstraintOrientation::Horizontal,
            );
            port_pill.addSubview(&port_label);
            port_label.pin_edges_hv(&port_pill, 9.0, 3.0);
            port_pill.set_hover_label(Some(&port_label));
            port_pill.set_hover_fill(Some((palette::accent(), 0.14, 0.28)));
            let weak = me.clone();
            port_pill.set_on_click(Some(Rc::new(move || {
                if let Some(this) = weak.upgrade() {
                    this.toggle_port_popover();
                }
            })));

            let title_row = hub_theme::hstack(
                mtm,
                &[&title_label, &port_pill],
                StackAlignment::CenterY,
                6.0,
            );
            subtitle_label.setContentCompressionResistancePriority_forOrientation(
                DEFAULT_LOW,
                NSLayoutConstraintOrientation::Horizontal,
            );
            let header_text_stack = hub_theme::vstack(
                mtm,
                &[&title_row, &subtitle_label],
                StackAlignment::Leading,
                2.0,
            );

            enable_switch.setControlSize(NSControlSize::Small);
            enable_switch.setTranslatesAutoresizingMaskIntoConstraints(false);
            let enable_toggle = PillToggle::new(mtm);
            let weak = me.clone();
            enable_toggle.control.set_on_click(Some(Rc::new(move || {
                let Some(this) = weak.upgrade() else { return };
                let on = !this.enable_toggle.is_on();
                this.enable_toggle.set_on(on);
                this.enable_switch.setState(if on {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                });
                let cb = this.callbacks.borrow().on_toggle_enabled.clone();
                if let Some(cb) = cb {
                    cb(on);
                }
            })));
            let weak = me.clone();
            let switch_target = ActionTarget::new(mtm, move |sender| {
                let Some(this) = weak.upgrade() else { return };
                let on = sender
                    .and_then(|s| s.downcast_ref::<NSSwitch>())
                    .map(|s| s.state() == NSControlStateValueOn)
                    .unwrap_or(false);
                let cb = this.callbacks.borrow().on_toggle_enabled.clone();
                if let Some(cb) = cb {
                    cb(on);
                }
            });
            switch_target.attach(&enable_switch);

            let spacer = hub_theme::make_spacer(mtm, 8.0, DEFAULT_LOW);
            let top_row = hub_theme::hstack(
                mtm,
                &[
                    &icon_badge.view,
                    &header_text_stack,
                    &spacer,
                    &enable_toggle.control,
                ],
                StackAlignment::CenterY,
                12.0,
            );

            let interface_picker = HubActionControl::new(mtm);
            let interface_label =
                hub_theme::make_label(mtm, "", 12.5, Weight::Medium, true, &palette::text(), true);
            let interface_chevron = hub_theme::make_symbol_view(
                mtm,
                "chevron.down",
                10.0,
                Weight::Semibold,
                &palette::secondary(),
            );
            interface_picker.setWantsLayer(true);
            interface_picker.setTranslatesAutoresizingMaskIntoConstraints(false);
            interface_picker.set_tracks_hover(true);
            // SAFETY: reading an immutable AppKit constant.
            interface_picker
                .set_accessibility_role(unsafe { objc2_app_kit::NSAccessibilityPopUpButtonRole });
            if let Some(layer) = interface_picker.layer() {
                layer.setCornerRadius(12.0);
                // SAFETY: reading an immutable QuartzCore constant.
                layer.setCornerCurve(unsafe { objc2_quartz_core::kCACornerCurveContinuous });
                layer.setBorderWidth(1.0);
            }
            interface_picker.set_focus_ring_corner_radius(12.0);
            interface_label.setFont(Some(&hub_theme::digits_font(12.5, Weight::Medium)));
            interface_label.setContentCompressionResistancePriority_forOrientation(
                DEFAULT_LOW,
                NSLayoutConstraintOrientation::Horizontal,
            );
            interface_chevron.setContentHuggingPriority_forOrientation(
                REQUIRED,
                NSLayoutConstraintOrientation::Horizontal,
            );
            let picker_spacer = hub_theme::make_spacer(mtm, 8.0, 1.0);
            let picker_stack = hub_theme::hstack(
                mtm,
                &[&interface_label, &picker_spacer, &interface_chevron],
                StackAlignment::CenterY,
                6.0,
            );
            interface_picker.addSubview(&picker_stack);
            picker_stack.pin_edges_hv(&interface_picker, 13.0, 0.0);
            interface_picker
                .heightAnchor()
                .constraintEqualToConstant(34.0)
                .setActive(true);
            interface_picker.set_on_appearance(Some(Rc::new(
                |ctrl: &HubActionControl, _dark: bool, hovering: bool| {
                    let Some(layer) = ctrl.layer() else { return };
                    let bg = if hovering {
                        palette::raised_hover()
                    } else {
                        palette::raised()
                    };
                    layer.setBackgroundColor(Some(&cg(&bg)));
                    layer.setBorderColor(Some(&cg(&palette::hairline())));
                },
            )));
            let weak = me.clone();
            interface_picker.set_on_click(Some(Rc::new(move || {
                if let Some(this) = weak.upgrade() {
                    this.show_interface_menu();
                }
            })));

            let copy_button = ModernButton::new(mtm, Variant::Primary, false, None, "", None, None);
            let rotate_button = ModernButton::new(
                mtm,
                Variant::Icon,
                false,
                None,
                "",
                Some("arrow.triangle.2.circlepath"),
                None,
            );
            let ai_copy_button = ModernButton::new(
                mtm,
                Variant::Secondary,
                true,
                None,
                &lang.t("ai.copy"),
                None,
                None,
            );
            let weak = me.clone();
            copy_button.set_on_click(Some(Rc::new(move || {
                let Some(this) = weak.upgrade() else { return };
                let cb = this.callbacks.borrow().on_copy_link.clone();
                if let Some(cb) = cb {
                    cb();
                }
            })));
            copy_button
                .control
                .setContentHuggingPriority_forOrientation(
                    DEFAULT_LOW,
                    NSLayoutConstraintOrientation::Horizontal,
                );
            rotate_button
                .control
                .set_accessibility_label_text(Some(&lang.t("direct.rotateHelp")));
            rotate_button
                .control
                .setContentHuggingPriority_forOrientation(
                    REQUIRED,
                    NSLayoutConstraintOrientation::Horizontal,
                );
            let weak = me.clone();
            rotate_button.set_on_click(Some(Rc::new(move || {
                let Some(this) = weak.upgrade() else { return };
                let cb = this.callbacks.borrow().on_rotate_token.clone();
                if let Some(cb) = cb {
                    cb();
                }
            })));

            let no_interface_label =
                hub_theme::label(mtm, "", 12.0, Weight::Regular, &palette::secondary());
            let button_row = hub_theme::hstack(
                mtm,
                &[&copy_button.control, &rotate_button.control],
                StackAlignment::CenterY,
                8.0,
            );
            let left_controls = hub_theme::vstack(
                mtm,
                &[&no_interface_label, &interface_picker, &button_row],
                StackAlignment::Width,
                12.0,
            );
            left_controls.setHuggingPriority_forOrientation(
                DEFAULT_LOW,
                NSLayoutConstraintOrientation::Horizontal,
            );
            let qr_badge = QrCodeBadge::new(mtm, encoder);
            let body_row = hub_theme::hstack(
                mtm,
                &[&qr_badge.view, &left_controls],
                StackAlignment::CenterY,
                18.0,
            );
            body_row.setDistribution(objc2_app_kit::NSStackViewDistribution::Fill);

            let expanded_stack = hub_theme::vstack(mtm, &[], StackAlignment::Width, 16.0);
            expanded_stack.addArrangedSubview(&hub_theme::make_divider(mtm, 0.5, 0.0));
            expanded_stack.addArrangedSubview(&body_row);

            let ai_row = hub_theme::hstack(mtm, &[], StackAlignment::CenterY, 8.0);
            ai_row.addArrangedSubview(&ai_copy_button.control);
            ai_row.addArrangedSubview(&hub_theme::make_spacer(mtm, 0.0, 1.0));
            ai_row.setHidden(true);

            let root_stack = hub_theme::vstack(
                mtm,
                &[&top_row, &ai_row, &expanded_stack],
                StackAlignment::Width,
                14.0,
            );
            view.addSubview(&root_stack);
            root_stack.pin_edges_inset(&view, 0.0);

            let weak = me.clone();
            let menu_target = ActionTarget::new(mtm, move |sender| {
                let Some(this) = weak.upgrade() else { return };
                let Some(item) = sender.and_then(|s| s.downcast_ref::<NSMenuItem>()) else {
                    return;
                };
                let Some(obj) = item.representedObject() else {
                    return;
                };
                let Some(address) = obj.downcast_ref::<NSString>().map(|s| s.to_string()) else {
                    return;
                };
                let cb = this.callbacks.borrow().on_select_address.clone();
                if let Some(cb) = cb {
                    cb(address);
                }
            });

            DirectShareCard {
                view,
                port_pill,
                me: me.clone(),
                mtm,
                icon_badge,
                title_label,
                port_label,
                subtitle_label,
                enable_switch,
                enable_toggle,
                expanded_stack,
                no_interface_label,
                interface_picker,
                interface_label,
                interface_chevron,
                copy_button,
                rotate_button,
                ai_copy_button,
                ai_row,
                qr_badge,
                callbacks: RefCell::new(DirectCardCallbacks::default()),
                current_interfaces: RefCell::new(Vec::new()),
                selected_interface_address: RefCell::new(None),
                current_port: Cell::new(DEFAULT_DIRECT_PORT),
                port_popover: RefCell::new(None),
                _switch_target: switch_target,
                menu_target,
            }
        })
    }

    /// Installs the callbacks.
    pub fn set_callbacks(&self, callbacks: DirectCardCallbacks) {
        *self.callbacks.borrow_mut() = callbacks;
    }

    /// Copy for AI handler.
    pub fn set_on_copy_error_for_ai(&self, f: Option<Rc<dyn Fn()>>) {
        self.ai_copy_button.set_on_click(f);
    }

    /// Switch object that mirrors the enabled state; the card shows a pill toggle bound to it.
    pub fn enable_switch(&self) -> &NSSwitch {
        &self.enable_switch
    }

    /// True while the port popover is shown.
    pub fn is_port_popover_shown(&self) -> bool {
        self.port_popover
            .borrow()
            .as_ref()
            .is_some_and(|(p, _)| p.isShown())
    }

    /// Refreshes the card.
    pub fn update(&self, state: &HubState, lang: &AppLanguage) {
        set_text(&self.title_label, &lang.t("direct.title"));
        self.current_port.set(state.direct_port);
        set_text(&self.port_label, &format!(":{}", state.direct_port));
        self.port_pill.set_accessibility_label_text(Some(&format!(
            "{} :{}",
            lang.t("direct.portTitle"),
            state.direct_port
        )));
        self.port_pill
            .setToolTip(Some(&NSString::from_str(&lang.t("direct.portTooltip"))));
        self.port_pill.setHidden(!state.direct_enabled);
        self.icon_badge.configure(
            DIRECT_SYMBOL,
            if state.direct_enabled {
                Tone::Accent
            } else {
                Tone::Muted
            },
        );

        if state.direct_error.is_some() {
            set_text(&self.subtitle_label, &lang.t("ai.directFailed"));
            self.subtitle_label.setTextColor(Some(&palette::amber()));
            self.ai_row.setHidden(false);
            configure_ai_copy_button(
                &self.ai_copy_button,
                state.ai_copied_target == Some(AiCopyTarget::Direct),
                lang,
            );
        } else {
            self.ai_row.setHidden(true);
            let key = if state.direct_enabled {
                "direct.active"
            } else {
                "direct.inactive"
            };
            set_text(&self.subtitle_label, &lang.t(key));
            self.subtitle_label
                .setTextColor(Some(&palette::secondary()));
        }

        self.enable_switch.setState(if state.direct_enabled {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        self.enable_toggle.set_on(state.direct_enabled);
        self.enable_toggle
            .control
            .set_accessibility_label_text(Some(&lang.t("direct.title")));
        self.expanded_stack.setHidden(!state.direct_enabled);

        if !state.direct_enabled {
            self.close_port_popover();
            return;
        }

        *self.current_interfaces.borrow_mut() = state.direct_interfaces.clone();
        if state.direct_interfaces.is_empty() {
            set_text(&self.no_interface_label, &lang.t("direct.noInterface"));
            self.no_interface_label.setHidden(false);
            self.interface_picker.setHidden(true);
            *self.selected_interface_address.borrow_mut() = None;
        } else {
            self.no_interface_label.setHidden(true);
            self.interface_picker.setHidden(false);
            let selected = state
                .direct_interfaces
                .iter()
                .find(|i| i.address == state.selected_direct_address)
                .unwrap_or(&state.direct_interfaces[0]);
            *self.selected_interface_address.borrow_mut() = Some(selected.address.clone());
            set_text(&self.interface_label, &selected.label);
            self.interface_picker
                .set_accessibility_label_text(Some(&selected.label));
            self.interface_chevron
                .setHidden(state.direct_interfaces.len() <= 1);
        }

        let share_url = state.direct_share_url();
        configure_share_copy_button(&self.copy_button, state.direct_copied, lang);
        self.copy_button.set_enabled(share_url.is_some());
        let rotate_help = lang.t("direct.rotateHelp");
        self.rotate_button
            .control
            .setToolTip(Some(&NSString::from_str(&rotate_help)));
        self.rotate_button
            .control
            .set_accessibility_label_text(Some(&rotate_help));
        self.qr_badge.update(share_url.as_deref());
    }

    fn close_port_popover(&self) {
        let current = self.port_popover.borrow().clone();
        if let Some((popover, editor)) = current {
            editor.cancel();
            popover.close();
        }
    }

    fn show_interface_menu(&self) {
        let interfaces = self.current_interfaces.borrow().clone();
        if interfaces.is_empty() {
            return;
        }
        let selected = self.selected_interface_address.borrow().clone();
        let menu = NSMenu::new(self.mtm);
        for iface in &interfaces {
            // SAFETY: the action selector is implemented by the menu target, which this card retains.
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(self.mtm),
                    &NSString::from_str(&iface.label),
                    Some(ActionTarget::action()),
                    &NSString::from_str(""),
                )
            };
            // SAFETY: the target is retained by this card for as long as the menu can be shown.
            unsafe { item.setTarget(Some(&self.menu_target)) };
            let address = NSString::from_str(&iface.address);
            // SAFETY: an NSString is a valid represented object.
            unsafe { item.setRepresentedObject(Some(&address)) };
            item.setState(if Some(&iface.address) == selected.as_ref() {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
            menu.addItem(&item);
        }
        let b = self.interface_picker.bounds();
        menu.popUpMenuPositioningItem_atLocation_inView(
            None,
            NSPoint::new(0.0, b.origin.y + b.size.height + 4.0),
            Some(&self.interface_picker),
        );
    }

    /// Opens the port editor, or closes it when shown.
    pub fn toggle_port_popover(&self) {
        let current = self.port_popover.borrow().clone();
        if let Some((popover, editor)) = &current {
            if popover.isShown() {
                editor.cancel();
                popover.close();
                return;
            }
        }
        let popover = NSPopover::new(self.mtm);
        popover.setBehavior(NSPopoverBehavior::Transient);
        let weak_card = self.me.clone();
        let on_apply: ApplyPort = Rc::new(move |port, done| {
            let handler = weak_card
                .upgrade()
                .and_then(|c| c.callbacks.borrow().on_set_port.clone());
            match handler {
                Some(h) => h(port, done),
                None => done(None),
            }
        });
        let weak_popover = objc2::rc::Weak::from_retained(&popover);
        let on_dismiss: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(p) = weak_popover.load() {
                p.close();
            }
        });
        let editor = PortEditor::new(self.mtm, self.current_port.get(), on_apply, on_dismiss);
        popover.setContentViewController(Some(&editor.controller));
        popover.showRelativeToRect_ofView_preferredEdge(
            self.port_pill.bounds(),
            &self.port_pill,
            NSRectEdge::MaxY,
        );
        *self.port_popover.borrow_mut() = Some((popover, editor));
    }
}
