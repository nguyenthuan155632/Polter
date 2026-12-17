use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use objc2_foundation::{NSPoint, NSRect, NSSize};
use polter_ui::alert::button_tag;
use polter_ui::components::machine_subtitle;
use polter_ui::home_view::{headline_status, troubleshooting_locale_prefix};
use polter_ui::layout::*;
use polter_ui::model::{gate_link, is_tailnet_setup_step, TAILSCALE_RECONNECTING_ERROR};
use polter_ui::selftest::{is_enabled, next_random, sample_machines, DEFAULT_SEED};
use polter_ui::share_cards::{make_qr_image, validate_port};
use polter_ui::{HomeState, Machine, QrMatrix, ShareMode, UiLanguage};

static LANG: Mutex<()> = Mutex::new(());

#[test]
fn signal_bars() {
    assert_eq!(lit_bars(false, Some(59)), 3);
    assert_eq!(lit_bars(true, Some(60)), 2);
    assert_eq!(lit_bars(false, Some(149)), 2);
    assert_eq!(lit_bars(false, Some(150)), 1);
    assert_eq!(lit_bars(true, None), 2);
    assert_eq!(lit_bars(false, None), 3);
    assert_eq!(
        signal_bar_rects(),
        [
            (0.0, 0.0, 2.5, 4.0),
            (4.0, 0.0, 2.5, 7.0),
            (8.0, 0.0, 2.5, 10.0)
        ]
    );
}

#[test]
fn button_math() {
    assert_eq!(modern_gradient_alphas(false, false), (1.0, 0.90));
    assert_eq!(modern_gradient_alphas(false, true), (0.96, 0.86));
    assert_eq!(modern_gradient_alphas(true, true), (0.85, 0.78));
    assert_eq!(modern_h_pad(true, true), 0.0);
    assert_eq!(modern_h_pad(false, true), 11.0);
    assert_eq!(modern_h_pad(false, false), 14.0);
    assert_eq!(stable_width_target(50.0, 0.0, 0.0, 6.0, 11.0, 88.0), 88.0);
    assert_eq!(stable_width_target(80.0, 0.0, 0.0, 6.0, 11.0, 88.0), 104.0);
    assert_eq!(
        stable_width_target(60.0, 12.3, 0.0, 6.0, 14.0, 0.0),
        60.0 + 13.0 + 6.0 + 28.0 + 2.0
    );
    assert_eq!(
        stable_width_target(60.0, 0.0, 7.5, 4.0, 14.0, 0.0),
        60.0 + 8.0 + 4.0 + 28.0 + 2.0
    );
}

#[test]
fn window_height_fit() {
    assert_eq!(
        fitted_height(500.2, Some(1000.0), 420.0, 420.0, false),
        HeightFit::Resize(501.0)
    );
    assert_eq!(
        fitted_height(300.0, Some(1000.0), 450.0, 420.0, false),
        HeightFit::Resize(400.0)
    );
    assert_eq!(
        fitted_height(900.0, Some(1000.0), 420.0, 420.0, false),
        HeightFit::Resize(620.0)
    );
    assert_eq!(
        fitted_height(900.0, Some(500.0), 400.0, 400.0, false),
        HeightFit::Resize(452.0)
    );
    assert_eq!(
        fitted_height(900.0, Some(300.0), 400.0, 400.0, false),
        HeightFit::Resize(420.0)
    );
    assert_eq!(
        fitted_height(900.0, None, 400.0, 400.0, false),
        HeightFit::Resize(620.0)
    );
    assert_eq!(
        fitted_height(421.0, Some(1000.0), 420.0, 400.0, false),
        HeightFit::Keep
    );
    assert_eq!(
        fitted_height(500.0, Some(1000.0), 420.0, 500.4, false),
        HeightFit::Keep
    );
    assert_eq!(
        fitted_height(450.0, Some(1000.0), 600.0, 600.0, true),
        HeightFit::Keep
    );
    assert_eq!(
        fitted_height(610.0, Some(1000.0), 500.0, 500.0, true),
        HeightFit::Resize(610.0)
    );
    assert_eq!(clamp_manual_height(300.0), HEIGHT_FLOOR);
    assert_eq!(clamp_manual_height(820.0), RESIZE_HEIGHT_CAP);
    assert_eq!(clamp_manual_height(520.0), 520.0);
    assert_eq!(ideal_height(300.0, 30.0), 300.0 + 44.0 + 44.0);
    assert_eq!(ideal_height(300.0, 50.0), 300.0 + 44.0 + 51.0);
}

#[test]
fn traffic_lights() {
    assert_eq!(TRAFFIC_LIGHT_X, [18.0, 38.0, 58.0]);
    assert_eq!(traffic_light_y(true, 44.0, 14.0), 17.0);
    assert_eq!(traffic_light_y(false, 44.0, 14.0), 13.0);
    assert_eq!(traffic_light_y(false, 20.0, 14.0), 2.0);
}

#[test]
fn rect_contains_edges() {
    let r = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(10.0, 5.0));
    assert!(rect_holds(r, NSPoint::new(0.0, 0.0)));
    assert!(!rect_holds(r, NSPoint::new(10.0, 1.0)));
    assert!(!rect_holds(r, NSPoint::new(1.0, -0.1)));
}

fn matrix_with_quiet_zone(q: usize, border: usize) -> QrMatrix {
    let size = q + 2 * border;
    let mut modules = vec![false; size * size];
    for y in 0..q {
        for x in 0..q {
            modules[(y + border) * size + x + border] =
                x == 0 || y == 0 || x == q - 1 || y == q - 1 || (x * y) % 3 == 0;
        }
    }
    QrMatrix { size, modules }
}

#[test]
fn qr_geometry() {
    let m = matrix_with_quiet_zone(21, 4);
    assert_eq!(qr_crop(m.size, |x, y| m.get(x, y)), Some((4, 4, 21)));
    let small = matrix_with_quiet_zone(17, 4);
    assert_eq!(qr_crop(small.size, |x, y| small.get(x, y)), None);
    assert!(qr_is_finder(0, 0, 21) && qr_is_finder(14, 6, 21) && qr_is_finder(6, 14, 21));
    assert!(!qr_is_finder(14, 14, 21) && !qr_is_finder(7, 0, 21) && !qr_is_finder(13, 0, 21));
    let m = QR_CANVAS_SIZE / 21.0;
    assert_eq!(
        qr_module_rect(0, 20, 21),
        (-0.125, -0.125, m + 0.25, m + 0.25)
    );
    assert_eq!(
        qr_module_rect(1, 0, 21),
        (m - 0.125, 20.0 * m - 0.125, m + 0.25, m + 0.25)
    );
    let finders = qr_finders(21);
    assert_eq!(finders[1], (14, 0, CardCorner::TopRight));
    assert_eq!(finders[2], (0, 14, CardCorner::BottomLeft));
    let (ring, core) = qr_finder_rects(0, 0, 21);
    assert_eq!(ring, (0.5 * m, 14.0 * m + 0.5 * m, 6.0 * m, 6.0 * m));
    assert_eq!(core, (2.0 * m, 14.0 * m + 2.0 * m, 3.0 * m, 3.0 * m));
}

#[test]
fn qr_image_renders_headless() {
    let img = make_qr_image(&matrix_with_quiet_zone(25, 2)).expect("image");
    assert_eq!(objc2_core_graphics::CGImage::width(Some(&img)), 352);
    assert!(make_qr_image(&matrix_with_quiet_zone(20, 0)).is_none());
    assert!(make_qr_image(&QrMatrix {
        size: 21,
        modules: vec![true; 10]
    })
    .is_none());
}

#[test]
fn port_validation() {
    assert_eq!(validate_port(" 8080\n"), Some(8080));
    assert_eq!(validate_port("1024"), Some(1024));
    assert_eq!(validate_port("65535"), Some(65535));
    assert_eq!(validate_port("+2000"), Some(2000));
    assert_eq!(validate_port("1023"), None);
    assert_eq!(validate_port("65536"), None);
    assert_eq!(validate_port("7443"), None);
    assert_eq!(validate_port("17581"), None);
    assert_eq!(validate_port("abc"), None);
    assert_eq!(validate_port(""), None);
}

#[test]
fn small_helpers() {
    assert_eq!(
        gate_link("10.0.0.5", 7444, "t"),
        "http://10.0.0.5:7444/?token=t"
    );
    assert!(is_tailnet_setup_step(
        "enable at https://login.tailscale.com/admin/dns"
    ));
    assert!(is_tailnet_setup_step("Tailscale is not connected."));
    assert!(is_tailnet_setup_step("Set up Tailscale to continue."));
    assert!(is_tailnet_setup_step(TAILSCALE_RECONNECTING_ERROR));
    assert!(!is_tailnet_setup_step("serve failed"));
    assert_eq!(troubleshooting_locale_prefix("zh-Hant"), "/zh-tw");
    assert_eq!(troubleshooting_locale_prefix("en"), "");
    assert_eq!(
        (button_tag(0), button_tag(2), button_tag(4)),
        (1000, 1002, 1004)
    );
    assert!(is_enabled(&["x", "--ui-fuzz"]) && !is_enabled(&["x"]));
}

#[test]
fn fuzz_prng_is_splitmix64() {
    let mut s = 0u64;
    assert_eq!(next_random(&mut s), 0xE220_A839_7B1D_CDAF);
    assert_eq!(next_random(&mut s), 0x6E78_9E6A_A1B9_65F4);
    assert_eq!(DEFAULT_SEED, 0x5441494C52454D31);
}

fn state() -> HomeState {
    HomeState {
        language_tag: "en".into(),
        mac_name: "Mac".into(),
        tailnet_link: Some("https://x".into()),
        tailnet_problem: None,
        screen_problem: None,
        can_capture: true,
        accessibility: true,
        starts_at_login: false,
        unlock_helper: false,
        connections: 0,
        machines: Vec::new(),
        controller_ids: Default::default(),
        opening_ids: Vec::new(),
        waking_ids: Vec::new(),
        wake_notes: Default::default(),
        copied_machine: None,
        discovering: false,
        scan_problem: None,
        copied: false,
        gate_on: false,
        gate_port: 7444,
        gate_token: String::new(),
        gate_addresses: Vec::new(),
        gate_choice: String::new(),
        gate_problem: None,
        gate_copied: false,
        share_mode: ShareMode::Tailnet,
        brief_copied: None,
    }
}

#[test]
fn status_pill_text() {
    let _g = LANG.lock().unwrap_or_else(|e| e.into_inner());
    let lang = UiLanguage::shared();
    lang.set_forced_code(Some("en"));
    let mut s = state();
    assert_eq!(headline_status(&s, &lang), ("Ready".into(), true));
    s.connections = 2;
    assert_eq!(headline_status(&s, &lang), ("2 connected".into(), true));
    s.accessibility = false;
    assert_eq!(headline_status(&s, &lang), ("Setup needed".into(), false));
    s.tailnet_problem = Some("x".into());
    assert_eq!(headline_status(&s, &lang), ("Offline".into(), false));
    s.gate_on = true;
    assert_eq!(headline_status(&s, &lang).0, "Setup needed");
}

#[test]
fn machine_subtitles() {
    let _g = LANG.lock().unwrap_or_else(|e| e.into_inner());
    let lang = UiLanguage::shared();
    lang.set_forced_code(Some("en"));
    let now = SystemTime::now();
    let machines = sample_machines();
    let sub = |p: &Machine, incoming: bool| machine_subtitle(p, incoming, &lang, now);
    assert_eq!(sub(&machines[0], false).base, "12 ms");
    let w = sub(&machines[1], false);
    assert_eq!(w.derp_caption, "Connected · 95 ms · DERP (tok)");
    assert!(w.via_derp && w.viewing_it);
    let mut off = machines[2].clone();
    off.seen_at = now.checked_sub(Duration::from_secs(7200));
    assert_eq!(sub(&off, false).base, "Offline · 2h ago");
    assert_eq!(sub(&machines[4], true).base, "Controlling this Mac");
    let mut relay = machines[0].clone();
    relay.ping_ms = None;
    relay.path_kind = Some("relay: ".into());
    assert_eq!(sub(&relay, false).derp_caption, "DERP");
    relay.path_kind = None;
    assert_eq!(sub(&relay, false).base, "Online");
    relay.available = false;
    relay.seen_at = None;
    assert_eq!(sub(&relay, false).base, "Offline");
}
