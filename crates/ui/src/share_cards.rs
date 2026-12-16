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

use crate::components::{skin, Anchoring, StackAlignment, Weight, PRIORITY_LOW, REQUIRED};
use crate::controls::{
    cg, ActionButton, ActionTarget, GlyphBadge, PaintedView, Style, TapControl, Tone, Variant,
};
use crate::language::UiLanguage;
use crate::layout::{self, CardCorner, QR_BADGE_SIZE, QR_CANVAS_SIZE, QR_PLATE_INSET};
use crate::model::{
    is_tailnet_setup_step, BriefTopic, Done, GateAddress, HomeState, QrEncoder, QrMatrix,
    GATE_DEFAULT_PORT, LOOPBACK_PORT, SERVE_PORT,
};
use crate::palette;

/// Admin console page where HTTPS certificates are enabled.
pub const TAILSCALE_DNS_CONSOLE_URL: &str = "https://login.tailscale.com/admin/dns";

fn set_text(label: &NSTextField, text: &str) {
    label.setStringValue(&NSString::from_str(text));
}

/// Opens `url` with the default handler.
pub fn open_link(url: &str) {
    if let Some(u) = NSURL::URLWithString(&NSString::from_str(url)) {
        NSWorkspace::sharedWorkspace().openURL(&u);
    }
}

fn corner_cut_path(
    rect: (f64, f64, f64, f64),
    corner: CardCorner,
    radius: f64,
) -> CFRetained<CGMutablePath> {
    let (x, y, w, h) = rect;
    let (min_x, min_y, max_x, max_y) = (x, y, x + w, y + h);
    let tl = if corner == CardCorner::TopLeft {
        radius
    } else {
        0.0
    };
    let tr = if corner == CardCorner::TopRight {
        radius
    } else {
        0.0
    };
    let bl = if corner == CardCorner::BottomLeft {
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
        let ring_path = corner_cut_path(ring, corner, 2.0 * m);
        CGContext::add_path(c, Some(as_path(&ring_path)));
        CGContext::stroke_path(c);
        let core_path = corner_cut_path(core, corner, m);
        CGContext::add_path(c, Some(as_path(&core_path)));
        CGContext::fill_path(c);
    }
    CGBitmapContextCreateImage(c)
}

fn as_path(p: &CGMutablePath) -> &CGPath {
    p
}

/// Layer-backed view that shows an image crisply scaled.
pub fn pixel_view(mtm: MainThreadMarker) -> Retained<NSView> {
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
pub fn show_pixels(image: Option<&CGImage>, view: &NSView) {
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
pub struct QrTile {
    /// Badge view.
    pub view: Retained<PaintedView>,
    qr_canvas: Retained<NSView>,
    shown_link: RefCell<Option<String>>,
    encoder: QrEncoder,
}

impl QrTile {
    /// Creates an empty badge; `encoder` turns a URL into a QR matrix.
    pub fn new(mtm: MainThreadMarker, encoder: QrEncoder) -> QrTile {
        let view = PaintedView::with_style(mtm, Style::fill(palette::qr_plate(), 1.0));
        let qr_canvas = pixel_view(mtm);
        view.fix_size(Some(QR_BADGE_SIZE), Some(QR_BADGE_SIZE));
        if let Some(layer) = view.layer() {
            layer.setCornerRadius(16.0);
            // SAFETY: reading an immutable QuartzCore constant.
            layer.setCornerCurve(unsafe { objc2_quartz_core::kCACornerCurveContinuous });
            layer.setBorderWidth(1.0);
        }
        view.addSubview(&qr_canvas);
        qr_canvas.center_in(&view);
        let side = QR_BADGE_SIZE - 2.0 * QR_PLATE_INSET;
        qr_canvas.fix_size(Some(side), Some(side));
        view.set_restyle_hook(Some(Rc::new(|plate: &PaintedView, dark: bool| {
            if let Some(layer) = plate.layer() {
                let border = if dark {
                    NSColor::clearColor()
                } else {
                    palette::hairline()
                };
                layer.setBorderColor(Some(&cg(&border)));
            }
        })));
        QrTile {
            view,
            qr_canvas,
            shown_link: RefCell::new(None),
            encoder,
        }
    }

    /// Shows the QR for `url`, or hides the badge.
    pub fn update(&self, url: Option<&str>) {
        match url {
            Some(url) => {
                if self.shown_link.borrow().as_deref() != Some(url) {
                    *self.shown_link.borrow_mut() = Some(url.to_string());
                    let image = (self.encoder)(url).and_then(|m| make_qr_image(&m));
                    show_pixels(image.as_deref(), &self.qr_canvas);
                    self.view.setHidden(image.is_none());
                }
            }
            None => {
                *self.shown_link.borrow_mut() = None;
                show_pixels(None, &self.qr_canvas);
                self.view.setHidden(true);
            }
        }
    }
}

/// Symbol of the copy-link buttons.
const COPY_SYMBOL: &str = "square.on.square";
/// Symbol of the direct network.
const GATE_SYMBOL: &str = "point.3.connected.trianglepath.dotted|network";

/// Secondary line of a share card; wraps onto up to three lines within `max_width`.
fn wrapping_subtitle(mtm: MainThreadMarker, max_width: f64) -> Retained<NSTextField> {
    let label = skin::text_label(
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
    control: Retained<TapControl>,
    knob: Retained<PaintedView>,
    knob_leading: Retained<NSLayoutConstraint>,
}

impl PillToggle {
    const WIDTH: f64 = 40.0;
    const HEIGHT: f64 = 24.0;
    const KNOB: f64 = 18.0;

    fn new(mtm: MainThreadMarker) -> PillToggle {
        let control = TapControl::new(mtm);
        control.setWantsLayer(true);
        control.setTranslatesAutoresizingMaskIntoConstraints(false);
        control.set_pill_shape(true);
        // SAFETY: reading an immutable AppKit constant.
        control.set_accessibility_role(unsafe { objc2_app_kit::NSAccessibilityCheckBoxRole });
        control.set_accessibility_value_int(Some(0));
        control.fix_size(Some(Self::WIDTH), Some(Self::HEIGHT));
        control.setContentHuggingPriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );
        let knob = PaintedView::new(
            mtm,
            objc2_foundation::NSRect::ZERO,
            false,
            true,
            false,
            Style::fill(palette::secondary(), 1.0),
        );
        knob.fix_size(Some(Self::KNOB), Some(Self::KNOB));
        control.addSubview(&knob);
        let inset = (Self::HEIGHT - Self::KNOB) / 2.0;
        let knob_leading = knob
            .leadingAnchor()
            .constraintEqualToAnchor_constant(&control.leadingAnchor(), inset);
        knob_leading.setActive(true);
        knob.centerYAnchor()
            .constraintEqualToAnchor(&control.centerYAnchor())
            .setActive(true);
        control.set_restyle_hook(Some(Rc::new(
            |ctrl: &TapControl, _dark: bool, _hovering: bool| {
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
        self.control.apply_skin();
    }
}

fn style_link_button(button: &ActionButton, copied: bool, lang: &UiLanguage) {
    button.set_variant(if copied {
        Variant::Success
    } else {
        Variant::Primary
    });
    button.reserve_width(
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
pub fn style_brief_button(button: &ActionButton, copied: bool, lang: &UiLanguage) {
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
    if !(1024..=65535).contains(&num) || num == LOOPBACK_PORT as i64 || num == SERVE_PORT as i64 {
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
    port_field: Retained<NSTextField>,
    save_button: ActionButton,
    hint_text: Retained<NSTextField>,
    save_running: Cell<bool>,
    apply_gen: Cell<u64>,
    port_saver: ApplyPort,
    close_action: Rc<dyn Fn()>,
    _target: Retained<ActionTarget>,
}

impl PortEditor {
    /// Builds the editor.
    pub fn new(
        mtm: MainThreadMarker,
        starting_port: u16,
        port_saver: ApplyPort,
        close_action: Rc<dyn Fn()>,
    ) -> Rc<PortEditor> {
        let lang = UiLanguage::shared();
        Rc::new_cyclic(|me: &RcWeak<PortEditor>| {
            let container = NSView::new(mtm);
            container.setTranslatesAutoresizingMaskIntoConstraints(false);
            let title_text = skin::heading(
                mtm,
                &lang.t("direct.portTitle"),
                13.0,
                Weight::Semibold,
                &palette::text(),
            );

            let port_field = NSTextField::new(mtm);
            port_field.setTranslatesAutoresizingMaskIntoConstraints(false);
            port_field.setBezelStyle(NSTextFieldBezelStyle::RoundedBezel);
            port_field.setFont(Some(&skin::digits_font(12.5, Weight::Regular)));
            port_field
                .setPlaceholderString(Some(&NSString::from_str(&GATE_DEFAULT_PORT.to_string())));
            port_field.setStringValue(&NSString::from_str(&starting_port.to_string()));
            let weak = me.clone();
            let target = ActionTarget::new(mtm, move |_| {
                if let Some(this) = weak.upgrade() {
                    this.commit_draft();
                }
            });
            target.attach(&port_field);
            if let Some(cell) = port_field.cell() {
                cell.setSendsActionOnEndEditing(false);
            }
            port_field.fix_size(Some(96.0), None);

            let save_button = ActionButton::new(mtm, Variant::Primary, true, None, "", None, None);
            save_button.configure(&lang.t("direct.portApply"), None, None);
            let weak = me.clone();
            save_button.set_click_action(Some(Rc::new(move || {
                if let Some(this) = weak.upgrade() {
                    this.commit_draft();
                }
            })));

            let entry_row = skin::hstack(
                mtm,
                &[&port_field, &save_button.control],
                StackAlignment::CenterY,
                8.0,
            );
            let hint_text = skin::text_label(
                mtm,
                &lang.t("direct.portHint"),
                11.0,
                Weight::Regular,
                false,
                &palette::secondary(),
                false,
            );
            hint_text.setPreferredMaxLayoutWidth(196.0);

            let stack = skin::vstack(
                mtm,
                &[&title_text, &entry_row, &hint_text],
                StackAlignment::Leading,
                10.0,
            );
            container.addSubview(&stack);
            container.fix_size(Some(224.0), None);
            stack.inset_all(&container, 14.0);

            let controller = NSViewController::new(mtm);
            controller.setView(&container);
            PortEditor {
                controller,
                me: me.clone(),
                view: container,
                port_field,
                save_button,
                hint_text,
                save_running: Cell::new(false),
                apply_gen: Cell::new(0),
                port_saver,
                close_action,
                _target: target,
            }
        })
    }

    /// Cancels a pending apply (the popover is going away).
    pub fn cancel(&self) {
        self.apply_gen.set(self.apply_gen.get() + 1);
    }

    /// Shows an error under the field, or the hint when `None`.
    pub fn show_problem(&self, message: Option<&str>) {
        match message {
            Some(m) => {
                set_text(&self.hint_text, m);
                self.hint_text.setTextColor(Some(&palette::amber()));
            }
            None => {
                set_text(&self.hint_text, &UiLanguage::shared().t("direct.portHint"));
                self.hint_text.setTextColor(Some(&palette::secondary()));
            }
        }
    }

    /// Validates the typed port and applies it.
    pub fn commit_draft(&self) {
        if self.save_running.get() {
            return;
        }
        let lang = UiLanguage::shared();
        let Some(port) = validate_port(&self.port_field.stringValue().to_string()) else {
            self.show_problem(Some(&lang.t("direct.portInvalid")));
            return;
        };
        self.save_running.set(true);
        self.save_button.set_enabled(false);
        self.cancel();
        let gen = self.apply_gen.get();
        let weak = self.me.clone();
        (self.port_saver)(
            port,
            Box::new(move |err| {
                let Some(this) = weak.upgrade() else { return };
                this.save_running.set(false);
                this.save_button.set_enabled(true);
                if this.apply_gen.get() != gen || this.view.window().is_none() {
                    return;
                }
                match err {
                    Some(e) => this.show_problem(Some(&e)),
                    None => {
                        this.show_problem(None);
                        (this.close_action)();
                    }
                }
            }),
        );
    }
}

/// Card sharing the Tailscale URL.
pub struct TailnetCard {
    /// Card view.
    pub view: Retained<NSView>,
    mac_name_text: Retained<NSTextField>,
    detail_text: Retained<NSTextField>,
    address_well: Retained<PaintedView>,
    address_label: Retained<NSTextField>,
    admin_button: ActionButton,
    brief_button: ActionButton,
    link_button: ActionButton,
    qr_tile: QrTile,
}

impl TailnetCard {
    /// Builds the card; `this_mac_kind` picks the desktop or laptop icon.
    pub fn new(mtm: MainThreadMarker, this_mac_kind: &str, encoder: QrEncoder) -> TailnetCard {
        let lang = UiLanguage::shared();
        let device_icon = skin::glyph_image_view(
            mtm,
            crate::components::device_symbol(this_mac_kind),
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
        let mac_name_text = skin::heading(mtm, "", 17.0, Weight::Semibold, &palette::text());
        let detail_text = wrapping_subtitle(mtm, 284.0);
        let address_well = PaintedView::new(
            mtm,
            objc2_foundation::NSRect::ZERO,
            false,
            true,
            false,
            Style::fill(palette::raised(), 1.0),
        );
        let address_label = skin::label(mtm, "", 12.0, Weight::Medium, &palette::text());
        address_label.setFont(Some(&skin::digits_font(12.0, Weight::Medium)));
        address_label.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
        address_well.addSubview(&address_label);
        address_label.inset_hv(&address_well, 11.0, 5.0);
        mac_name_text.setContentCompressionResistancePriority_forOrientation(
            PRIORITY_LOW,
            NSLayoutConstraintOrientation::Horizontal,
        );
        detail_text.setContentCompressionResistancePriority_forOrientation(
            PRIORITY_LOW,
            NSLayoutConstraintOrientation::Horizontal,
        );
        let admin_button = ActionButton::new(
            mtm,
            Variant::Secondary,
            true,
            None,
            &lang.t("tailscale.openConsole"),
            None,
            None,
        );
        let brief_button = ActionButton::new(
            mtm,
            Variant::Secondary,
            true,
            None,
            &lang.t("ai.copy"),
            None,
            None,
        );
        let link_button = ActionButton::new(mtm, Variant::Primary, false, None, "", None, None);
        let qr_tile = QrTile::new(mtm, encoder);

        let name_row = skin::hstack(
            mtm,
            &[&device_icon, &mac_name_text],
            StackAlignment::CenterY,
            7.0,
        );

        admin_button.set_click_action(Some(Rc::new(|| open_link(TAILSCALE_DNS_CONSOLE_URL))));
        brief_button.set_hidden(true);

        let text_column = skin::vstack(
            mtm,
            &[
                &name_row,
                &detail_text,
                &address_well,
                &admin_button.control,
                &brief_button.control,
                &link_button.control,
            ],
            StackAlignment::Leading,
            12.0,
        );
        text_column.setCustomSpacing_afterView(3.0, &name_row);
        let spacer = skin::flex_spacer(mtm, 0.0, 1.0);
        let gate_row = skin::hstack(
            mtm,
            &[&qr_tile.view, &text_column, &spacer],
            StackAlignment::CenterY,
            18.0,
        );
        view.addSubview(&gate_row);
        gate_row.inset_all(&view, 0.0);
        TailnetCard {
            view,
            mac_name_text,
            detail_text,
            address_well,
            address_label,
            admin_button,
            brief_button,
            link_button,
            qr_tile,
        }
    }

    /// Copy Link handler.
    pub fn set_on_copy_link(&self, f: Option<Rc<dyn Fn()>>) {
        self.link_button.set_click_action(f);
    }

    /// Copy for AI handler.
    pub fn set_on_copy_error_for_ai(&self, f: Option<Rc<dyn Fn()>>) {
        self.brief_button.set_click_action(f);
    }

    /// Refreshes the card.
    pub fn update(&self, state: &HomeState, lang: &UiLanguage) {
        let needs_https = state
            .tailnet_problem
            .as_deref()
            .is_some_and(|e| e.contains("login.tailscale.com/admin/dns"));
        let offer_brief = state
            .tailnet_problem
            .as_deref()
            .map(|e| !is_tailnet_setup_step(e))
            .unwrap_or(false);

        set_text(&self.mac_name_text, &state.mac_name);
        if let Some(error) = &state.tailnet_problem {
            let text = if needs_https {
                lang.t("tailscale.httpsRequired")
            } else if offer_brief {
                lang.t("ai.tailscaleFailed")
            } else {
                error.clone()
            };
            set_text(&self.detail_text, &text);
            self.detail_text.setTextColor(Some(&palette::amber()));
        } else if state.tailnet_link.is_some() {
            set_text(&self.detail_text, &lang.t("share.scanOrCopy"));
            self.detail_text.setTextColor(Some(&palette::secondary()));
        } else {
            set_text(&self.detail_text, &lang.t("share.connecting"));
            self.detail_text.setTextColor(Some(&palette::secondary()));
        }

        self.admin_button.set_hidden(!needs_https);
        if needs_https {
            self.admin_button.configure(
                &lang.t("tailscale.openConsole"),
                Some("arrow.up.forward"),
                None,
            );
        }

        self.brief_button.set_hidden(!offer_brief);
        if offer_brief {
            style_brief_button(
                &self.brief_button,
                state.brief_copied == Some(BriefTopic::Tailnet),
                lang,
            );
        }

        let has_link = state.tailnet_link.is_some();
        set_text(
            &self.address_label,
            state.tailnet_link.as_deref().unwrap_or(""),
        );
        self.address_well
            .setHidden(!has_link || state.tailnet_problem.is_some());
        self.link_button.set_hidden(!has_link);
        if has_link {
            style_link_button(&self.link_button, state.copied, lang);
        }
        self.qr_tile.update(state.tailnet_link.as_deref());
    }
}

/// Callbacks of the direct share card.
#[derive(Default)]
pub struct GateCardActions {
    /// Switch toggled.
    pub switch_action: Option<Rc<dyn Fn(bool)>>,
    /// Interface picked.
    pub address_action: Option<Rc<dyn Fn(String)>>,
    /// Copy Link.
    pub copy_action: Option<Rc<dyn Fn()>>,
    /// Rotate token.
    pub renew_action: Option<Rc<dyn Fn()>>,
    /// Apply a new port; completion gets an error message or `None`.
    pub port_action: Option<ApplyPort>,
}

/// Card for the direct (LAN / VPN) network.
pub struct GateCard {
    /// Card view.
    pub view: Retained<NSView>,
    /// Port pill (opens the port editor).
    pub port_chip: Retained<TapControl>,
    me: RcWeak<GateCard>,
    mtm: MainThreadMarker,
    glyph_badge: GlyphBadge,
    title_text: Retained<NSTextField>,
    port_text: Retained<NSTextField>,
    detail_text: Retained<NSTextField>,
    gate_switch: Retained<NSSwitch>,
    enable_toggle: PillToggle,
    details_stack: Retained<NSStackView>,
    no_address_text: Retained<NSTextField>,
    address_picker: Retained<TapControl>,
    address_text: Retained<NSTextField>,
    address_chevron: Retained<NSImageView>,
    link_button: ActionButton,
    renew_button: ActionButton,
    brief_button: ActionButton,
    brief_row: Retained<NSStackView>,
    qr_tile: QrTile,
    callbacks: RefCell<GateCardActions>,
    known_addresses: RefCell<Vec<GateAddress>>,
    picked_address: RefCell<Option<String>>,
    shown_port: Cell<u16>,
    open_editor: RefCell<Option<(Retained<NSPopover>, Rc<PortEditor>)>>,
    _switch_target: Retained<ActionTarget>,
    menu_target: Retained<ActionTarget>,
}

impl GateCard {
    /// Builds the card.
    pub fn new(mtm: MainThreadMarker, encoder: QrEncoder) -> Rc<GateCard> {
        let lang = UiLanguage::shared();
        Rc::new_cyclic(|me: &RcWeak<GateCard>| {
            let view = NSView::new(mtm);
            view.setTranslatesAutoresizingMaskIntoConstraints(false);
            let glyph_badge = GlyphBadge::new(
                mtm,
                36.0,
                18.0,
                GATE_SYMBOL,
                15.0,
                Weight::Medium,
                Tone::Accent,
            );
            let title_text = skin::heading(mtm, "", 15.0, Weight::Semibold, &palette::text());
            let port_chip = TapControl::new(mtm);
            let port_text = skin::label(mtm, "", 11.5, Weight::Medium, &palette::secondary());
            port_text.setFont(Some(&skin::digits_font(11.5, Weight::Medium)));
            let detail_text = wrapping_subtitle(mtm, 300.0);
            let gate_switch = NSSwitch::new(mtm);

            port_chip.setWantsLayer(true);
            port_chip.setTranslatesAutoresizingMaskIntoConstraints(false);
            port_chip.set_pill_shape(true);
            port_chip.set_tracks_hover(true);
            port_chip.set_accessibility_label_text(Some(&lang.t("direct.portTitle")));
            port_text.setContentCompressionResistancePriority_forOrientation(
                REQUIRED,
                NSLayoutConstraintOrientation::Horizontal,
            );
            port_chip.addSubview(&port_text);
            port_text.inset_hv(&port_chip, 9.0, 3.0);
            port_chip.set_hover_label(Some(&port_text));
            port_chip.set_hover_fill(Some((palette::accent(), 0.14, 0.28)));
            let weak = me.clone();
            port_chip.set_click_action(Some(Rc::new(move || {
                if let Some(this) = weak.upgrade() {
                    this.toggle_port_editor();
                }
            })));

            let title_line = skin::hstack(
                mtm,
                &[&title_text, &port_chip],
                StackAlignment::CenterY,
                6.0,
            );
            detail_text.setContentCompressionResistancePriority_forOrientation(
                PRIORITY_LOW,
                NSLayoutConstraintOrientation::Horizontal,
            );
            let head_texts = skin::vstack(
                mtm,
                &[&title_line, &detail_text],
                StackAlignment::Leading,
                2.0,
            );

            gate_switch.setControlSize(NSControlSize::Small);
            gate_switch.setTranslatesAutoresizingMaskIntoConstraints(false);
            let enable_toggle = PillToggle::new(mtm);
            let weak = me.clone();
            enable_toggle
                .control
                .set_click_action(Some(Rc::new(move || {
                    let Some(this) = weak.upgrade() else { return };
                    let on = !this.enable_toggle.is_on();
                    this.enable_toggle.set_on(on);
                    this.gate_switch.setState(if on {
                        NSControlStateValueOn
                    } else {
                        NSControlStateValueOff
                    });
                    let cb = this.callbacks.borrow().switch_action.clone();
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
                let cb = this.callbacks.borrow().switch_action.clone();
                if let Some(cb) = cb {
                    cb(on);
                }
            });
            switch_target.attach(&gate_switch);

            let spacer = skin::flex_spacer(mtm, 8.0, PRIORITY_LOW);
            let upper_row = skin::hstack(
                mtm,
                &[
                    &glyph_badge.view,
                    &head_texts,
                    &spacer,
                    &enable_toggle.control,
                ],
                StackAlignment::CenterY,
                12.0,
            );

            let address_picker = TapControl::new(mtm);
            let address_text =
                skin::text_label(mtm, "", 12.5, Weight::Medium, true, &palette::text(), true);
            let address_chevron = skin::glyph_image_view(
                mtm,
                "chevron.down",
                10.0,
                Weight::Semibold,
                &palette::secondary(),
            );
            address_picker.setWantsLayer(true);
            address_picker.setTranslatesAutoresizingMaskIntoConstraints(false);
            address_picker.set_tracks_hover(true);
            // SAFETY: reading an immutable AppKit constant.
            address_picker
                .set_accessibility_role(unsafe { objc2_app_kit::NSAccessibilityPopUpButtonRole });
            if let Some(layer) = address_picker.layer() {
                layer.setCornerRadius(12.0);
                // SAFETY: reading an immutable QuartzCore constant.
                layer.setCornerCurve(unsafe { objc2_quartz_core::kCACornerCurveContinuous });
                layer.setBorderWidth(1.0);
            }
            address_picker.set_ring_rounding(12.0);
            address_text.setFont(Some(&skin::digits_font(12.5, Weight::Medium)));
            address_text.setContentCompressionResistancePriority_forOrientation(
                PRIORITY_LOW,
                NSLayoutConstraintOrientation::Horizontal,
            );
            address_chevron.setContentHuggingPriority_forOrientation(
                REQUIRED,
                NSLayoutConstraintOrientation::Horizontal,
            );
            let picker_spacer = skin::flex_spacer(mtm, 8.0, 1.0);
            let picker_row = skin::hstack(
                mtm,
                &[&address_text, &picker_spacer, &address_chevron],
                StackAlignment::CenterY,
                6.0,
            );
            address_picker.addSubview(&picker_row);
            picker_row.inset_hv(&address_picker, 13.0, 0.0);
            address_picker
                .heightAnchor()
                .constraintEqualToConstant(34.0)
                .setActive(true);
            address_picker.set_restyle_hook(Some(Rc::new(
                |ctrl: &TapControl, _dark: bool, hovering: bool| {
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
            address_picker.set_click_action(Some(Rc::new(move || {
                if let Some(this) = weak.upgrade() {
                    this.pop_address_menu();
                }
            })));

            let link_button = ActionButton::new(mtm, Variant::Primary, false, None, "", None, None);
            let renew_button = ActionButton::new(
                mtm,
                Variant::Icon,
                false,
                None,
                "",
                Some("arrow.triangle.2.circlepath"),
                None,
            );
            let brief_button = ActionButton::new(
                mtm,
                Variant::Secondary,
                true,
                None,
                &lang.t("ai.copy"),
                None,
                None,
            );
            let weak = me.clone();
            link_button.set_click_action(Some(Rc::new(move || {
                let Some(this) = weak.upgrade() else { return };
                let cb = this.callbacks.borrow().copy_action.clone();
                if let Some(cb) = cb {
                    cb();
                }
            })));
            link_button
                .control
                .setContentHuggingPriority_forOrientation(
                    PRIORITY_LOW,
                    NSLayoutConstraintOrientation::Horizontal,
                );
            renew_button
                .control
                .set_accessibility_label_text(Some(&lang.t("direct.rotateHelp")));
            renew_button
                .control
                .setContentHuggingPriority_forOrientation(
                    REQUIRED,
                    NSLayoutConstraintOrientation::Horizontal,
                );
            let weak = me.clone();
            renew_button.set_click_action(Some(Rc::new(move || {
                let Some(this) = weak.upgrade() else { return };
                let cb = this.callbacks.borrow().renew_action.clone();
                if let Some(cb) = cb {
                    cb();
                }
            })));

            let no_address_text =
                skin::label(mtm, "", 12.0, Weight::Regular, &palette::secondary());
            let button_line = skin::hstack(
                mtm,
                &[&link_button.control, &renew_button.control],
                StackAlignment::CenterY,
                8.0,
            );
            let gate_controls = skin::vstack(
                mtm,
                &[&no_address_text, &address_picker, &button_line],
                StackAlignment::Width,
                12.0,
            );
            gate_controls.setHuggingPriority_forOrientation(
                PRIORITY_LOW,
                NSLayoutConstraintOrientation::Horizontal,
            );
            let qr_tile = QrTile::new(mtm, encoder);
            let card_body = skin::hstack(
                mtm,
                &[&qr_tile.view, &gate_controls],
                StackAlignment::CenterY,
                18.0,
            );
            card_body.setDistribution(objc2_app_kit::NSStackViewDistribution::Fill);

            let details_stack = skin::vstack(mtm, &[], StackAlignment::Width, 16.0);
            details_stack.addArrangedSubview(&skin::hairline_rule(mtm, 0.5, 0.0));
            details_stack.addArrangedSubview(&card_body);

            let brief_row = skin::hstack(mtm, &[], StackAlignment::CenterY, 8.0);
            brief_row.addArrangedSubview(&brief_button.control);
            brief_row.addArrangedSubview(&skin::flex_spacer(mtm, 0.0, 1.0));
            brief_row.setHidden(true);

            let outer_stack = skin::vstack(
                mtm,
                &[&upper_row, &brief_row, &details_stack],
                StackAlignment::Width,
                14.0,
            );
            view.addSubview(&outer_stack);
            outer_stack.inset_all(&view, 0.0);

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
                let cb = this.callbacks.borrow().address_action.clone();
                if let Some(cb) = cb {
                    cb(address);
                }
            });

            GateCard {
                view,
                port_chip,
                me: me.clone(),
                mtm,
                glyph_badge,
                title_text,
                port_text,
                detail_text,
                gate_switch,
                enable_toggle,
                details_stack,
                no_address_text,
                address_picker,
                address_text,
                address_chevron,
                link_button,
                renew_button,
                brief_button,
                brief_row,
                qr_tile,
                callbacks: RefCell::new(GateCardActions::default()),
                known_addresses: RefCell::new(Vec::new()),
                picked_address: RefCell::new(None),
                shown_port: Cell::new(GATE_DEFAULT_PORT),
                open_editor: RefCell::new(None),
                _switch_target: switch_target,
                menu_target,
            }
        })
    }

    /// Installs the callbacks.
    pub fn set_callbacks(&self, callbacks: GateCardActions) {
        *self.callbacks.borrow_mut() = callbacks;
    }

    /// Copy for AI handler.
    pub fn set_on_copy_error_for_ai(&self, f: Option<Rc<dyn Fn()>>) {
        self.brief_button.set_click_action(f);
    }

    /// Switch object that mirrors the enabled state; the card shows a pill toggle bound to it.
    pub fn gate_switch(&self) -> &NSSwitch {
        &self.gate_switch
    }

    /// True while the port popover is shown.
    pub fn is_port_popover_shown(&self) -> bool {
        self.open_editor
            .borrow()
            .as_ref()
            .is_some_and(|(p, _)| p.isShown())
    }

    /// Refreshes the card.
    pub fn update(&self, state: &HomeState, lang: &UiLanguage) {
        set_text(&self.title_text, &lang.t("direct.title"));
        self.shown_port.set(state.gate_port);
        set_text(&self.port_text, &format!(":{}", state.gate_port));
        self.port_chip.set_accessibility_label_text(Some(&format!(
            "{} :{}",
            lang.t("direct.portTitle"),
            state.gate_port
        )));
        self.port_chip
            .setToolTip(Some(&NSString::from_str(&lang.t("direct.portTooltip"))));
        self.port_chip.setHidden(!state.gate_on);
        self.glyph_badge.configure(
            GATE_SYMBOL,
            if state.gate_on {
                Tone::Accent
            } else {
                Tone::Muted
            },
        );

        if state.gate_problem.is_some() {
            set_text(&self.detail_text, &lang.t("ai.directFailed"));
            self.detail_text.setTextColor(Some(&palette::amber()));
            self.brief_row.setHidden(false);
            style_brief_button(
                &self.brief_button,
                state.brief_copied == Some(BriefTopic::Gate),
                lang,
            );
        } else {
            self.brief_row.setHidden(true);
            let key = if state.gate_on {
                "direct.active"
            } else {
                "direct.inactive"
            };
            set_text(&self.detail_text, &lang.t(key));
            self.detail_text.setTextColor(Some(&palette::secondary()));
        }

        self.gate_switch.setState(if state.gate_on {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        self.enable_toggle.set_on(state.gate_on);
        self.enable_toggle
            .control
            .set_accessibility_label_text(Some(&lang.t("direct.title")));
        self.details_stack.setHidden(!state.gate_on);

        if !state.gate_on {
            self.close_port_popover();
            return;
        }

        *self.known_addresses.borrow_mut() = state.gate_addresses.clone();
        if state.gate_addresses.is_empty() {
            set_text(&self.no_address_text, &lang.t("direct.noInterface"));
            self.no_address_text.setHidden(false);
            self.address_picker.setHidden(true);
            *self.picked_address.borrow_mut() = None;
        } else {
            self.no_address_text.setHidden(true);
            self.address_picker.setHidden(false);
            let selected = state
                .gate_addresses
                .iter()
                .find(|i| i.address == state.gate_choice)
                .unwrap_or(&state.gate_addresses[0]);
            *self.picked_address.borrow_mut() = Some(selected.address.clone());
            set_text(&self.address_text, &selected.label);
            self.address_picker
                .set_accessibility_label_text(Some(&selected.label));
            self.address_chevron
                .setHidden(state.gate_addresses.len() <= 1);
        }

        let share_link = state.gate_link();
        style_link_button(&self.link_button, state.gate_copied, lang);
        self.link_button.set_enabled(share_link.is_some());
        let renew_tip = lang.t("direct.rotateHelp");
        self.renew_button
            .control
            .setToolTip(Some(&NSString::from_str(&renew_tip)));
        self.renew_button
            .control
            .set_accessibility_label_text(Some(&renew_tip));
        self.qr_tile.update(share_link.as_deref());
    }

    fn close_port_popover(&self) {
        let current = self.open_editor.borrow().clone();
        if let Some((popover, editor)) = current {
            editor.cancel();
            popover.close();
        }
    }

    fn pop_address_menu(&self) {
        let interfaces = self.known_addresses.borrow().clone();
        if interfaces.is_empty() {
            return;
        }
        let selected = self.picked_address.borrow().clone();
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
        let b = self.address_picker.bounds();
        menu.popUpMenuPositioningItem_atLocation_inView(
            None,
            NSPoint::new(0.0, b.origin.y + b.size.height + 4.0),
            Some(&self.address_picker),
        );
    }

    /// Opens the port editor, or closes it when shown.
    pub fn toggle_port_editor(&self) {
        let current = self.open_editor.borrow().clone();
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
                .and_then(|c| c.callbacks.borrow().port_action.clone());
            match handler {
                Some(h) => h(port, done),
                None => done(None),
            }
        });
        let weak_popover = objc2::rc::Weak::from_retained(&popover);
        let close_action: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(p) = weak_popover.load() {
                p.close();
            }
        });
        let editor = PortEditor::new(self.mtm, self.shown_port.get(), on_apply, close_action);
        popover.setContentViewController(Some(&editor.controller));
        popover.showRelativeToRect_ofView_preferredEdge(
            self.port_chip.bounds(),
            &self.port_chip,
            NSRectEdge::MaxY,
        );
        *self.open_editor.borrow_mut() = Some((popover, editor));
    }
}
