//! In-process GUI smoke test and seeded UI fuzzer (`--ui-smoke`, `--ui-fuzz [--seed N] [--steps N]`).

use std::io::Write;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use objc2_app_kit::{NSAppearance, NSAppearanceCustomization, NSApplication};
use objc2_foundation::{MainThreadMarker, NSDate, NSPoint, NSRect, NSRunLoop, NSSize};

use crate::home_view::HomeViewController;
use crate::language::UiLanguage;
use crate::layout::{self, HEIGHT_FLOOR, HOME_WIDTH, RESIZE_HEIGHT_CAP};
use crate::model::{GateAddress, Machine, ShareMode, WakeNic};
use crate::window_controller::{HomeWindow, HomeWindowController};

/// Default fuzz seed.
pub const DEFAULT_SEED: u64 = 0x5441_494C_5245_4D31;
/// Default number of fuzz steps.
pub const DEFAULT_STEPS: usize = 240;

/// What the harness needs from the app delegate.
pub trait SelftestHost {
    /// The main window controller, if created.
    fn home_window(&self) -> Option<Rc<HomeWindowController>>;
    /// Shows the main window.
    fn present_home(&self, rescan_machines: bool);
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
    let _ = writeln!(err, "[selftest] failed: {msg}");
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
pub fn next_random(s: &mut u64) -> u64 {
    *s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *s;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn resize(win: &HomeWindow, raw: f64) {
    let clamped = layout::clamp_manual_height(raw);
    let size = win
        .frameRectForContentRect(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(HOME_WIDTH, clamped),
        ))
        .size;
    let mut f = win.frame();
    f.origin.y += f.size.height - size.height;
    f.size = size;
    win.setFrame_display_animate(f, true, false);
    win.settle_layout();
    win.displayIfNeeded();
}

fn assert_layout(win: &HomeWindow, tag: &str) {
    check(win.contentView().is_some(), tag);
    let cs = win.contentRectForFrameRect(win.frame()).size;
    check(
        cs.width >= HOME_WIDTH - 1.0 && cs.width <= HOME_WIDTH + 1.0,
        tag,
    );
    check(
        cs.height >= HEIGHT_FLOOR - 1.0 && cs.height <= RESIZE_HEIGHT_CAP + 1.0,
        tag,
    );
}

/// Sample peers used by the harness and the preview.
pub fn sample_machines() -> Vec<Machine> {
    let now = SystemTime::now();
    vec![
        Machine {
            id: "p1".into(),
            name: "Studio Mac".into(),
            available: true,
            ping_ms: Some(12),
            path_kind: Some("direct".into()),
            mac_kind: Some("desktop".into()),
            ..Default::default()
        },
        Machine {
            id: "p2".into(),
            name: "Workstation".into(),
            available: true,
            ping_ms: Some(95),
            path_kind: Some("relay:tok".into()),
            viewing: true,
            mac_kind: Some("desktop".into()),
            ..Default::default()
        },
        Machine {
            id: "p3".into(),
            name: "Living Room".into(),
            available: false,
            mac_kind: Some("desktop".into()),
            lan: vec![WakeNic {
                name: "en0".into(),
                mac: "3C:22:FB:10:6A:01".into(),
                ip: "10.20.30.50".into(),
                broadcast: "10.20.30.255".into(),
                subnet: "10.20.30.0/24".into(),
            }],
            seen_at: now.checked_sub(Duration::from_secs(7200)),
            ..Default::default()
        },
        Machine {
            id: "p5".into(),
            name: "Office iMac".into(),
            available: false,
            mac_kind: Some("desktop".into()),
            seen_at: now.checked_sub(Duration::from_secs(900)),
            ..Default::default()
        },
        Machine {
            id: "p4".into(),
            name: "Laptop".into(),
            available: true,
            ping_ms: Some(40),
            path_kind: Some("direct".into()),
            mac_kind: Some("laptop".into()),
            ..Default::default()
        },
    ]
}

/// Sample direct network interfaces used by the harness and the preview.
pub fn sample_addresses() -> Vec<GateAddress> {
    vec![
        GateAddress {
            name: "en0".into(),
            address: "10.20.30.10".into(),
            label: "Wi-Fi · 10.20.30.10".into(),
        },
        GateAddress {
            name: "en1".into(),
            address: "172.16.4.5".into(),
            label: "Ethernet · 172.16.4.5".into(),
        },
    ]
}

fn set_appearance(win: &HomeWindow, dark: bool) {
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
pub fn run(mtm: MainThreadMarker, host: &dyn SelftestHost, args: &[String]) {
    let prior_language = UiLanguage::shared().forced_code();
    if args.iter().any(|a| a == "--ui-smoke") {
        smoke_ui(host);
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
        fuzz_ui(host, seed, steps);
    }
    UiLanguage::shared().set_forced_code(prior_language.as_deref());
    log("[selftest] exiting");
    NSApplication::sharedApplication(mtm).terminate(None);
}

fn parts(
    host: &dyn SelftestHost,
    tag: &str,
) -> (
    Rc<HomeWindowController>,
    objc2::rc::Retained<HomeWindow>,
    Rc<HomeViewController>,
) {
    let Some(ctrl) = host.home_window() else {
        fail(tag)
    };
    let Some(win) = ctrl.window() else { fail(tag) };
    let Some(vc) = ctrl.view_controller() else {
        fail(tag)
    };
    (ctrl, win, vc)
}

fn smoke_ui(host: &dyn SelftestHost) {
    log("[selftest] smoke run started");
    pump(0.03);
    let (ctrl, win, vc) = parts(host, "selftest/init");
    let model = ctrl.model.clone();
    let machines = sample_machines();
    let ifaces = sample_addresses();

    check(win.isVisible(), "selftest/visible");
    assert_layout(&win, "selftest/initial");

    let Some(items) = host.rebuild_status_menu() else {
        fail("selftest/menu")
    };
    check(items >= 5, "selftest/menu-items");

    for h in [HEIGHT_FLOOR, 520.0, RESIZE_HEIGHT_CAP, 300.0, 820.0] {
        resize(&win, h);
        assert_layout(&win, "selftest/resize");
    }

    model.batch_update(|| {
        model.set_can_capture(false);
        model.set_accessibility(false);
    });
    win.settle_layout();
    check(
        !vc.grants_banner.view.isHidden() && vc.share_box.isHidden(),
        "selftest/perms",
    );

    model.batch_update(|| {
        model.set_can_capture(true);
        model.set_accessibility(true);
        model.set_tailnet_link(Some("https://probe-mac.tail0.ts.net:7443".into()));
        model.set_tailnet_problem(None);
        model.store_gate_on(true);
        model.set_gate_token("5f1e0c7a9b2d4e6f8a1c3e5d7b9f0a2c".into());
        model.set_gate_addresses(ifaces.clone());
        model.set_gate_choice(ifaces[0].address.clone());
        model.set_machines(machines.clone());
    });
    win.settle_layout();
    check(
        vc.grants_banner.view.isHidden() && !vc.share_box.isHidden(),
        "selftest/share",
    );
    check(
        !vc.machines_card.isHidden() && vc.vacant_card.isHidden(),
        "selftest/peers",
    );

    check(vc.gate_tab.control.press(), "selftest/tab-direct");
    win.settle_layout();
    check(
        model.share_mode() == ShareMode::Gate && !vc.gate_card.view.isHidden(),
        "selftest/tab-direct-state",
    );

    check(vc.gate_card.port_chip.press(), "selftest/popover-open");
    pump(0.02);
    check(vc.gate_card.port_chip.press(), "selftest/popover-close");

    check(vc.tailnet_tab.control.press(), "selftest/tab-ts");
    win.settle_layout();
    check(
        model.share_mode() == ShareMode::Tailnet && !vc.tailnet_card.view.isHidden(),
        "selftest/tab-ts-state",
    );

    set_appearance(&win, true);
    win.settle_layout();
    set_appearance(&win, false);
    win.settle_layout();

    for code in ["ja", "zh-Hans", "de", "en"] {
        UiLanguage::shared().set_forced_code(Some(code));
        win.settle_layout();
        assert_layout(&win, "selftest/lang");
    }

    win.close();
    pump(0.03);
    check(!win.isVisible(), "selftest/closed");

    host.handle_reopen();
    pump(0.03);
    check(win.isVisible(), "selftest/reopen");
    assert_layout(&win, "selftest/reopen-bounds");

    log("[selftest] smoke run passed");
}

fn fuzz_ui(host: &dyn SelftestHost, seed: u64, steps: usize) {
    log(&format!("[ui-fuzz] seed={seed} steps={steps}"));
    pump(0.02);
    let (ctrl, win, vc) = parts(host, "fuzz-init");
    let model = ctrl.model.clone();
    let machines = sample_machines();
    let ifaces = sample_addresses();
    let langs = [
        "en", "zh-Hans", "zh-Hant", "ja", "ko", "de", "fr", "es", "pt",
    ];
    let mut state = seed;
    let mut window_shown = win.isVisible();
    let mut editor_open = false;

    for step in 0..steps {
        let op = next_random(&mut state) % 11;
        match op {
            0 => {
                if window_shown {
                    if editor_open {
                        vc.gate_card.toggle_port_editor();
                        editor_open = false;
                    }
                    win.close();
                    window_shown = false;
                } else {
                    host.present_home(false);
                    window_shown = true;
                }
            }
            1 => {
                if !window_shown {
                    host.present_home(false);
                    window_shown = true;
                }
                let h = 280 + (next_random(&mut state) % 500) as i64;
                resize(&win, h as f64);
            }
            2 => {
                let ready = !next_random(&mut state).is_multiple_of(3);
                model.batch_update(|| {
                    model.set_can_capture(ready);
                    model.set_accessibility(ready);
                });
            }
            3 => {
                if window_shown && model.can_capture() && model.accessibility() {
                    let btn = if next_random(&mut state) & 1 == 0 {
                        &vc.tailnet_tab.control
                    } else {
                        &vc.gate_tab.control
                    };
                    let _ = btn.press();
                }
            }
            4 => {
                let on = next_random(&mut state) & 1 == 1;
                let no_address = next_random(&mut state).is_multiple_of(3);
                let with_problem = next_random(&mut state).is_multiple_of(4);
                model.batch_update(|| {
                    model.store_gate_on(on);
                    model.set_gate_token(if on {
                        "a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5".into()
                    } else {
                        String::new()
                    });
                    model.set_gate_addresses(if no_address {
                        Vec::new()
                    } else {
                        ifaces.clone()
                    });
                    model.set_gate_problem(if with_problem {
                        Some("Port in use".into())
                    } else {
                        None
                    });
                    if !on {
                        editor_open = false;
                    }
                });
            }
            5 => {
                if window_shown
                    && model.can_capture()
                    && model.accessibility()
                    && model.share_mode() == ShareMode::Gate
                    && model.gate_on()
                {
                    vc.gate_card.toggle_port_editor();
                    editor_open = !editor_open;
                }
            }
            6 => {
                let count = (next_random(&mut state) % (machines.len() as u64 + 1)) as usize;
                let with_problem = count == 0 && next_random(&mut state) & 1 == 0;
                let disc = count == 0 && next_random(&mut state) & 1 == 0;
                model.batch_update(|| {
                    model.set_machines(machines[..count].to_vec());
                    model.set_scan_problem(if with_problem {
                        Some("Link dropped".into())
                    } else {
                        None
                    });
                    model.set_discovering(disc);
                });
            }
            7 => {
                let online = next_random(&mut state) & 1 == 1;
                let conns = if online {
                    (next_random(&mut state) % 3) as usize
                } else {
                    0
                };
                model.batch_update(|| {
                    model.set_tailnet_link(if online {
                        Some("https://fuzz-host.tail0.ts.net:7443".into())
                    } else {
                        None
                    });
                    model.set_tailnet_problem(if online {
                        None
                    } else {
                        Some("HTTPS is off".into())
                    });
                    model.set_connections(conns);
                });
            }
            8 => {
                let code = langs[(next_random(&mut state) % langs.len() as u64) as usize];
                UiLanguage::shared().set_forced_code(Some(code));
            }
            9 => {
                set_appearance(&win, next_random(&mut state) & 1 == 0);
            }
            _ => {
                let _ = host.rebuild_status_menu();
            }
        }
        if window_shown {
            win.settle_layout();
            assert_layout(&win, "fuzz-step");
        }
        if step & 15 == 0 {
            pump(0.002);
        }
    }

    if editor_open {
        vc.gate_card.toggle_port_editor();
    }
    if !window_shown {
        host.present_home(false);
    }
    win.settle_layout();
    assert_layout(&win, "fuzz-final");
    log(&format!("[ui-fuzz] PASS seed={seed} steps={steps}"));
}
