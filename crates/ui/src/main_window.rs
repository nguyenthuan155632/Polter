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
    hub_theme, PeerRow, PeerRowActions, PeerRowState, PermissionsBanner, PinExt, ShareTabButton,
    StackAlignment, Weight, DEFAULT_LOW, REQUIRED,
};
use crate::controls::{ActionTarget, ModernButton, Style, ThemedView, Variant};
use crate::ghost_mark::GhostMarkView;
use crate::language::{AppLanguage, LanguageObserver};
use crate::layout::{self, INITIAL_HEIGHT, TITLEBAR_HEIGHT, WINDOW_WIDTH};
use crate::model::{
    is_simple_tailscale_prerequisite, AiCopyTarget, HubState, HubViewModel, ShareTab,
};
use crate::palette;
use crate::share_cards::{
    configure_ai_copy_button, DirectCardCallbacks, DirectShareCard, TailscaleShareCard,
};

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
pub fn status_text(state: &HubState, lang: &AppLanguage) -> (String, bool) {
    let permissions_ready = state.screen_recording && state.accessibility;
    let ts_active = state.remote_url.is_some() && state.network_error.is_none();
    let dn_active = state.direct_enabled && state.direct_error.is_none();
    let online = ts_active || dn_active;
    let ready = online && permissions_ready;
    let text = if !online {
        lang.t("status.offline")
    } else if !permissions_ready {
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
const HEADER_CENTER_OFFSET: f64 = layout::TRAFFIC_LIGHT_CENTER_FROM_TOP - TITLEBAR_HEIGHT / 2.0;
/// Inner padding of the cards.
const CARD_INSET: f64 = 18.0;
/// Corner radius of the cards.
const CARD_RADIUS: f64 = 16.0;

/// Shows `text` as a section title: small capitals with wide tracking.
fn set_section_title(label: &NSTextField, text: &str) {
    let font = hub_theme::rounded_font(11.0, Weight::Semibold);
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
    let font = hub_theme::system_font(12.5, Weight::Regular, false);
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
pub struct HubViewController {
    /// View controller to install as the window's content view controller.
    pub controller: Retained<NSViewController>,
    /// The view model.
    pub model: Rc<HubViewModel>,
    me: RcWeak<HubViewController>,
    mtm: MainThreadMarker,
    on_desired_height: RefCell<Option<HeightHandler>>,

    /// Root view.
    pub root_view: Retained<ThemedView>,
    share_tabs_track: Retained<ThemedView>,
    /// Tailscale tab segment.
    pub tailscale_tab_btn: ShareTabButton,
    /// LAN / VPN tab segment.
    pub direct_tab_btn: ShareTabButton,
    status_pill: Retained<ThemedView>,
    status_dot: Retained<ThemedView>,
    /// Status chip label.
    pub status_label: Retained<NSTextField>,

    document_view: Retained<ThemedView>,

    share_section: Retained<NSStackView>,
    share_title_label: Retained<NSTextField>,
    /// Permissions checklist.
    pub permissions_banner: PermissionsBanner,
    /// Share card container.
    pub share_card: Retained<ThemedView>,
    /// Tailscale share card.
    pub tailscale_card: TailscaleShareCard,
    /// Direct share card.
    pub direct_card: Rc<DirectShareCard>,

    devices_title_label: Retained<NSTextField>,
    devices_spinner: Retained<NSProgressIndicator>,
    /// Empty / error card of the devices section.
    pub empty_card: Retained<ThemedView>,
    empty_icon_view: Retained<NSImageView>,
    empty_title_label: Retained<NSTextField>,
    empty_subtitle_label: Retained<NSTextField>,
    empty_ai_copy_button: ModernButton,
    /// Card listing the peers.
    pub peers_card: Retained<ThemedView>,
    peers_stack: Retained<NSStackView>,

    footer_bar: Retained<ThemedView>,
    display_error_label: Retained<NSTextField>,
    /// "Remote unlock" checkbox.
    pub remote_unlock_checkbox: Retained<NSButton>,
    /// "Launch at login" checkbox.
    pub launch_at_login_checkbox: Retained<NSButton>,
    _checkbox_targets: [Retained<ActionTarget>; 2],
    _lang_observer: RefCell<Option<LanguageObserver>>,

    peer_rows_by_id: RefCell<HashMap<String, PeerRow>>,
    rendered_peer_ids: RefCell<Vec<String>>,
    rendered_state: RefCell<Option<HubState>>,
}

impl HubViewController {
    /// Builds the hierarchy, binds the model and renders once.
    pub fn new(
        mtm: MainThreadMarker,
        model: Rc<HubViewModel>,
        on_desired_height: Option<Rc<dyn Fn(f64)>>,
    ) -> Rc<HubViewController> {
        let lang = AppLanguage::shared();
        let backend = model.backend().clone();
        let encoder_backend = backend.clone();
        let encoder: crate::model::QrEncoder =
            Rc::new(move |text: &str| encoder_backend.qr_matrix(text));

        let this = Rc::new_cyclic(|me: &RcWeak<HubViewController>| {
            let root_view = ThemedView::new(
                mtm,
                NSRect::new(
                    NSPoint::new(0.0, 0.0),
                    NSSize::new(WINDOW_WIDTH, INITIAL_HEIGHT),
                ),
                false,
                false,
                true,
                Style::WindowBackground,
            );
            let share_tabs_track = ThemedView::new(
                mtm,
                NSRect::ZERO,
                false,
                true,
                false,
                Style::fill(palette::raised(), 1.0),
            );
            let status_pill = ThemedView::new(mtm, NSRect::ZERO, false, true, false, Style::None);
            let status_dot = hub_theme::make_dot(mtm, 7.0, palette::mint());
            let status_label =
                hub_theme::heading(mtm, "", 12.0, Weight::Semibold, &palette::text());

            let scroll_view = NSScrollView::new(mtm);
            let document_view = ThemedView::new(mtm, NSRect::ZERO, true, false, false, Style::None);
            let body_stack = hub_theme::vstack(mtm, &[], StackAlignment::Width, 22.0);

            let share_section = hub_theme::vstack(mtm, &[], StackAlignment::Width, 10.0);
            let share_title_label =
                hub_theme::label(mtm, "", 11.0, Weight::Semibold, &palette::secondary());
            let share_card = hub_theme::make_card(mtm, false, CARD_RADIUS, true);
            let tailscale_card =
                TailscaleShareCard::new(mtm, &backend.local_device_type(), encoder.clone());
            let direct_card = DirectShareCard::new(mtm, encoder);

            let devices_title_label =
                hub_theme::label(mtm, "", 11.0, Weight::Semibold, &palette::secondary());
            let devices_spinner = NSProgressIndicator::new(mtm);
            let empty_card = hub_theme::make_card(mtm, false, CARD_RADIUS, false);
            let empty_icon_view = NSImageView::new(mtm);
            let empty_title_label =
                hub_theme::heading(mtm, "", 14.0, Weight::Semibold, &palette::text());
            let empty_subtitle_label = hub_theme::make_label(
                mtm,
                "",
                12.5,
                Weight::Regular,
                false,
                &palette::secondary(),
                false,
            );
            let empty_ai_copy_button = ModernButton::new(
                mtm,
                Variant::Secondary,
                true,
                None,
                &lang.t("ai.copy"),
                None,
                None,
            );
            let peers_card = hub_theme::make_card(mtm, false, CARD_RADIUS, true);
            let peers_stack = hub_theme::vstack(mtm, &[], StackAlignment::Width, 0.0);

            let footer_bar = ThemedView::with_style(mtm, Style::FooterBar);
            let display_error_label =
                hub_theme::label(mtm, "", 12.0, Weight::Regular, &palette::coral());

            let weak = me.clone();
            let remote_target = ActionTarget::new(mtm, move |sender| {
                let Some(this) = weak.upgrade() else { return };
                let on = sender
                    .and_then(|s| s.downcast_ref::<NSButton>())
                    .is_some_and(|b| b.state() == NSControlStateValueOn);
                this.toggle_remote_unlock(on);
            });
            let weak = me.clone();
            let login_target = ActionTarget::new(mtm, move |sender| {
                let Some(this) = weak.upgrade() else { return };
                let on = sender
                    .and_then(|s| s.downcast_ref::<NSButton>())
                    .is_some_and(|b| b.state() == NSControlStateValueOn);
                this.toggle_launch_at_login(on);
            });
            let remote_unlock_checkbox = make_checkbox(mtm, &remote_target);
            let launch_at_login_checkbox = make_checkbox(mtm, &login_target);

            let model_tab = model.clone();
            let weak_model = Rc::downgrade(&model_tab);
            let tailscale_tab_btn = ShareTabButton::new(
                mtm,
                "Tailscale",
                Rc::new(move || {
                    if let Some(m) = weak_model.upgrade() {
                        m.set_share_tab(ShareTab::Tailscale);
                    }
                }),
            );
            let weak_model = Rc::downgrade(&model_tab);
            let direct_tab_btn = ShareTabButton::new(
                mtm,
                "LAN / VPN",
                Rc::new(move || {
                    if let Some(m) = weak_model.upgrade() {
                        m.set_share_tab(ShareTab::Direct);
                    }
                }),
            );

            let weak_model = Rc::downgrade(&model_tab);
            let permissions_banner = PermissionsBanner::new(
                mtm,
                Rc::new(move |kind: &str| {
                    if let Some(m) = weak_model.upgrade() {
                        m.request_permission(kind);
                    }
                }),
            );

            let controller = NSViewController::new(mtm);
            controller.setView(&root_view);

            let vc = HubViewController {
                controller,
                model: model.clone(),
                me: me.clone(),
                mtm,
                on_desired_height: RefCell::new(on_desired_height),
                root_view,
                share_tabs_track,
                tailscale_tab_btn,
                direct_tab_btn,
                status_pill,
                status_dot,
                status_label,
                document_view,
                share_section,
                share_title_label,
                permissions_banner,
                share_card,
                tailscale_card,
                direct_card,
                devices_title_label,
                devices_spinner,
                empty_card,
                empty_icon_view,
                empty_title_label,
                empty_subtitle_label,
                empty_ai_copy_button,
                peers_card,
                peers_stack,
                footer_bar,
                display_error_label,
                remote_unlock_checkbox,
                launch_at_login_checkbox,
                _checkbox_targets: [remote_target, login_target],
                _lang_observer: RefCell::new(None),
                peer_rows_by_id: RefCell::new(HashMap::new()),
                rendered_peer_ids: RefCell::new(Vec::new()),
                rendered_state: RefCell::new(None),
            };
            vc.build_hierarchy(&scroll_view, &body_stack);
            vc
        });
        this.bind_callbacks();
        let state = this.model.make_state();
        this.render(&state, true);
        this
    }

    /// Replaces the desired-height callback.
    pub fn set_on_desired_height(&self, f: Option<Rc<dyn Fn(f64)>>) {
        *self.on_desired_height.borrow_mut() = f;
    }

    fn build_hierarchy(&self, scroll_view: &NSScrollView, body_stack: &NSStackView) {
        let mtm = self.mtm;
        let root: &NSView = &self.root_view;
        let weak_model = Rc::downgrade(&self.model);
        self.root_view
            .set_on_refresh_shortcut(Some(Rc::new(move || {
                if let Some(m) = weak_model.upgrade() {
                    m.refresh_peers(false, false);
                }
            })));

        // 1. Header band: ghost mark and product name after the window buttons, status chip at
        // the trailing edge.
        let header_band = ThemedView::with_style(mtm, Style::FooterBar);
        root.addSubview(&header_band);
        let ghost = GhostMarkView::new(mtm, 24.0);
        let brand_label = hub_theme::heading(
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
        let brand_stack =
            hub_theme::hstack(mtm, &[&ghost, &brand_label], StackAlignment::CenterY, 8.0);
        header_band.addSubview(&brand_stack);

        let status_stack = hub_theme::hstack(
            mtm,
            &[&self.status_dot, &self.status_label],
            StackAlignment::CenterY,
            6.0,
        );
        self.status_pill.addSubview(&status_stack);
        status_stack.pin_edges_hv(&self.status_pill, 11.0, 5.0);
        header_band.addSubview(&self.status_pill);

        let header_divider = hub_theme::make_divider(mtm, 0.5, 0.0);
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
                .constraintEqualToConstant(TITLEBAR_HEIGHT),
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
            self.status_pill
                .leadingAnchor()
                .constraintGreaterThanOrEqualToAnchor_constant(&brand_stack.trailingAnchor(), 10.0),
            self.status_pill
                .trailingAnchor()
                .constraintEqualToAnchor_constant(&header_band.trailingAnchor(), -14.0),
            self.status_pill
                .centerYAnchor()
                .constraintEqualToAnchor_constant(
                    &header_band.centerYAnchor(),
                    HEADER_CENTER_OFFSET,
                ),
        ];
        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&c));

        // 2. ScrollView & Body
        scroll_view.setTranslatesAutoresizingMaskIntoConstraints(false);
        scroll_view.setDrawsBackground(false);
        scroll_view.setHasVerticalScroller(true);
        scroll_view.setHasHorizontalScroller(false);
        scroll_view.setAutohidesScrollers(true);
        scroll_view.setBorderType(NSBorderType::NoBorder);
        scroll_view.setScrollerStyle(NSScrollerStyle::Overlay);
        root.addSubview(scroll_view);

        scroll_view.setDocumentView(Some(&self.document_view));
        self.document_view.addSubview(body_stack);
        self.document_view
            .widthAnchor()
            .constraintEqualToAnchor(&scroll_view.contentView().widthAnchor())
            .setActive(true);
        body_stack.pin_edges(&self.document_view, 18.0, SIDE_INSET, 22.0, SIDE_INSET);

        // Permissions checklist (shown until both permissions are granted)
        body_stack.addArrangedSubview(&self.permissions_banner.view);

        // Share section: title and tabs on one line, the card below
        let tabs_stack = hub_theme::hstack(
            mtm,
            &[
                &self.tailscale_tab_btn.control,
                &self.direct_tab_btn.control,
            ],
            StackAlignment::CenterY,
            2.0,
        );
        self.share_tabs_track.addSubview(&tabs_stack);
        tabs_stack.pin_edges_inset(&self.share_tabs_track, 3.0);
        self.share_title_label
            .setContentCompressionResistancePriority_forOrientation(
                DEFAULT_LOW,
                NSLayoutConstraintOrientation::Horizontal,
            );
        let share_header_spacer = hub_theme::make_spacer(mtm, 8.0, 1.0);
        let share_header = hub_theme::hstack(
            mtm,
            &[
                &self.share_title_label,
                &share_header_spacer,
                &self.share_tabs_track,
            ],
            StackAlignment::CenterY,
            8.0,
        );

        let share_card_content = hub_theme::vstack(
            mtm,
            &[&self.tailscale_card.view, &self.direct_card.view],
            StackAlignment::Width,
            0.0,
        );
        self.share_card.addSubview(&share_card_content);
        share_card_content.pin_edges_inset(&self.share_card, CARD_INSET);
        self.share_section.addArrangedSubview(&share_header);
        self.share_section.addArrangedSubview(&self.share_card);
        body_stack.addArrangedSubview(&self.share_section);

        // Devices section
        self.devices_spinner
            .setStyle(NSProgressIndicatorStyle::Spinning);
        self.devices_spinner.setControlSize(NSControlSize::Mini);
        self.devices_spinner
            .setTranslatesAutoresizingMaskIntoConstraints(false);
        self.devices_spinner.setHidden(true);
        self.devices_title_label
            .setContentHuggingPriority_forOrientation(
                REQUIRED,
                NSLayoutConstraintOrientation::Horizontal,
            );
        let header_spacer = hub_theme::make_spacer(mtm, 0.0, 1.0);
        let devices_header = hub_theme::hstack(
            mtm,
            &[
                &self.devices_title_label,
                &self.devices_spinner,
                &header_spacer,
            ],
            StackAlignment::CenterY,
            6.0,
        );

        self.empty_icon_view
            .setTranslatesAutoresizingMaskIntoConstraints(false);
        self.empty_icon_view
            .setContentHuggingPriority_forOrientation(
                REQUIRED,
                NSLayoutConstraintOrientation::Horizontal,
            );
        self.empty_icon_view
            .setContentCompressionResistancePriority_forOrientation(
                REQUIRED,
                NSLayoutConstraintOrientation::Horizontal,
            );
        self.empty_subtitle_label.setPreferredMaxLayoutWidth(360.0);
        self.empty_ai_copy_button.set_hidden(true);
        let weak_model = Rc::downgrade(&self.model);
        self.empty_ai_copy_button
            .set_on_click(Some(Rc::new(move || {
                if let Some(m) = weak_model.upgrade() {
                    m.copy_troubleshooting_for_ai(AiCopyTarget::Discovery);
                }
            })));
        let empty_text_stack = hub_theme::vstack(
            mtm,
            &[
                &self.empty_title_label,
                &self.empty_subtitle_label,
                &self.empty_ai_copy_button.control,
            ],
            StackAlignment::Leading,
            6.0,
        );
        let empty_row = hub_theme::hstack(
            mtm,
            &[&self.empty_icon_view, &empty_text_stack],
            StackAlignment::CenterY,
            14.0,
        );
        self.empty_card.addSubview(&empty_row);
        empty_row.pin_edges_inset(&self.empty_card, CARD_INSET);

        self.peers_card.addSubview(&self.peers_stack);
        self.peers_stack.pin_edges_inset(&self.peers_card, 0.0);

        let devices_section = hub_theme::vstack(
            mtm,
            &[&devices_header, &self.empty_card, &self.peers_card],
            StackAlignment::Width,
            10.0,
        );
        body_stack.addArrangedSubview(&devices_section);

        // 3. Settings footer
        let footer_divider = hub_theme::make_divider(mtm, 0.5, 0.0);
        root.addSubview(&footer_divider);
        root.addSubview(&self.footer_bar);

        self.display_error_label
            .setContentCompressionResistancePriority_forOrientation(
                DEFAULT_LOW,
                NSLayoutConstraintOrientation::Horizontal,
            );

        let footer_spacer = hub_theme::make_spacer(mtm, 0.0, DEFAULT_LOW);
        let footer_stack = hub_theme::hstack(
            mtm,
            &[
                &self.display_error_label,
                &footer_spacer,
                &self.remote_unlock_checkbox,
                &self.launch_at_login_checkbox,
            ],
            StackAlignment::CenterY,
            16.0,
        );
        self.footer_bar.addSubview(&footer_stack);
        footer_stack.pin_edges_hv(&self.footer_bar, SIDE_INSET, 12.0);

        let c = [
            scroll_view
                .topAnchor()
                .constraintEqualToAnchor(&header_band.bottomAnchor()),
            scroll_view
                .leadingAnchor()
                .constraintEqualToAnchor(&root.leadingAnchor()),
            scroll_view
                .trailingAnchor()
                .constraintEqualToAnchor(&root.trailingAnchor()),
            scroll_view
                .bottomAnchor()
                .constraintEqualToAnchor(&footer_divider.topAnchor()),
            footer_divider
                .leadingAnchor()
                .constraintEqualToAnchor(&root.leadingAnchor()),
            footer_divider
                .trailingAnchor()
                .constraintEqualToAnchor(&root.trailingAnchor()),
            footer_divider
                .bottomAnchor()
                .constraintEqualToAnchor(&self.footer_bar.topAnchor()),
            self.footer_bar
                .leadingAnchor()
                .constraintEqualToAnchor(&root.leadingAnchor()),
            self.footer_bar
                .trailingAnchor()
                .constraintEqualToAnchor(&root.trailingAnchor()),
            self.footer_bar
                .bottomAnchor()
                .constraintEqualToAnchor(&root.bottomAnchor()),
        ];
        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&c));
    }

    fn bind_callbacks(&self) {
        let m = Rc::downgrade(&self.model);
        self.tailscale_card.set_on_copy_link(Some(Rc::new(move || {
            if let Some(m) = m.upgrade() {
                m.copy_url();
            }
        })));
        let m = Rc::downgrade(&self.model);
        self.tailscale_card
            .set_on_copy_error_for_ai(Some(Rc::new(move || {
                if let Some(m) = m.upgrade() {
                    m.copy_troubleshooting_for_ai(AiCopyTarget::Tailscale);
                }
            })));

        let (m1, m2, m3, m4, m5) = (
            Rc::downgrade(&self.model),
            Rc::downgrade(&self.model),
            Rc::downgrade(&self.model),
            Rc::downgrade(&self.model),
            Rc::downgrade(&self.model),
        );
        self.direct_card.set_callbacks(DirectCardCallbacks {
            on_toggle_enabled: Some(Rc::new(move |on| {
                if let Some(m) = m1.upgrade() {
                    m.set_direct_enabled(on);
                }
            })),
            on_select_address: Some(Rc::new(move |addr| {
                if let Some(m) = m2.upgrade() {
                    m.set_selected_direct_address(addr);
                }
            })),
            on_copy_link: Some(Rc::new(move || {
                if let Some(m) = m3.upgrade() {
                    m.copy_direct_url();
                }
            })),
            on_rotate_token: Some(Rc::new(move || {
                if let Some(m) = m4.upgrade() {
                    m.rotate_direct_token();
                }
            })),
            on_set_port: Some(Rc::new(move |port, done| match m5.upgrade() {
                Some(m) => m.set_direct_port(port, done),
                None => done(None),
            })),
        });
        let m = Rc::downgrade(&self.model);
        self.direct_card
            .set_on_copy_error_for_ai(Some(Rc::new(move || {
                if let Some(m) = m.upgrade() {
                    m.copy_troubleshooting_for_ai(AiCopyTarget::Direct);
                }
            })));

        let weak = self.me.clone();
        self.model
            .set_on_change(Some(Rc::new(move |state: &HubState| {
                if let Some(this) = weak.upgrade() {
                    this.render(state, false);
                }
            })));

        let weak = self.me.clone();
        let observer = AppLanguage::observe(move || {
            if let Some(this) = weak.upgrade() {
                let state = this.model.make_state();
                this.render(&state, false);
            }
        });
        *self._lang_observer.borrow_mut() = Some(observer);
    }

    /// Renders `state` unless it equals the last rendered state (or `force`).
    pub fn render(&self, state: &HubState, force: bool) {
        if !force && self.rendered_state.borrow().as_ref() == Some(state) {
            return;
        }
        *self.rendered_state.borrow_mut() = Some(state.clone());

        let lang = AppLanguage::shared();
        let permissions_ready = state.screen_recording && state.accessibility;

        let ts_active = state.remote_url.is_some() && state.network_error.is_none();
        let dn_active = state.direct_enabled && state.direct_error.is_none();
        self.tailscale_tab_btn
            .update(state.share_tab == ShareTab::Tailscale, ts_active);
        self.direct_tab_btn
            .update(state.share_tab == ShareTab::Direct, dn_active);

        let (text, ready) = status_text(state, &lang);
        set_text(&self.status_label, &text);
        let status_color = if ready {
            palette::mint()
        } else if ts_active || dn_active {
            palette::amber()
        } else {
            palette::secondary()
        };
        self.status_label.setTextColor(Some(&status_color));
        self.status_dot
            .set_style(Style::fill(status_color.clone(), 1.0));
        self.status_pill.set_style(Style::fill(status_color, 0.14));

        // Permissions checklist and share section
        set_section_title(&self.share_title_label, &lang.t("share.title"));
        self.permissions_banner.view.setHidden(permissions_ready);
        self.share_section.setHidden(!permissions_ready);
        self.share_card.setHidden(!permissions_ready);
        if !permissions_ready {
            self.permissions_banner.update(state, &lang);
        } else {
            let show_tailscale = state.share_tab == ShareTab::Tailscale;
            self.tailscale_card.view.setHidden(!show_tailscale);
            self.direct_card.view.setHidden(show_tailscale);
            if show_tailscale {
                self.tailscale_card.update(state, &lang);
            } else {
                self.direct_card.update(state, &lang);
            }
        }

        // Devices section
        set_section_title(&self.devices_title_label, &lang.t("devices.title"));
        let show_spinner = state.discovering && state.peers.is_empty();
        self.devices_spinner.setHidden(!show_spinner);
        // SAFETY: no sender argument is required.
        unsafe {
            if show_spinner {
                self.devices_spinner.startAnimation(None);
            } else {
                self.devices_spinner.stopAnimation(None);
            }
        }

        match (&state.discovery_error, state.peers.is_empty()) {
            (Some(error), true) => {
                self.empty_card.setHidden(false);
                self.peers_card.setHidden(true);
                self.clear_peer_rows_if_needed();
                let show_ai = !is_simple_tailscale_prerequisite(error);
                self.empty_icon_view.setImage(
                    hub_theme::symbol_image("exclamationmark.triangle", 22.0, Weight::Regular)
                        .as_deref(),
                );
                self.empty_icon_view
                    .setContentTintColor(Some(&palette::amber()));
                set_text(&self.empty_title_label, &lang.t("devices.errorTitle"));
                set_text(
                    &self.empty_subtitle_label,
                    &if show_ai {
                        lang.t("ai.tailscaleFailed")
                    } else {
                        error.clone()
                    },
                );
                self.empty_ai_copy_button.set_hidden(!show_ai);
                if show_ai {
                    configure_ai_copy_button(
                        &self.empty_ai_copy_button,
                        state.ai_copied_target == Some(AiCopyTarget::Discovery),
                        &lang,
                    );
                }
            }
            (_, true) => {
                self.empty_card.setHidden(false);
                self.peers_card.setHidden(true);
                self.clear_peer_rows_if_needed();
                self.empty_icon_view.setImage(
                    hub_theme::symbol_image("binoculars|magnifyingglass", 22.0, Weight::Regular)
                        .as_deref(),
                );
                self.empty_icon_view
                    .setContentTintColor(Some(&palette::accent()));
                let title = if state.discovering {
                    lang.t("devices.looking")
                } else {
                    lang.t("devices.emptyTitle")
                };
                set_text(&self.empty_title_label, &title);
                set_text(&self.empty_subtitle_label, &lang.t("devices.emptySub"));
                self.empty_ai_copy_button.set_hidden(true);
            }
            _ => {
                self.empty_card.setHidden(true);
                self.peers_card.setHidden(false);
                self.sync_peer_rows(state, &lang);
            }
        }

        // Footer
        set_text(
            &self.display_error_label,
            state.display_error.as_deref().unwrap_or(""),
        );
        self.display_error_label
            .setHidden(state.display_error.is_none());

        self.remote_unlock_checkbox
            .setAttributedTitle(&checkbox_title(&lang.t("footer.remoteUnlock")));
        self.remote_unlock_checkbox
            .setState(if state.lock_screen_access {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        self.remote_unlock_checkbox
            .setToolTip(Some(&NSString::from_str(
                &lang.t("footer.remoteUnlockHelp"),
            )));

        self.launch_at_login_checkbox
            .setAttributedTitle(&checkbox_title(&lang.t("footer.launchAtLogin")));
        self.launch_at_login_checkbox
            .setState(if state.launch_at_login {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });

        self.notify_desired_height();
    }

    fn remove_all_peer_stack_subviews(&self) {
        for view in self.peers_stack.arrangedSubviews().iter() {
            self.peers_stack.removeArrangedSubview(&view);
            view.removeFromSuperview();
        }
    }

    fn clear_peer_rows_if_needed(&self) {
        if self.rendered_peer_ids.borrow().is_empty() {
            return;
        }
        self.remove_all_peer_stack_subviews();
        self.peer_rows_by_id.borrow_mut().clear();
        self.rendered_peer_ids.borrow_mut().clear();
    }

    fn row_state(state: &HubState, id: &str) -> PeerRowState {
        PeerRowState {
            incoming: state.incoming_peer_ids.contains(id),
            is_connecting: state.connecting_peer_ids.iter().any(|p| p == id),
            is_waking: state.waking_peer_ids.iter().any(|p| p == id),
            wake_feedback: state.peer_wake_feedback.get(id).cloned(),
            copied_url: state.copied_peer_id.as_deref() == Some(id),
        }
    }

    fn sync_peer_rows(&self, state: &HubState, lang: &AppLanguage) {
        let new_ids: Vec<String> = state.peers.iter().map(|p| p.id.clone()).collect();
        if new_ids != *self.rendered_peer_ids.borrow() {
            self.peer_rows_by_id
                .borrow_mut()
                .retain(|id, _| new_ids.contains(id));
            self.remove_all_peer_stack_subviews();

            for (index, peer) in state.peers.iter().enumerate() {
                if index > 0 {
                    self.peers_stack
                        .addArrangedSubview(&hub_theme::make_divider(self.mtm, 0.5, 66.0));
                }
                let exists = self.peer_rows_by_id.borrow().contains_key(&peer.id);
                if !exists {
                    let row = PeerRow::new(
                        self.mtm,
                        peer,
                        &Self::row_state(state, &peer.id),
                        self.peer_actions(),
                    );
                    self.peer_rows_by_id
                        .borrow_mut()
                        .insert(peer.id.clone(), row);
                }
                if let Some(row) = self.peer_rows_by_id.borrow().get(&peer.id) {
                    self.peers_stack.addArrangedSubview(&row.view);
                }
            }
            *self.rendered_peer_ids.borrow_mut() = new_ids;
        }

        let rows = self.peer_rows_by_id.borrow();
        for peer in &state.peers {
            if let Some(row) = rows.get(&peer.id) {
                row.update(peer, &Self::row_state(state, &peer.id), lang);
            }
        }
    }

    fn peer_actions(&self) -> PeerRowActions {
        let (m1, m2, m3, m4) = (
            Rc::downgrade(&self.model),
            Rc::downgrade(&self.model),
            Rc::downgrade(&self.model),
            Rc::downgrade(&self.model),
        );
        PeerRowActions {
            on_connect: Rc::new(move |p| {
                if let Some(m) = m1.upgrade() {
                    m.connect(p);
                }
            }),
            on_wake: Rc::new(move |p| {
                if let Some(m) = m2.upgrade() {
                    m.wake(p);
                }
            }),
            on_copy_url: Rc::new(move |p| {
                if let Some(m) = m3.upgrade() {
                    m.copy_peer_url(p);
                }
            }),
            on_open_troubleshooting: Rc::new(move || {
                if let Some(m) = m4.upgrade() {
                    m.backend()
                        .open_troubleshooting(&AppLanguage::shared().resolved_code());
                }
            }),
        }
    }

    /// Height the window content needs to show everything without scrolling.
    pub fn natural_content_height(&self) -> f64 {
        self.root_view.layoutSubtreeIfNeeded();
        self.document_view.layoutSubtreeIfNeeded();
        let scroll_content = self.document_view.fittingSize().height;
        layout::natural_content_height(scroll_content, self.footer_bar.fittingSize().height)
    }

    fn notify_desired_height(&self) {
        let desired = self.natural_content_height();
        if desired > 0.0 {
            let cb = self.on_desired_height.borrow().clone();
            if let Some(cb) = cb {
                cb(desired);
            }
        }
    }

    fn toggle_remote_unlock(&self, desired: bool) {
        let state = self.model.make_state();
        self.render(&state, true);
        self.model.set_lock_screen_access(desired);
    }

    fn toggle_launch_at_login(&self, desired: bool) {
        let state = self.model.make_state();
        self.render(&state, true);
        self.model.set_launch_at_login(desired);
    }
}
