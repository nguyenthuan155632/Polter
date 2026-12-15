//! Opens the hub window with sample data and a fake host.
//!
//! `cargo run --example preview [-- --lang ja] [-- --ui-smoke] [-- --ui-fuzz --seed N --steps N]`

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::MainThreadOnly;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSMenu, NSMenuItem};
use objc2_foundation::{MainThreadMarker, NSString};
use polter_ui::model::DEFAULT_DIRECT_PORT;
use polter_ui::ui_test_harness::{self, make_ifaces, make_peers, UiTestHost};
use polter_ui::{
    AppLanguage, DesktopPeer, DirectChange, DirectConfig, Done, HostSnapshot, HubBackend,
    HubViewModel, LanInterface, MainScheduler, MainWindowController, QrMatrix, Scheduler,
};

struct FakeHost {
    scheduler: MainScheduler,
    direct: RefCell<DirectConfig>,
    lock_screen: Cell<bool>,
    login: Cell<bool>,
    share_tab: RefCell<Option<String>>,
    controlled: Vec<String>,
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
            device_name: "Preview Mac".into(),
            remote_url: Some(format!(
                "https://preview-mac.tail1234.ts.net:{}",
                polter_brand::DEFAULT_PORT
            )),
            network_error: None,
            display_error: None,
            screen_recording: true,
            accessibility: true,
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
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);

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
    });
    let model = HubViewModel::new(backend, Rc::new(scheduler));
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
                        c.model.set_share_tab(polter_ui::ShareTab::Direct);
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
