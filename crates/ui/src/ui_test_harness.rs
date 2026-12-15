//! In-process GUI smoke test and seeded UI fuzzer (`--ui-smoke`, `--ui-fuzz [--seed N] [--steps N]`).

use std::io::Write;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use objc2_app_kit::{NSAppearance, NSAppearanceCustomization, NSApplication};
use objc2_foundation::{MainThreadMarker, NSDate, NSPoint, NSRect, NSRunLoop, NSSize};

use crate::language::AppLanguage;
use crate::layout::{self, MAX_MANUAL_HEIGHT, MIN_HEIGHT, WINDOW_WIDTH};
use crate::main_window::HubViewController;
use crate::model::{DesktopPeer, DirectNetworkInterface, LanInterface, ShareTab};
use crate::window_controller::{HubWindow, MainWindowController};

/// Default fuzz seed.
pub const DEFAULT_SEED: u64 = 0x5441_494C_5245_4D31;
/// Default number of fuzz steps.
pub const DEFAULT_STEPS: usize = 240;

/// What the harness needs from the app delegate.
pub trait UiTestHost {
    /// The main window controller, if created.
    fn main_window(&self) -> Option<Rc<MainWindowController>>;
    /// Shows the main window.
    fn show_main_window(&self, refresh_peers: bool);
    /// Rebuilds the status-bar menu and returns its item count, if the status item has a menu.
    fn rebuild_status_menu(&self) -> Option<usize>;
    /// Handles a Dock reopen with no visible windows.
    fn handle_reopen(&self);
}

/// True when the arguments ask for the UI test harness.
pub fn is_enabled<S: AsRef<str>>(args: &[S]) -> bool {
    args.iter()
        .any(|a| a.as_ref() == "--ui-smoke" || a.as_ref() == "--ui-fuzz")
}

fn log(msg: &str) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{msg}");
    let _ = out.flush();
}

fn fail(msg: &str) -> ! {
    let mut err = std::io::stderr();
    let _ = writeln!(err, "[ui-test] FAIL: {msg}");
    let _ = err.flush();
    std::process::exit(1)
}

fn check(ok: bool, msg: &str) {
    if !ok {
        fail(msg);
    }
}

fn pump(sec: f64) {
    let date = NSDate::dateWithTimeIntervalSinceNow(sec);
    // SAFETY: reading an immutable Foundation constant.
    let mode = unsafe { objc2_foundation::NSDefaultRunLoopMode };
    NSRunLoop::mainRunLoop().runMode_beforeDate(mode, &date);
}

/// SplitMix64 step.
pub fn next_rand(s: &mut u64) -> u64 {
    *s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *s;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn resize(win: &HubWindow, raw: f64) {
    let clamped = layout::clamp_manual_height(raw);
    let size = win
        .frameRectForContentRect(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(WINDOW_WIDTH, clamped),
        ))
        .size;
    let mut f = win.frame();
    f.origin.y += f.size.height - size.height;
    f.size = size;
    win.setFrame_display_animate(f, true, false);
    win.layout_if_needed();
    win.displayIfNeeded();
}

fn check_invariants(win: &HubWindow, tag: &str) {
    check(win.contentView().is_some(), tag);
    let cs = win.contentRectForFrameRect(win.frame()).size;
    check(
        cs.width >= WINDOW_WIDTH - 1.0 && cs.width <= WINDOW_WIDTH + 1.0,
        tag,
    );
    check(
        cs.height >= MIN_HEIGHT - 1.0 && cs.height <= MAX_MANUAL_HEIGHT + 1.0,
        tag,
    );
}

/// Sample peers used by the harness and the preview.
pub fn make_peers() -> Vec<DesktopPeer> {
    let now = SystemTime::now();
    vec![
        DesktopPeer {
            id: "p1".into(),
            name: "Studio Mac".into(),
            available: true,
            latency_ms: Some(12),
            network_path: Some("direct".into()),
            device_type: Some("desktop".into()),
            ..Default::default()
        },
        DesktopPeer {
            id: "p2".into(),
            name: "Workstation".into(),
            available: true,
            latency_ms: Some(95),
            network_path: Some("relay:tok".into()),
            viewing: true,
            device_type: Some("desktop".into()),
            ..Default::default()
        },
        DesktopPeer {
            id: "p3".into(),
            name: "Living Room".into(),
            available: false,
            device_type: Some("desktop".into()),
            lan: vec![LanInterface {
                name: "en0".into(),
                mac: "AA:BB:CC:DD:EE:FF".into(),
                ip: "192.168.1.50".into(),
                broadcast: "192.168.1.255".into(),
                subnet: "192.168.1.0/24".into(),
            }],
            last_seen: now.checked_sub(Duration::from_secs(7200)),
            ..Default::default()
        },
        DesktopPeer {
            id: "p5".into(),
            name: "Office iMac".into(),
            available: false,
            device_type: Some("desktop".into()),
            last_seen: now.checked_sub(Duration::from_secs(900)),
            ..Default::default()
        },
        DesktopPeer {
            id: "p4".into(),
            name: "Laptop".into(),
            available: true,
            latency_ms: Some(40),
            network_path: Some("direct".into()),
            device_type: Some("laptop".into()),
            ..Default::default()
        },
    ]
}

/// Sample direct network interfaces used by the harness and the preview.
pub fn make_ifaces() -> Vec<DirectNetworkInterface> {
    vec![
        DirectNetworkInterface {
            name: "en0".into(),
            address: "192.168.1.10".into(),
            label: "Wi-Fi · 192.168.1.10".into(),
        },
        DirectNetworkInterface {
            name: "en1".into(),
            address: "10.0.0.5".into(),
            label: "Ethernet · 10.0.0.5".into(),
        },
    ]
}

fn set_appearance(win: &HubWindow, dark: bool) {
    // SAFETY: reading immutable AppKit constants.
    let name = unsafe {
        if dark {
            objc2_app_kit::NSAppearanceNameDarkAqua
        } else {
            objc2_app_kit::NSAppearanceNameAqua
        }
    };
    win.setAppearance(NSAppearance::appearanceNamed(name).as_deref());
}

/// Runs the phases named in `args`, then terminates the app.
pub fn run(mtm: MainThreadMarker, host: &dyn UiTestHost, args: &[String]) {
    let saved_lang = AppLanguage::shared().override_code();
    if args.iter().any(|a| a == "--ui-smoke") {
        run_smoke(host);
    }
    if args.iter().any(|a| a == "--ui-fuzz") {
        let mut seed = DEFAULT_SEED;
        let mut steps = DEFAULT_STEPS;
        if let Some(i) = args.iter().position(|a| a == "--seed") {
            if let Some(v) = args.get(i + 1).and_then(|v| v.parse::<u64>().ok()) {
                seed = v;
            }
        }
        if let Some(i) = args.iter().position(|a| a == "--steps") {
            if let Some(v) = args.get(i + 1).and_then(|v| v.parse::<usize>().ok()) {
                if v > 0 {
                    steps = v;
                }
            }
        }
        run_fuzz(host, seed, steps);
    }
    AppLanguage::shared().set_override_code(saved_lang.as_deref());
    log("[ui-test] terminating cleanly");
    NSApplication::sharedApplication(mtm).terminate(None);
}

fn parts(
    host: &dyn UiTestHost,
    tag: &str,
) -> (
    Rc<MainWindowController>,
    objc2::rc::Retained<HubWindow>,
    Rc<HubViewController>,
) {
    let Some(ctrl) = host.main_window() else {
        fail(tag)
    };
    let Some(win) = ctrl.window() else { fail(tag) };
    let Some(vc) = ctrl.view_controller() else {
        fail(tag)
    };
    (ctrl, win, vc)
}

fn run_smoke(host: &dyn UiTestHost) {
    log("[ui-smoke] start");
    pump(0.03);
    let (ctrl, win, vc) = parts(host, "smoke-init");
    let model = ctrl.model.clone();
    let peers = make_peers();
    let ifaces = make_ifaces();

    check(win.isVisible(), "smoke-visible");
    check_invariants(&win, "smoke-initial");

    let Some(items) = host.rebuild_status_menu() else {
        fail("smoke-menu")
    };
    check(items >= 5, "smoke-menu-items");

    for h in [MIN_HEIGHT, 520.0, MAX_MANUAL_HEIGHT, 300.0, 820.0] {
        resize(&win, h);
        check_invariants(&win, "smoke-resize");
    }

    model.perform_batch(|| {
        model.set_screen_recording(false);
        model.set_accessibility(false);
    });
    win.layout_if_needed();
    check(
        !vc.permissions_banner.view.isHidden() && vc.share_card.isHidden(),
        "smoke-perms",
    );

    model.perform_batch(|| {
        model.set_screen_recording(true);
        model.set_accessibility(true);
        model.set_remote_url(Some("https://smoke-mac.ts.net:7443".into()));
        model.set_network_error(None);
        model.set_direct_enabled_value(true);
        model.set_direct_token("0123456789abcdef0123456789abcdef".into());
        model.set_direct_interfaces(ifaces.clone());
        model.set_selected_direct_address(ifaces[0].address.clone());
        model.set_peers(peers.clone());
    });
    win.layout_if_needed();
    check(
        vc.permissions_banner.view.isHidden() && !vc.share_card.isHidden(),
        "smoke-share",
    );
    check(
        !vc.peers_card.isHidden() && vc.empty_card.isHidden(),
        "smoke-peers",
    );

    check(vc.direct_tab_btn.control.press(), "smoke-tab-direct");
    win.layout_if_needed();
    check(
        model.share_tab() == ShareTab::Direct && !vc.direct_card.view.isHidden(),
        "smoke-tab-direct-state",
    );

    check(vc.direct_card.port_pill.press(), "smoke-popover-open");
    pump(0.02);
    check(vc.direct_card.port_pill.press(), "smoke-popover-close");

    check(vc.tailscale_tab_btn.control.press(), "smoke-tab-ts");
    win.layout_if_needed();
    check(
        model.share_tab() == ShareTab::Tailscale && !vc.tailscale_card.view.isHidden(),
        "smoke-tab-ts-state",
    );

    set_appearance(&win, true);
    win.layout_if_needed();
    set_appearance(&win, false);
    win.layout_if_needed();

    for code in ["ja", "zh-Hans", "de", "en"] {
        AppLanguage::shared().set_override_code(Some(code));
        win.layout_if_needed();
        check_invariants(&win, "smoke-lang");
    }

    win.close();
    pump(0.03);
    check(!win.isVisible(), "smoke-closed");

    host.handle_reopen();
    pump(0.03);
    check(win.isVisible(), "smoke-reopen");
    check_invariants(&win, "smoke-reopen-bounds");

    log("[ui-smoke] PASS");
}

fn run_fuzz(host: &dyn UiTestHost, seed: u64, steps: usize) {
    log(&format!("[ui-fuzz] seed={seed} steps={steps}"));
    pump(0.02);
    let (ctrl, win, vc) = parts(host, "fuzz-init");
    let model = ctrl.model.clone();
    let peers = make_peers();
    let ifaces = make_ifaces();
    let langs = [
        "en", "zh-Hans", "zh-Hant", "ja", "ko", "de", "fr", "es", "pt",
    ];
    let mut state = seed;
    let mut is_open = win.isVisible();
    let mut popover_open = false;

    for step in 0..steps {
        let op = next_rand(&mut state) % 11;
        match op {
            0 => {
                if is_open {
                    if popover_open {
                        vc.direct_card.toggle_port_popover();
                        popover_open = false;
                    }
                    win.close();
                    is_open = false;
                } else {
                    host.show_main_window(false);
                    is_open = true;
                }
            }
            1 => {
                if !is_open {
                    host.show_main_window(false);
                    is_open = true;
                }
                let h = 280 + (next_rand(&mut state) % 500) as i64;
                resize(&win, h as f64);
            }
            2 => {
                let ready = !next_rand(&mut state).is_multiple_of(3);
                model.perform_batch(|| {
                    model.set_screen_recording(ready);
                    model.set_accessibility(ready);
                });
            }
            3 => {
                if is_open && model.screen_recording() && model.accessibility() {
                    let btn = if next_rand(&mut state) & 1 == 0 {
                        &vc.tailscale_tab_btn.control
                    } else {
                        &vc.direct_tab_btn.control
                    };
                    let _ = btn.press();
                }
            }
            4 => {
                let on = next_rand(&mut state) & 1 == 1;
                let no_if = next_rand(&mut state).is_multiple_of(3);
                let has_err = next_rand(&mut state).is_multiple_of(4);
                model.perform_batch(|| {
                    model.set_direct_enabled_value(on);
                    model.set_direct_token(if on {
                        "fedcba9876543210fedcba9876543210".into()
                    } else {
                        String::new()
                    });
                    model.set_direct_interfaces(if no_if { Vec::new() } else { ifaces.clone() });
                    model.set_direct_error(if has_err {
                        Some("Port in use".into())
                    } else {
                        None
                    });
                    if !on {
                        popover_open = false;
                    }
                });
            }
            5 => {
                if is_open
                    && model.screen_recording()
                    && model.accessibility()
                    && model.share_tab() == ShareTab::Direct
                    && model.direct_enabled()
                {
                    vc.direct_card.toggle_port_popover();
                    popover_open = !popover_open;
                }
            }
            6 => {
                let count = (next_rand(&mut state) % (peers.len() as u64 + 1)) as usize;
                let has_err = count == 0 && next_rand(&mut state) & 1 == 0;
                let disc = count == 0 && next_rand(&mut state) & 1 == 0;
                model.perform_batch(|| {
                    model.set_peers(peers[..count].to_vec());
                    model.set_discovery_error(if has_err {
                        Some("Disconnected".into())
                    } else {
                        None
                    });
                    model.set_discovering(disc);
                });
            }
            7 => {
                let online = next_rand(&mut state) & 1 == 1;
                let conns = if online {
                    (next_rand(&mut state) % 3) as usize
                } else {
                    0
                };
                model.perform_batch(|| {
                    model.set_remote_url(if online {
                        Some("https://fuzz.ts.net:7443".into())
                    } else {
                        None
                    });
                    model.set_network_error(if online {
                        None
                    } else {
                        Some("HTTPS required".into())
                    });
                    model.set_connections(conns);
                });
            }
            8 => {
                let code = langs[(next_rand(&mut state) % langs.len() as u64) as usize];
                AppLanguage::shared().set_override_code(Some(code));
            }
            9 => {
                set_appearance(&win, next_rand(&mut state) & 1 == 0);
            }
            _ => {
                let _ = host.rebuild_status_menu();
            }
        }
        if is_open {
            win.layout_if_needed();
            check_invariants(&win, "fuzz-step");
        }
        if step & 15 == 0 {
            pump(0.002);
        }
    }

    if popover_open {
        vc.direct_card.toggle_port_popover();
    }
    if !is_open {
        host.show_main_window(false);
    }
    win.layout_if_needed();
    check_invariants(&win, "fuzz-final");
    log(&format!("[ui-fuzz] PASS seed={seed} steps={steps}"));
}
