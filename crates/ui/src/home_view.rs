//! The hub view controller: header band with the ghost mark, product name and status chip,
//! permissions checklist, share section with its tabs, devices section and settings footer.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak as RcWeak};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSBorderType, NSButton, NSControlSize, NSControlStateValueOff, NSControlStateValueOn, NSImage,
    NSImageSymbolConfiguration, NSImageView, NSLayoutConstraint, NSLayoutConstraintOrientation,
    NSProgressIndicator, NSProgressIndicatorStyle, NSScrollView, NSScrollerStyle, NSStackView,
    NSTextField, NSView, NSViewController,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSAttributedString, NSDictionary, NSNumber, NSPoint, NSRect, NSSize,
    NSString,
};

use crate::components::{
    skin, Anchoring, GrantsBanner, MachineRow, MachineRowActions, MachineRowState, ShareModeButton,
    StackAlignment, Weight, PRIORITY_LOW, REQUIRED,
};
use crate::controls::{ActionButton, ActionTarget, PaintedView, Style, Variant};
use crate::ghost_mark::GhostMarkView;
use crate::language::{LanguageObserver, UiLanguage};
use crate::layout::{self, HOME_WIDTH, OPENING_HEIGHT, TITLE_STRIP_HEIGHT};
use crate::model::{is_tailnet_setup_step, BriefTopic, HomeModel, HomeState, ShareMode};
use crate::palette;
use crate::share_cards::{style_brief_button, GateCard, GateCardActions, TailnetCard};

/// Receives the content height the hub wants.
pub type HeightHandler = Rc<dyn Fn(f64)>;

/// Language path prefix of the troubleshooting documentation ("" for English).
pub fn troubleshooting_locale_prefix(code: &str) -> &'static str {
    match code {
        "zh-Hans" => "/zh",
        "zh-Hant" => "/zh-tw",
        "ja" => "/ja",
        "ko" => "/ko",
        "de" => "/de",
        "fr" => "/fr",
        "es" => "/es",
        "pt" => "/pt",
        _ => "",
    }
}

/// Status chip text and whether the host is fully ready (running) for `state`.
pub fn headline_status(state: &HomeState, lang: &UiLanguage) -> (String, bool) {
    let grants_complete = state.can_capture && state.accessibility;
    let tailnet_live = state.tailnet_link.is_some() && state.tailnet_problem.is_none();
    let gate_live = state.gate_on && state.gate_problem.is_none();
    let online = tailnet_live || gate_live;
    let ready = online && grants_complete;
    let text = if !online {
        lang.t("status.offline")
    } else if !grants_complete {
        lang.t("status.setupNeeded")
    } else if state.connections > 0 {
        lang.t_args(
            "status.connected",
            &[("count", &state.connections.to_string())],
        )
    } else {
        lang.t("status.ready")
    };
    (text, ready)
}

fn set_text(label: &NSTextField, text: &str) {
    label.setStringValue(&NSString::from_str(text));
}

/// Horizontal inset of the body, the header content and the footer.
const SIDE_INSET: f64 = 20.0;
/// Leading edge of the ghost mark, to the right of the window buttons.
const BRAND_LEADING: f64 = 86.0;
/// The header content sits on the line of the window buttons, slightly below the band's center.
const HEADER_CENTER_OFFSET: f64 = layout::TRAFFIC_LIGHT_CENTER_FROM_TOP - TITLE_STRIP_HEIGHT / 2.0;
/// Inner padding of the cards.
const CARD_INSET: f64 = 18.0;
/// Corner radius of the cards.
const CARD_RADIUS: f64 = 16.0;

/// Shows `text` as a section title: small capitals with wide tracking.
fn set_section_title(label: &NSTextField, text: &str) {
    let font = skin::rounded_font(11.0, Weight::Semibold);
    let color = palette::secondary();
    let kern = NSNumber::new_f64(0.8);
    // SAFETY: reading immutable AppKit constants.
    let keys = unsafe {
        [
            objc2_app_kit::NSFontAttributeName,
            objc2_app_kit::NSForegroundColorAttributeName,
            objc2_app_kit::NSKernAttributeName,
        ]
    };
    let values: [&AnyObject; 3] = [&font, &color, &kern];
    let attrs = NSDictionary::from_slices(&keys, &values);
    // SAFETY: the attributes are a font, a color and a number under their standard keys.
    let title = unsafe {
        NSAttributedString::new_with_attributes(&NSString::from_str(&text.to_uppercase()), &attrs)
    };
    label.setAttributedStringValue(&title);
}

/// Round check mark of a settings checkbox in its off or on state.
fn checkbox_image(on: bool) -> Option<Retained<NSImage>> {
    let name = if on {
        "checkmark.circle.fill"
    } else {
        "circle"
    };
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        None,
    )?;
    let colors = if on {
        NSArray::from_retained_slice(&[palette::on_accent(), palette::accent()])
    } else {
        NSArray::from_retained_slice(&[palette::faint()])
    };
    let config =
        NSImageSymbolConfiguration::configurationWithPointSize_weight(15.0, Weight::Medium.value())
            .configurationByApplyingConfiguration(
                &NSImageSymbolConfiguration::configurationWithPaletteColors(&colors),
            );
    image.imageWithSymbolConfiguration(&config)
}

fn make_checkbox(mtm: MainThreadMarker, target: &ActionTarget) -> Retained<NSButton> {
    // SAFETY: the target is retained by the view controller for the checkbox's lifetime and
    // implements the action selector.
    let cb = unsafe {
        NSButton::checkboxWithTitle_target_action(
            &NSString::from_str(""),
            Some(target),
            Some(ActionTarget::action()),
            mtm,
        )
    };
    cb.setTranslatesAutoresizingMaskIntoConstraints(false);
    cb.setImage(checkbox_image(false).as_deref());
    cb.setAlternateImage(checkbox_image(true).as_deref());
    cb.setContentHuggingPriority_forOrientation(
        REQUIRED,
        NSLayoutConstraintOrientation::Horizontal,
    );
    cb
}

fn checkbox_title(text: &str) -> Retained<NSAttributedString> {
    let font = skin::plain_font(12.5, Weight::Regular, false);
    let color = palette::secondary();
    // SAFETY: reading immutable AppKit constants.
    let keys = unsafe {
        [
            objc2_app_kit::NSFontAttributeName,
            objc2_app_kit::NSForegroundColorAttributeName,
        ]
    };
    let values: [&AnyObject; 2] = [&font, &color];
    let attrs = NSDictionary::from_slices(&keys, &values);
    // SAFETY: the attributes are a font and a color under their standard keys.
    unsafe { NSAttributedString::new_with_attributes(&NSString::from_str(text), &attrs) }
}

/// The main hub view and its rendering.
pub struct HomeViewController {
    /// View controller to install as the window's content view controller.
    pub controller: Retained<NSViewController>,
    /// The view model.
    pub model: Rc<HomeModel>,
    me: RcWeak<HomeViewController>,
    mtm: MainThreadMarker,
    height_sink: RefCell<Option<HeightHandler>>,

    /// Root view.
    pub base_view: Retained<PaintedView>,
    share_tabs_track: Retained<PaintedView>,
    /// Tailscale tab segment.
    pub tailnet_tab: ShareModeButton,
    /// LAN / VPN tab segment.
    pub gate_tab: ShareModeButton,
    state_pill: Retained<PaintedView>,
    state_dot: Retained<PaintedView>,
    /// Status chip label.
    pub state_text: Retained<NSTextField>,

    scroll_body: Retained<PaintedView>,

    share_block: Retained<NSStackView>,
    share_heading: Retained<NSTextField>,
    /// Permissions checklist.
    pub grants_banner: GrantsBanner,
    /// Share card container.
    pub share_box: Retained<PaintedView>,
    /// Tailscale share card.
    pub tailnet_card: TailnetCard,
    /// Direct share card.
    pub gate_card: Rc<GateCard>,

    machines_title: Retained<NSTextField>,
    scan_spinner: Retained<NSProgressIndicator>,
    /// Empty / error card of the devices section.
    pub vacant_card: Retained<PaintedView>,
    vacant_icon: Retained<NSImageView>,
    vacant_title: Retained<NSTextField>,
    vacant_detail: Retained<NSTextField>,
    vacant_brief_button: ActionButton,
    /// Card listing the peers.
    pub machines_card: Retained<PaintedView>,
    machines_stack: Retained<NSStackView>,

    bottom_bar: Retained<PaintedView>,
    screen_problem_text: Retained<NSTextField>,
    /// "Remote unlock" checkbox.
    pub unlock_checkbox: Retained<NSButton>,
    /// "Launch at login" checkbox.
    pub login_checkbox: Retained<NSButton>,
    _checkbox_targets: [Retained<ActionTarget>; 2],
    _lang_observer: RefCell<Option<LanguageObserver>>,

    rows_by_machine: RefCell<HashMap<String, MachineRow>>,
    drawn_ids: RefCell<Vec<String>>,
    drawn_state: RefCell<Option<HomeState>>,
}

impl HomeViewController {
    /// Builds the hierarchy, binds the model and renders once.
    pub fn new(
        mtm: MainThreadMarker,
        model: Rc<HomeModel>,
        height_sink: Option<Rc<dyn Fn(f64)>>,
    ) -> Rc<HomeViewController> {
        let lang = UiLanguage::shared();
        let backend = model.backend().clone();
        let encoder_backend = backend.clone();
        let encoder: crate::model::QrEncoder =
            Rc::new(move |text: &str| encoder_backend.qr_matrix(text));

        let this = Rc::new_cyclic(|me: &RcWeak<HomeViewController>| {
            let base_view = PaintedView::new(
                mtm,
                NSRect::new(
                    NSPoint::new(0.0, 0.0),
                    NSSize::new(HOME_WIDTH, OPENING_HEIGHT),
                ),
                false,
                false,
                true,
                Style::WindowBackground,
            );
            let share_tabs_track = PaintedView::new(
                mtm,
                NSRect::ZERO,
                false,
                true,
                false,
                Style::fill(palette::raised(), 1.0),
            );
            let state_pill = PaintedView::new(mtm, NSRect::ZERO, false, true, false, Style::None);
            let state_dot = skin::round_dot(mtm, 7.0, palette::mint());
            let state_text = skin::heading(mtm, "", 12.0, Weight::Semibold, &palette::text());

            let scroll_area = NSScrollView::new(mtm);
            let scroll_body = PaintedView::new(mtm, NSRect::ZERO, true, false, false, Style::None);
            let sections_stack = skin::vstack(mtm, &[], StackAlignment::Width, 22.0);

            let share_block = skin::vstack(mtm, &[], StackAlignment::Width, 10.0);
            let share_heading = skin::label(mtm, "", 11.0, Weight::Semibold, &palette::secondary());
            let share_box = skin::card_view(mtm, false, CARD_RADIUS, true);
            let tailnet_card = TailnetCard::new(mtm, &backend.this_mac_kind(), encoder.clone());
            let gate_card = GateCard::new(mtm, encoder);

            let machines_title =
                skin::label(mtm, "", 11.0, Weight::Semibold, &palette::secondary());
            let scan_spinner = NSProgressIndicator::new(mtm);
            let vacant_card = skin::card_view(mtm, false, CARD_RADIUS, false);
            let vacant_icon = NSImageView::new(mtm);
            let vacant_title = skin::heading(mtm, "", 14.0, Weight::Semibold, &palette::text());
            let vacant_detail = skin::text_label(
                mtm,
                "",
                12.5,
                Weight::Regular,
                false,
                &palette::secondary(),
                false,
            );
            let vacant_brief_button = ActionButton::new(
                mtm,
                Variant::Secondary,
                true,
                None,
                &lang.t("ai.copy"),
                None,
                None,
            );
            let machines_card = skin::card_view(mtm, false, CARD_RADIUS, true);
            let machines_stack = skin::vstack(mtm, &[], StackAlignment::Width, 0.0);

            let bottom_bar = PaintedView::with_style(mtm, Style::FooterBar);
            let screen_problem_text =
                skin::label(mtm, "", 12.0, Weight::Regular, &palette::coral());

            let weak = me.clone();
            let remote_target = ActionTarget::new(mtm, move |sender| {
                let Some(this) = weak.upgrade() else { return };
                let on = sender
                    .and_then(|s| s.downcast_ref::<NSButton>())
                    .is_some_and(|b| b.state() == NSControlStateValueOn);
                this.flip_unlock_helper(on);
            });
            let weak = me.clone();
            let login_target = ActionTarget::new(mtm, move |sender| {
                let Some(this) = weak.upgrade() else { return };
                let on = sender
                    .and_then(|s| s.downcast_ref::<NSButton>())
                    .is_some_and(|b| b.state() == NSControlStateValueOn);
                this.flip_starts_at_login(on);
            });
            let unlock_checkbox = make_checkbox(mtm, &remote_target);
            let login_checkbox = make_checkbox(mtm, &login_target);

            let model_tab = model.clone();
            let weak_model = Rc::downgrade(&model_tab);
            let tailnet_tab = ShareModeButton::new(
                mtm,
                "Tailscale",
                Rc::new(move || {
                    if let Some(m) = weak_model.upgrade() {
                        m.set_share_mode(ShareMode::Tailnet);
                    }
                }),
            );
            let weak_model = Rc::downgrade(&model_tab);
            let gate_tab = ShareModeButton::new(
                mtm,
                "LAN / VPN",
                Rc::new(move || {
                    if let Some(m) = weak_model.upgrade() {
                        m.set_share_mode(ShareMode::Gate);
                    }
                }),
            );

            let weak_model = Rc::downgrade(&model_tab);
            let grants_banner = GrantsBanner::new(
                mtm,
                Rc::new(move |kind: &str| {
                    if let Some(m) = weak_model.upgrade() {
                        m.ask_grant(kind);
                    }
                }),
            );

            let controller = NSViewController::new(mtm);
            controller.setView(&base_view);

            let vc = HomeViewController {
                controller,
                model: model.clone(),
                me: me.clone(),
                mtm,
                height_sink: RefCell::new(height_sink),
                base_view,
                share_tabs_track,
                tailnet_tab,
                gate_tab,
                state_pill,
                state_dot,
                state_text,
                scroll_body,
                share_block,
                share_heading,
                grants_banner,
                share_box,
                tailnet_card,
                gate_card,
                machines_title,
                scan_spinner,
                vacant_card,
                vacant_icon,
                vacant_title,
                vacant_detail,
                vacant_brief_button,
                machines_card,
                machines_stack,
                bottom_bar,
                screen_problem_text,
                unlock_checkbox,
                login_checkbox,
                _checkbox_targets: [remote_target, login_target],
                _lang_observer: RefCell::new(None),
                rows_by_machine: RefCell::new(HashMap::new()),
                drawn_ids: RefCell::new(Vec::new()),
                drawn_state: RefCell::new(None),
            };
            vc.assemble_views(&scroll_area, &sections_stack);
            vc
        });
        this.wire_actions();
        let state = this.model.current_state();
        this.render(&state, true);
        this
    }

    /// Replaces the desired-height callback.
    pub fn set_height_sink(&self, f: Option<Rc<dyn Fn(f64)>>) {
        *self.height_sink.borrow_mut() = f;
    }

    fn assemble_views(&self, scroll_area: &NSScrollView, sections_stack: &NSStackView) {
        let mtm = self.mtm;
        let root: &NSView = &self.base_view;
        let weak_model = Rc::downgrade(&self.model);
        self.base_view.set_reload_shortcut(Some(Rc::new(move || {
            if let Some(m) = weak_model.upgrade() {
                m.rescan_machines(false, false);
            }
        })));

        // 1. Header band: ghost mark and product name after the window buttons, status chip at
        // the trailing edge.
        let header_band = PaintedView::with_style(mtm, Style::FooterBar);
        root.addSubview(&header_band);
        let ghost = GhostMarkView::new(mtm, 24.0);
        let brand_label = skin::heading(
            mtm,
            polter_brand::APP_NAME,
            16.0,
            Weight::Bold,
            &palette::text(),
        );
        brand_label.setContentCompressionResistancePriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );
        let brand_stack = skin::hstack(mtm, &[&ghost, &brand_label], StackAlignment::CenterY, 8.0);
        header_band.addSubview(&brand_stack);

        let state_row = skin::hstack(
            mtm,
            &[&self.state_dot, &self.state_text],
            StackAlignment::CenterY,
            6.0,
        );
        self.state_pill.addSubview(&state_row);
        state_row.inset_hv(&self.state_pill, 11.0, 5.0);
        header_band.addSubview(&self.state_pill);

        let header_divider = skin::hairline_rule(mtm, 0.5, 0.0);
        header_band.addSubview(&header_divider);

        let c = [
            header_band
                .topAnchor()
                .constraintEqualToAnchor(&root.topAnchor()),
            header_band
                .leadingAnchor()
                .constraintEqualToAnchor(&root.leadingAnchor()),
            header_band
                .trailingAnchor()
                .constraintEqualToAnchor(&root.trailingAnchor()),
            header_band
                .heightAnchor()
                .constraintEqualToConstant(TITLE_STRIP_HEIGHT),
            header_divider
                .leadingAnchor()
                .constraintEqualToAnchor(&header_band.leadingAnchor()),
            header_divider
                .trailingAnchor()
                .constraintEqualToAnchor(&header_band.trailingAnchor()),
            header_divider
                .bottomAnchor()
                .constraintEqualToAnchor(&header_band.bottomAnchor()),
            brand_stack
                .leadingAnchor()
                .constraintEqualToAnchor_constant(&header_band.leadingAnchor(), BRAND_LEADING),
            brand_stack
                .centerYAnchor()
                .constraintEqualToAnchor_constant(
                    &header_band.centerYAnchor(),
                    HEADER_CENTER_OFFSET,
                ),
            self.state_pill
                .leadingAnchor()
                .constraintGreaterThanOrEqualToAnchor_constant(&brand_stack.trailingAnchor(), 10.0),
            self.state_pill
                .trailingAnchor()
                .constraintEqualToAnchor_constant(&header_band.trailingAnchor(), -14.0),
            self.state_pill
                .centerYAnchor()
                .constraintEqualToAnchor_constant(
                    &header_band.centerYAnchor(),
                    HEADER_CENTER_OFFSET,
                ),
        ];
        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&c));

        // 2. ScrollView & Body
        scroll_area.setTranslatesAutoresizingMaskIntoConstraints(false);
        scroll_area.setDrawsBackground(false);
        scroll_area.setHasVerticalScroller(true);
        scroll_area.setHasHorizontalScroller(false);
        scroll_area.setAutohidesScrollers(true);
        scroll_area.setBorderType(NSBorderType::NoBorder);
        scroll_area.setScrollerStyle(NSScrollerStyle::Overlay);
        root.addSubview(scroll_area);

        scroll_area.setDocumentView(Some(&self.scroll_body));
        self.scroll_body.addSubview(sections_stack);
        self.scroll_body
            .widthAnchor()
            .constraintEqualToAnchor(&scroll_area.contentView().widthAnchor())
            .setActive(true);
        sections_stack.inset_in(&self.scroll_body, 18.0, SIDE_INSET, 22.0, SIDE_INSET);

        // Permissions checklist (shown until both permissions are granted)
        sections_stack.addArrangedSubview(&self.grants_banner.view);

        // Share section: title and tabs on one line, the card below
        let mode_tabs = skin::hstack(
            mtm,
            &[&self.tailnet_tab.control, &self.gate_tab.control],
            StackAlignment::CenterY,
            2.0,
        );
        self.share_tabs_track.addSubview(&mode_tabs);
        mode_tabs.inset_all(&self.share_tabs_track, 3.0);
        self.share_heading
            .setContentCompressionResistancePriority_forOrientation(
                PRIORITY_LOW,
                NSLayoutConstraintOrientation::Horizontal,
            );
        let share_header_spacer = skin::flex_spacer(mtm, 8.0, 1.0);
        let share_header = skin::hstack(
            mtm,
            &[
                &self.share_heading,
                &share_header_spacer,
                &self.share_tabs_track,
            ],
            StackAlignment::CenterY,
            8.0,
        );

        let share_box_body = skin::vstack(
            mtm,
            &[&self.tailnet_card.view, &self.gate_card.view],
            StackAlignment::Width,
            0.0,
        );
        self.share_box.addSubview(&share_box_body);
        share_box_body.inset_all(&self.share_box, CARD_INSET);
        self.share_block.addArrangedSubview(&share_header);
        self.share_block.addArrangedSubview(&self.share_box);
        sections_stack.addArrangedSubview(&self.share_block);

        // Devices section
        self.scan_spinner
            .setStyle(NSProgressIndicatorStyle::Spinning);
        self.scan_spinner.setControlSize(NSControlSize::Mini);
        self.scan_spinner
            .setTranslatesAutoresizingMaskIntoConstraints(false);
        self.scan_spinner.setHidden(true);
        self.machines_title
            .setContentHuggingPriority_forOrientation(
                REQUIRED,
                NSLayoutConstraintOrientation::Horizontal,
            );
        let header_spacer = skin::flex_spacer(mtm, 0.0, 1.0);
        let machines_heading = skin::hstack(
            mtm,
            &[&self.machines_title, &self.scan_spinner, &header_spacer],
            StackAlignment::CenterY,
            6.0,
        );

        self.vacant_icon
            .setTranslatesAutoresizingMaskIntoConstraints(false);
        self.vacant_icon.setContentHuggingPriority_forOrientation(
            REQUIRED,
            NSLayoutConstraintOrientation::Horizontal,
        );
        self.vacant_icon
            .setContentCompressionResistancePriority_forOrientation(
                REQUIRED,
                NSLayoutConstraintOrientation::Horizontal,
            );
        self.vacant_detail.setPreferredMaxLayoutWidth(360.0);
        self.vacant_brief_button.set_hidden(true);
        let weak_model = Rc::downgrade(&self.model);
        self.vacant_brief_button
            .set_click_action(Some(Rc::new(move || {
                if let Some(m) = weak_model.upgrade() {
                    m.copy_brief(BriefTopic::Scan);
                }
            })));
        let vacant_texts = skin::vstack(
            mtm,
            &[
                &self.vacant_title,
                &self.vacant_detail,
                &self.vacant_brief_button.control,
            ],
            StackAlignment::Leading,
            6.0,
        );
        let vacant_row = skin::hstack(
            mtm,
            &[&self.vacant_icon, &vacant_texts],
            StackAlignment::CenterY,
            14.0,
        );
        self.vacant_card.addSubview(&vacant_row);
        vacant_row.inset_all(&self.vacant_card, CARD_INSET);

        self.machines_card.addSubview(&self.machines_stack);
        self.machines_stack.inset_all(&self.machines_card, 0.0);

        let machines_section = skin::vstack(
            mtm,
            &[&machines_heading, &self.vacant_card, &self.machines_card],
            StackAlignment::Width,
            10.0,
        );
        sections_stack.addArrangedSubview(&machines_section);

        // 3. Settings footer
        let bottom_rule = skin::hairline_rule(mtm, 0.5, 0.0);
        root.addSubview(&bottom_rule);
        root.addSubview(&self.bottom_bar);

        self.screen_problem_text
            .setContentCompressionResistancePriority_forOrientation(
                PRIORITY_LOW,
                NSLayoutConstraintOrientation::Horizontal,
            );

        let footer_spacer = skin::flex_spacer(mtm, 0.0, PRIORITY_LOW);
        let bottom_row = skin::hstack(
            mtm,
            &[
                &self.screen_problem_text,
                &footer_spacer,
                &self.unlock_checkbox,
                &self.login_checkbox,
            ],
            StackAlignment::CenterY,
            16.0,
        );
        self.bottom_bar.addSubview(&bottom_row);
        bottom_row.inset_hv(&self.bottom_bar, SIDE_INSET, 12.0);

        let c = [
            scroll_area
                .topAnchor()
                .constraintEqualToAnchor(&header_band.bottomAnchor()),
            scroll_area
                .leadingAnchor()
                .constraintEqualToAnchor(&root.leadingAnchor()),
            scroll_area
                .trailingAnchor()
                .constraintEqualToAnchor(&root.trailingAnchor()),
            scroll_area
                .bottomAnchor()
                .constraintEqualToAnchor(&bottom_rule.topAnchor()),
            bottom_rule
                .leadingAnchor()
                .constraintEqualToAnchor(&root.leadingAnchor()),
            bottom_rule
                .trailingAnchor()
                .constraintEqualToAnchor(&root.trailingAnchor()),
            bottom_rule
                .bottomAnchor()
                .constraintEqualToAnchor(&self.bottom_bar.topAnchor()),
            self.bottom_bar
                .leadingAnchor()
                .constraintEqualToAnchor(&root.leadingAnchor()),
            self.bottom_bar
                .trailingAnchor()
                .constraintEqualToAnchor(&root.trailingAnchor()),
            self.bottom_bar
                .bottomAnchor()
                .constraintEqualToAnchor(&root.bottomAnchor()),
        ];
        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&c));
    }

    fn wire_actions(&self) {
        let m = Rc::downgrade(&self.model);
        self.tailnet_card.set_on_copy_link(Some(Rc::new(move || {
            if let Some(m) = m.upgrade() {
                m.copy_tailnet_link();
            }
        })));
        let m = Rc::downgrade(&self.model);
        self.tailnet_card
            .set_on_copy_error_for_ai(Some(Rc::new(move || {
                if let Some(m) = m.upgrade() {
                    m.copy_brief(BriefTopic::Tailnet);
                }
            })));

        let (m1, m2, m3, m4, m5) = (
            Rc::downgrade(&self.model),
            Rc::downgrade(&self.model),
            Rc::downgrade(&self.model),
            Rc::downgrade(&self.model),
            Rc::downgrade(&self.model),
        );
        self.gate_card.set_callbacks(GateCardActions {
            switch_action: Some(Rc::new(move |on| {
                if let Some(m) = m1.upgrade() {
                    m.switch_gate(on);
                }
            })),
            address_action: Some(Rc::new(move |addr| {
                if let Some(m) = m2.upgrade() {
                    m.set_gate_choice(addr);
                }
            })),
            copy_action: Some(Rc::new(move || {
                if let Some(m) = m3.upgrade() {
                    m.copy_gate_link();
                }
            })),
            renew_action: Some(Rc::new(move || {
                if let Some(m) = m4.upgrade() {
                    m.renew_gate_token();
                }
            })),
            port_action: Some(Rc::new(move |port, done| match m5.upgrade() {
                Some(m) => m.move_gate(port, done),
                None => done(None),
            })),
        });
        let m = Rc::downgrade(&self.model);
        self.gate_card
            .set_on_copy_error_for_ai(Some(Rc::new(move || {
                if let Some(m) = m.upgrade() {
                    m.copy_brief(BriefTopic::Gate);
                }
            })));

        let weak = self.me.clone();
        self.model
            .set_state_sink(Some(Rc::new(move |state: &HomeState| {
                if let Some(this) = weak.upgrade() {
                    this.render(state, false);
                }
            })));

        let weak = self.me.clone();
        let observer = UiLanguage::observe(move || {
            if let Some(this) = weak.upgrade() {
                let state = this.model.current_state();
                this.render(&state, false);
            }
        });
        *self._lang_observer.borrow_mut() = Some(observer);
    }

    /// Renders `state` unless it equals the last rendered state (or `force`).
    pub fn render(&self, state: &HomeState, force: bool) {
        if !force && self.drawn_state.borrow().as_ref() == Some(state) {
            return;
        }
        *self.drawn_state.borrow_mut() = Some(state.clone());

        let lang = UiLanguage::shared();
        let grants_complete = state.can_capture && state.accessibility;

        let tailnet_live = state.tailnet_link.is_some() && state.tailnet_problem.is_none();
        let gate_live = state.gate_on && state.gate_problem.is_none();
        self.tailnet_tab
            .update(state.share_mode == ShareMode::Tailnet, tailnet_live);
        self.gate_tab
            .update(state.share_mode == ShareMode::Gate, gate_live);

        let (text, ready) = headline_status(state, &lang);
        set_text(&self.state_text, &text);
        let pill_color = if ready {
            palette::mint()
        } else if tailnet_live || gate_live {
            palette::amber()
        } else {
            palette::secondary()
        };
        self.state_text.setTextColor(Some(&pill_color));
        self.state_dot
            .set_style(Style::fill(pill_color.clone(), 1.0));
        self.state_pill.set_style(Style::fill(pill_color, 0.14));

        // Permissions checklist and share section
        set_section_title(&self.share_heading, &lang.t("share.title"));
        self.grants_banner.view.setHidden(grants_complete);
        self.share_block.setHidden(!grants_complete);
        self.share_box.setHidden(!grants_complete);
        if !grants_complete {
            self.grants_banner.update(state, &lang);
        } else {
            let tailnet_shown = state.share_mode == ShareMode::Tailnet;
            self.tailnet_card.view.setHidden(!tailnet_shown);
            self.gate_card.view.setHidden(tailnet_shown);
            if tailnet_shown {
                self.tailnet_card.update(state, &lang);
            } else {
                self.gate_card.update(state, &lang);
            }
        }

        // Devices section
        set_section_title(&self.machines_title, &lang.t("devices.title"));
        let spin_now = state.discovering && state.machines.is_empty();
        self.scan_spinner.setHidden(!spin_now);
        // SAFETY: no sender argument is required.
        unsafe {
            if spin_now {
                self.scan_spinner.startAnimation(None);
            } else {
                self.scan_spinner.stopAnimation(None);
            }
        }

        match (&state.scan_problem, state.machines.is_empty()) {
            (Some(error), true) => {
                self.vacant_card.setHidden(false);
                self.machines_card.setHidden(true);
                self.drop_machine_rows();
                let offer_brief = !is_tailnet_setup_step(error);
                self.vacant_icon.setImage(
                    skin::glyph_image("exclamationmark.triangle", 22.0, Weight::Regular).as_deref(),
                );
                self.vacant_icon
                    .setContentTintColor(Some(&palette::amber()));
                set_text(&self.vacant_title, &lang.t("devices.errorTitle"));
                set_text(
                    &self.vacant_detail,
                    &if offer_brief {
                        lang.t("ai.tailscaleFailed")
                    } else {
                        error.clone()
                    },
                );
                self.vacant_brief_button.set_hidden(!offer_brief);
                if offer_brief {
                    style_brief_button(
                        &self.vacant_brief_button,
                        state.brief_copied == Some(BriefTopic::Scan),
                        &lang,
                    );
                }
            }
            (_, true) => {
                self.vacant_card.setHidden(false);
                self.machines_card.setHidden(true);
                self.drop_machine_rows();
                self.vacant_icon.setImage(
                    skin::glyph_image("binoculars|magnifyingglass", 22.0, Weight::Regular)
                        .as_deref(),
                );
                self.vacant_icon
                    .setContentTintColor(Some(&palette::accent()));
                let title = if state.discovering {
                    lang.t("devices.looking")
                } else {
                    lang.t("devices.emptyTitle")
                };
                set_text(&self.vacant_title, &title);
                set_text(&self.vacant_detail, &lang.t("devices.emptySub"));
                self.vacant_brief_button.set_hidden(true);
            }
            _ => {
                self.vacant_card.setHidden(true);
                self.machines_card.setHidden(false);
                self.reconcile_rows(state, &lang);
            }
        }

        // Footer
        set_text(
            &self.screen_problem_text,
            state.screen_problem.as_deref().unwrap_or(""),
        );
        self.screen_problem_text
            .setHidden(state.screen_problem.is_none());

        self.unlock_checkbox
            .setAttributedTitle(&checkbox_title(&lang.t("footer.remoteUnlock")));
        self.unlock_checkbox.setState(if state.unlock_helper {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        self.unlock_checkbox.setToolTip(Some(&NSString::from_str(
            &lang.t("footer.remoteUnlockHelp"),
        )));

        self.login_checkbox
            .setAttributedTitle(&checkbox_title(&lang.t("footer.launchAtLogin")));
        self.login_checkbox.setState(if state.starts_at_login {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });

        self.report_height();
    }

    fn empty_machines_stack(&self) {
        for view in self.machines_stack.arrangedSubviews().iter() {
            self.machines_stack.removeArrangedSubview(&view);
            view.removeFromSuperview();
        }
    }

    fn drop_machine_rows(&self) {
        if self.drawn_ids.borrow().is_empty() {
            return;
        }
        self.empty_machines_stack();
        self.rows_by_machine.borrow_mut().clear();
        self.drawn_ids.borrow_mut().clear();
    }

    fn row_state(state: &HomeState, id: &str) -> MachineRowState {
        MachineRowState {
            incoming: state.controller_ids.contains(id),
            opening_now: state.opening_ids.iter().any(|p| p == id),
            waking_now: state.waking_ids.iter().any(|p| p == id),
            wake_note: state.wake_notes.get(id).cloned(),
            link_copied: state.copied_machine.as_deref() == Some(id),
        }
    }

    fn reconcile_rows(&self, state: &HomeState, lang: &UiLanguage) {
        let fresh_ids: Vec<String> = state.machines.iter().map(|p| p.id.clone()).collect();
        if fresh_ids != *self.drawn_ids.borrow() {
            self.rows_by_machine
                .borrow_mut()
                .retain(|id, _| fresh_ids.contains(id));
            self.empty_machines_stack();

            for (index, machine) in state.machines.iter().enumerate() {
                if index > 0 {
                    self.machines_stack
                        .addArrangedSubview(&skin::hairline_rule(self.mtm, 0.5, 66.0));
                }
                let exists = self.rows_by_machine.borrow().contains_key(&machine.id);
                if !exists {
                    let row = MachineRow::new(
                        self.mtm,
                        machine,
                        &Self::row_state(state, &machine.id),
                        self.row_actions(),
                    );
                    self.rows_by_machine
                        .borrow_mut()
                        .insert(machine.id.clone(), row);
                }
                if let Some(row) = self.rows_by_machine.borrow().get(&machine.id) {
                    self.machines_stack.addArrangedSubview(&row.view);
                }
            }
            *self.drawn_ids.borrow_mut() = fresh_ids;
        }

        let rows = self.rows_by_machine.borrow();
        for machine in &state.machines {
            if let Some(row) = rows.get(&machine.id) {
                row.update(machine, &Self::row_state(state, &machine.id), lang);
            }
        }
    }

    fn row_actions(&self) -> MachineRowActions {
        let (m1, m2, m3, m4) = (
            Rc::downgrade(&self.model),
            Rc::downgrade(&self.model),
            Rc::downgrade(&self.model),
            Rc::downgrade(&self.model),
        );
        MachineRowActions {
            open_action: Rc::new(move |p| {
                if let Some(m) = m1.upgrade() {
                    m.connect(p);
                }
            }),
            wake_action: Rc::new(move |p| {
                if let Some(m) = m2.upgrade() {
                    m.wake(p);
                }
            }),
            copy_link_action: Rc::new(move |p| {
                if let Some(m) = m3.upgrade() {
                    m.copy_machine_link(p);
                }
            }),
            help_action: Rc::new(move || {
                if let Some(m) = m4.upgrade() {
                    m.backend()
                        .open_troubleshooting(&UiLanguage::shared().active_code());
                }
            }),
        }
    }

    /// Height the window content needs to show everything without scrolling.
    pub fn ideal_height(&self) -> f64 {
        self.base_view.layoutSubtreeIfNeeded();
        self.scroll_body.layoutSubtreeIfNeeded();
        let scroll_content = self.scroll_body.fittingSize().height;
        layout::ideal_height(scroll_content, self.bottom_bar.fittingSize().height)
    }

    fn report_height(&self) {
        let desired = self.ideal_height();
        if desired > 0.0 {
            let cb = self.height_sink.borrow().clone();
            if let Some(cb) = cb {
                cb(desired);
            }
        }
    }

    fn flip_unlock_helper(&self, desired: bool) {
        let state = self.model.current_state();
        self.render(&state, true);
        self.model.set_unlock_helper(desired);
    }

    fn flip_starts_at_login(&self, desired: bool) {
        let state = self.model.current_state();
        self.render(&state, true);
        self.model.set_starts_at_login(desired);
    }
}
