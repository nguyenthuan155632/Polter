//! Opens the hub window with sample data and a fake host.
//!
//! `cargo run --example preview [-- --lang ja] [-- --ui-smoke] [-- --ui-fuzz --seed N --steps N]`
//!
//! `cargo run --example preview -- --offscreen out.png [--light] [--direct] [--needs-permission]
//! [--no-devices]`
//! renders the window content to a PNG at 2x without putting a window on screen.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::{AllocAnyThread, MainThreadOnly};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSApplication, NSApplicationActivationPolicy,
    NSBackingStoreType, NSBitmapImageRep, NSMenu, NSMenuItem, NSWindow, NSWindowButton,
    NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString};
use polter_ui::layout::{
    traffic_light_y, MAX_MANUAL_HEIGHT, MIN_HEIGHT, TRAFFIC_LIGHT_X, WINDOW_WIDTH,
};
use polter_ui::model::DEFAULT_DIRECT_PORT;
use polter_ui::ui_test_harness::{self, make_ifaces, make_peers, UiTestHost};
use polter_ui::{
    AppLanguage, DesktopPeer, DirectChange, DirectConfig, Done, HostSnapshot, HubBackend,
    HubViewController, HubViewModel, LanInterface, MainScheduler, MainWindowController, QrMatrix,
    Scheduler, ShareTab,
};

struct FakeHost {
    scheduler: MainScheduler,
    direct: RefCell<DirectConfig>,
    lock_screen: Cell<bool>,
    login: Cell<bool>,
    share_tab: RefCell<Option<String>>,
    controlled: Vec<String>,
    permissions: bool,
}

impl FakeHost {
    fn later(&self, ms: u64, f: impl FnOnce() + 'static) {
        self.scheduler.after(Duration::from_millis(ms), Box::new(f));
    }
}

/// Deterministic sample matrix with finder patterns (not a decodable code).
fn sample_matrix(text: &str) -> QrMatrix {
    let size = 29;
    let mut seed: u64 = text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100_0000_01b3)
    });
    let mut modules = vec![false; size * size];
    for (i, m) in modules.iter_mut().enumerate() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let _ = i;
        *m = seed & 1 == 1;
    }
    let finder = |fx: usize, fy: usize, modules: &mut Vec<bool>| {
        for y in 0..7 {
            for x in 0..7 {
                let ring = x == 0 || y == 0 || x == 6 || y == 6;
                let core = (2..=4).contains(&x) && (2..=4).contains(&y);
                modules[(fy + y) * size + fx + x] = ring || core;
            }
        }
        for k in 0..8 {
            for (x, y) in [(fx + k, fy + 7), (fx + 7, fy + k)] {
                if x < size && y < size {
                    modules[y * size + x] = false;
                }
            }
        }
    };
    finder(0, 0, &mut modules);
    finder(size - 7, 0, &mut modules);
    finder(0, size - 7, &mut modules);
    for k in 0..8 {
        modules[7 * size + size - 8 + k] = false;
        modules[(size - 8) * size + k] = false;
        modules[(size - 8 + k) * size + 7] = false;
        modules[k * size + size - 8] = false;
    }
    QrMatrix { size, modules }
}

impl HubBackend for FakeHost {
    fn snapshot(&self) -> HostSnapshot {
        HostSnapshot {
            device_name: "Studio Mac".into(),
            remote_url: Some(format!(
                "https://studio-mac.example.ts.net:{}",
                polter_brand::DEFAULT_PORT
            )),
            network_error: None,
            display_error: None,
            screen_recording: self.permissions,
            accessibility: self.permissions,
            launch_at_login: self.login.get(),
            lock_screen_access: self.lock_screen.get(),
            connections: 1,
            direct_config: self.direct.borrow().clone(),
            direct_error: None,
            direct_interfaces: make_ifaces(),
        }
    }
    fn has_tailnet_access(&self) -> bool {
        true
    }
    fn network_error(&self) -> Option<String> {
        None
    }
    fn is_controlled_by(&self, peer_id: &str) -> bool {
        self.controlled.iter().any(|p| p == peer_id)
    }
    fn local_device_type(&self) -> String {
        "laptop".into()
    }
    fn stored_share_tab(&self) -> Option<String> {
        self.share_tab.borrow().clone()
    }
    fn store_share_tab(&self, tab: &str) {
        *self.share_tab.borrow_mut() = Some(tab.to_string());
    }
    fn sync_tailnet(&self, done: Done<()>) {
        self.later(150, move || done(()));
    }
    fn discover_peers(
        &self,
        on_partial: Option<Box<dyn Fn(Vec<DesktopPeer>)>>,
        done: Done<Result<Vec<DesktopPeer>, String>>,
    ) {
        if let Some(partial) = on_partial {
            self.later(200, move || partial(make_peers()[..2].to_vec()));
        }
        self.later(500, move || done(Ok(make_peers())));
    }
    fn peers_updated(&self, peers: &[DesktopPeer]) {
        eprintln!("[preview] peers updated: {}", peers.len());
    }
    fn open_peer(&self, peer: &DesktopPeer) {
        eprintln!("[preview] open peer {}", peer.name);
    }
    fn probe_viewing(&self, _url: &str, done: Done<Option<bool>>) {
        self.later(100, move || done(Some(true)));
    }
    fn wake_peer(
        &self,
        _lan: &[LanInterface],
        _online: &[DesktopPeer],
        _local: &str,
        done: Done<Result<String, String>>,
    ) {
        self.later(800, move || done(Ok("Studio Mac".into())));
    }
    fn update_direct(&self, change: DirectChange, done: Done<Result<(), String>>) {
        {
            let mut d = self.direct.borrow_mut();
            match change {
                DirectChange::Enabled(on) => d.enabled = on,
                DirectChange::RotateToken => d.token = "a1b2c3d4e5f60718293a4b5c6d7e8f90".into(),
                DirectChange::Port(p) => d.port = p,
            }
        }
        self.later(300, move || done(Ok(())));
    }
    fn request_permission(&self, kind: &str) {
        eprintln!("[preview] request permission {kind}");
    }
    fn set_launch_at_login(&self, enabled: bool, done: Done<Result<(), String>>) {
        self.login.set(enabled);
        done(Ok(()));
    }
    fn set_lock_screen_access(&self, enabled: bool, done: Done<Result<(), String>>) {
        self.lock_screen.set(enabled);
        done(Ok(()));
    }
    fn copy_to_clipboard(&self, text: &str) {
        eprintln!("[preview] copy {text}");
    }
    fn copy_troubleshooting_prompt(&self, context: &str, error: &str, status: &str) {
        eprintln!("[preview] AI prompt: {context} / {error} / {status}");
    }
    fn open_troubleshooting(&self, language_code: &str) {
        eprintln!("[preview] troubleshooting docs for {language_code}");
    }
    fn qr_matrix(&self, text: &str) -> Option<QrMatrix> {
        Some(sample_matrix(text))
    }
}

struct PreviewHost {
    mtm: MainThreadMarker,
    controller: Rc<MainWindowController>,
    menu: Retained<NSMenu>,
}

impl UiTestHost for PreviewHost {
    fn main_window(&self) -> Option<Rc<MainWindowController>> {
        Some(self.controller.clone())
    }
    fn show_main_window(&self, refresh_peers: bool) {
        self.controller.show(refresh_peers);
    }
    fn rebuild_status_menu(&self) -> Option<usize> {
        let lang = AppLanguage::shared();
        self.menu.removeAllItems();
        let titles = [
            lang.t_args("menu.connected", &[("count", "1")]),
            lang.t("menu.looking"),
            lang.t("menu.open"),
            lang.t("menu.quit"),
        ];
        for (i, t) in titles.iter().enumerate() {
            if i == 1 || i == 3 {
                self.menu.addItem(&NSMenuItem::separatorItem(self.mtm));
            }
            // SAFETY: items without an action.
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(self.mtm),
                    &NSString::from_str(t),
                    None,
                    &NSString::from_str(""),
                )
            };
            self.menu.addItem(&item);
        }
        Some(self.menu.numberOfItems() as usize)
    }
    fn handle_reopen(&self) {
        self.controller.show(true);
    }
}

/// Writes the window content as PNG to `path`, then quits.
fn snapshot(controller: &MainWindowController, path: &str) {
    let Some(win) = controller.window() else {
        return;
    };
    let Some(view) = win.contentView() else {
        return;
    };
    // SAFETY: the content view is attached to the window's frame view.
    let Some(frame_view) = (unsafe { view.superview() }) else {
        return;
    };
    let bounds = frame_view.bounds();
    if let Some(rep) = frame_view.bitmapImageRepForCachingDisplayInRect(bounds) {
        frame_view.cacheDisplayInRect_toBitmapImageRep(bounds, &rep);
        let props = objc2_foundation::NSDictionary::new();
        // SAFETY: an empty property dictionary is valid for PNG output.
        let data = unsafe {
            rep.representationUsingType_properties(
                objc2_app_kit::NSBitmapImageFileType::PNG,
                &props,
            )
        };
        if let Some(data) = data {
            data.writeToFile_atomically(&NSString::from_str(path), true);
            eprintln!("[preview] wrote {path}");
        }
    }
    let mtm = MainThreadMarker::new();
    if let Some(mtm) = mtm {
        NSApplication::sharedApplication(mtm).terminate(None);
    }
}

/// Sample devices of the offscreen rendering.
fn offscreen_peers() -> Vec<DesktopPeer> {
    vec![
        DesktopPeer {
            id: "o1".into(),
            name: "Loft iMac".into(),
            available: true,
            latency_ms: Some(12),
            network_path: Some("direct".into()),
            device_type: Some("desktop".into()),
            ..Default::default()
        },
        DesktopPeer {
            id: "o2".into(),
            name: "Travel MacBook".into(),
            available: true,
            latency_ms: Some(95),
            network_path: Some("relay:fra".into()),
            viewing: true,
            device_type: Some("laptop".into()),
            ..Default::default()
        },
        DesktopPeer {
            id: "o3".into(),
            name: "Garage Mini".into(),
            available: false,
            device_type: Some("desktop".into()),
            lan: vec![LanInterface {
                name: "en0".into(),
                mac: "AA:BB:CC:DD:EE:FF".into(),
                ip: "192.0.2.50".into(),
                broadcast: "192.0.2.255".into(),
                subnet: "192.0.2.0/24".into(),
            }],
            last_seen: std::time::SystemTime::now().checked_sub(Duration::from_secs(7200)),
            ..Default::default()
        },
    ]
}

/// Renders the hub into a PNG at 2x through a window that is never ordered on screen.
fn render_offscreen(mtm: MainThreadMarker, model: Rc<HubViewModel>, path: &str, args: &[String]) {
    if !args.iter().any(|a| a == "--no-devices") {
        model.set_peers(offscreen_peers());
    }
    if args.iter().any(|a| a == "--direct") {
        model.set_share_tab(ShareTab::Direct);
    }
    let vc = HubViewController::new(mtm, model, None);
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable
        | NSWindowStyleMask::FullSizeContentView;
    let rect = NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(WINDOW_WIDTH, MIN_HEIGHT),
    );
    // SAFETY: NSWindow's designated initializer; the window stays owned by this function and
    // is never ordered in.
    let win = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            rect,
            style,
            NSBackingStoreType::Buffered,
            true,
        )
    };
    // SAFETY: the window is released by its `Retained` owner only.
    unsafe { win.setReleasedWhenClosed(false) };
    // SAFETY: reading immutable AppKit constants.
    let name = unsafe {
        if args.iter().any(|a| a == "--light") {
            objc2_app_kit::NSAppearanceNameAqua
        } else {
            objc2_app_kit::NSAppearanceNameDarkAqua
        }
    };
    win.setAppearance(NSAppearance::appearanceNamed(name).as_deref());
    win.setTitleVisibility(NSWindowTitleVisibility::Hidden);
    win.setTitlebarAppearsTransparent(true);
    win.setContentViewController(Some(&vc.controller));
    win.setContentSize(NSSize::new(WINDOW_WIDTH, MIN_HEIGHT));
    let height = vc
        .natural_content_height()
        .ceil()
        .clamp(MIN_HEIGHT, MAX_MANUAL_HEIGHT);
    win.setContentSize(NSSize::new(WINDOW_WIDTH, height));
    // SAFETY: no arguments, no return value.
    let _: () = unsafe { objc2::msg_send![&*win, layoutIfNeeded] };
    for (kind, x) in [
        NSWindowButton::CloseButton,
        NSWindowButton::MiniaturizeButton,
        NSWindowButton::ZoomButton,
    ]
    .into_iter()
    .zip(TRAFFIC_LIGHT_X)
    {
        let Some(button) = win.standardWindowButton(kind) else {
            continue;
        };
        // SAFETY: reading the superview of a live view on the main thread.
        let Some(parent) = (unsafe { button.superview() }) else {
            continue;
        };
        let y = traffic_light_y(
            parent.isFlipped(),
            parent.bounds().size.height,
            button.frame().size.height,
        );
        button.setFrameOrigin(NSPoint::new(x, y));
    }
    let Some(content) = win.contentView() else {
        return;
    };
    // SAFETY: the content view is attached to the window's frame view.
    let Some(frame_view) = (unsafe { content.superview() }) else {
        return;
    };
    let bounds = frame_view.bounds();
    let (w, h) = (bounds.size.width, bounds.size.height);
    // SAFETY: null planes let AppKit allocate the pixel buffer; the format is 8-bit RGBA.
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            (w * 2.0) as isize,
            (h * 2.0) as isize,
            8,
            4,
            true,
            false,
            objc2_app_kit::NSCalibratedRGBColorSpace,
            0,
            0,
        )
    };
    let Some(rep) = rep else {
        eprintln!("[preview] no bitmap");
        return;
    };
    rep.setSize(NSSize::new(w, h));
    frame_view.cacheDisplayInRect_toBitmapImageRep(bounds, &rep);
    let props = objc2_foundation::NSDictionary::new();
    // SAFETY: an empty property dictionary is valid for PNG output.
    let data = unsafe {
        rep.representationUsingType_properties(objc2_app_kit::NSBitmapImageFileType::PNG, &props)
    };
    match data {
        Some(data) if data.writeToFile_atomically(&NSString::from_str(path), true) => {
            eprintln!("[preview] wrote {path} ({w}x{h} pt)");
        }
        _ => eprintln!("[preview] could not write {path}"),
    }
}

fn main() {
    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("preview must run on the main thread");
        return;
    };
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--lang") {
        if let Some(code) = args.get(i + 1) {
            AppLanguage::shared().set_override_code(Some(code));
        }
    }
    let offscreen = args
        .iter()
        .position(|a| a == "--offscreen")
        .and_then(|i| args.get(i + 1).cloned());
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(if offscreen.is_some() {
        NSApplicationActivationPolicy::Prohibited
    } else {
        NSApplicationActivationPolicy::Regular
    });

    let scheduler = MainScheduler::new(mtm);
    let backend = Rc::new(FakeHost {
        scheduler,
        direct: RefCell::new(DirectConfig {
            enabled: true,
            port: DEFAULT_DIRECT_PORT,
            token: "0123456789abcdef0123456789abcdef".into(),
        }),
        lock_screen: Cell::new(false),
        login: Cell::new(true),
        share_tab: RefCell::new(None),
        controlled: vec!["p4".into()],
        permissions: !args.iter().any(|a| a == "--needs-permission"),
    });
    let model = HubViewModel::new(backend, Rc::new(scheduler));
    if let Some(path) = offscreen {
        render_offscreen(mtm, model, &path, &args);
        return;
    }
    let controller = MainWindowController::new(mtm, model);
    let host = Rc::new(PreviewHost {
        mtm,
        controller: controller.clone(),
        menu: NSMenu::new(mtm),
    });
    controller.show(true);

    if let Some(i) = args.iter().position(|a| a == "--snapshot") {
        if let Some(path) = args.get(i + 1).cloned() {
            let c = controller.clone();
            let dark = args.iter().any(|a| a == "--dark");
            let tab = args.iter().any(|a| a == "--direct");
            scheduler.after(
                Duration::from_millis(400),
                Box::new(move || {
                    if let Some(win) = c.window() {
                        if dark {
                            use objc2_app_kit::NSAppearanceCustomization;
                            // SAFETY: reading an immutable AppKit constant.
                            let name = unsafe { objc2_app_kit::NSAppearanceNameDarkAqua };
                            win.setAppearance(
                                objc2_app_kit::NSAppearance::appearanceNamed(name).as_deref(),
                            );
                        }
                    }
                    if tab {
                        c.model.set_share_tab(ShareTab::Direct);
                    }
                }),
            );
            let c = controller.clone();
            scheduler.after(
                Duration::from_millis(1500),
                Box::new(move || snapshot(&c, &path)),
            );
        }
    }
    if ui_test_harness::is_enabled(&args) {
        let host = host.clone();
        scheduler.after(
            Duration::from_millis(0),
            Box::new(move || ui_test_harness::run(host.mtm, &*host, &args)),
        );
    }
    app.run();
    drop(host);
}
