//! The running app: status item and menu, hub window, HTTP server start-up, Tailscale sync,
//! and wake / network observers.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSGraphicsContext,
    NSImage, NSMenu, NSMenuDelegate, NSMenuItem, NSSquareStatusItemLength, NSStatusBar,
    NSStatusItem, NSWorkspace, NSWorkspaceDidWakeNotification,
};
use objc2_core_graphics::{CGContext, CGLineCap};
use objc2_foundation::{
    NSAppleEventManager, NSNotification, NSObject, NSObjectProtocol, NSOperationQueue, NSRect,
    NSSize, NSString,
};
use polter_brand::APP_NAME;
use polter_net::{desktops, tailnet, TailnetMender};
use polter_platform::ScreenSet;
use polter_transfer::{ClipboardSync, PlatformTransfer, UploadRequest};
use polter_ui::model::Done;
use polter_ui::selftest::{self, SelftestHost};
use polter_ui::{
    FloatingAlert, HomeModel, HomeWindowController, Machine, MainScheduler, UiLanguage,
};

use crate::backend::{to_machine, AppBackend, BackendHooks};
use crate::host::{AppEngineHooks, Host, HostSystem};
use crate::main_thread::{DispatchMain, FileDisplayStore, MainExecutor, MainServices};
use crate::server::{HostServer, ServerConfig};
use crate::web::WebAssets;

const MACHINE_ITEM_TAG: isize = 100;
const RECENT_KEY: &str = "RecentDesktopNames";

#[link(name = "Network", kind = "framework")]
extern "C" {
    fn nw_path_monitor_create() -> *mut c_void;
    fn nw_path_monitor_set_queue(monitor: *mut c_void, queue: *mut c_void);
    fn nw_path_monitor_set_update_handler(
        monitor: *mut c_void,
        handler: &block2::DynBlock<dyn Fn(*mut c_void)>,
    );
    fn nw_path_monitor_start(monitor: *mut c_void);
    fn nw_path_monitor_cancel(monitor: *mut c_void);
    fn nw_path_get_status(path: *mut c_void) -> i32;
}

/// `nw_path_status_satisfied`.
const NW_PATH_SATISFIED: i32 = 1;
/// `keyAEPropData` ('prdt').
const KEY_AE_PROP_DATA: u32 = u32::from_be_bytes(*b"prdt");
/// `keyAELaunchedAsLogInItem` ('lgit').
const KEY_AE_LAUNCHED_AS_LOGIN_ITEM: u32 = u32::from_be_bytes(*b"lgit");

thread_local! {
    static APP: OnceCell<Rc<AppState>> = const { OnceCell::new() };
}

/// Runs `f` with the app state on the main thread.
fn with_app(f: impl FnOnce(&Rc<AppState>)) {
    APP.with(|cell| {
        if let Some(app) = cell.get() {
            f(app);
        }
    });
}

/// Runs `f` with the app state on the main queue.
fn post_to_app(f: impl FnOnce(&Rc<AppState>) + Send + 'static) {
    DispatchQueue::main().exec_async(move || with_app(f));
}

struct NetPathWatcher(NonNull<c_void>);

/// Main-thread state of the app.
pub struct AppState {
    mtm: MainThreadMarker,
    me: Weak<AppState>,
    args: Vec<String>,
    selftest_mode: bool,
    host: Arc<Host>,
    server: HostServer,
    recovery: Arc<TailnetMender>,
    report_tailnet_faults: Arc<AtomicBool>,
    delegate: OnceCell<Retained<MenuBarDelegate>>,
    menu_bar_item: RefCell<Option<Retained<NSStatusItem>>>,
    boot_failure: RefCell<Option<String>>,
    machines: RefCell<Vec<Machine>>,
    scan_notice: RefCell<String>,
    discovery_generation: Cell<u64>,
    home_window: RefCell<Option<Rc<HomeWindowController>>>,
    home_model: RefCell<Weak<HomeModel>>,
    launching_ids: RefCell<Vec<String>>,
    wake_token: RefCell<Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>>,
    path_watcher: RefCell<Option<NetPathWatcher>>,
    path_queue: RefCell<Option<DispatchRetained<DispatchQueue>>>,
}

/// Instance variables of [`MenuBarDelegate`].
pub struct AppIvars {
    state: Weak<AppState>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; MenuBarDelegate does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = AppIvars]
    /// Application and status-menu delegate.
    pub struct MenuBarDelegate;

    // SAFETY: NSObjectProtocol has no extra requirements.
    unsafe impl NSObjectProtocol for MenuBarDelegate {}

    // SAFETY: the methods below match the protocol's signatures.
    unsafe impl NSApplicationDelegate for MenuBarDelegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _notification: &NSNotification) {
            if let Some(state) = self.ivars().state.upgrade() {
                state.did_finish_launching();
            }
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _notification: &NSNotification) {
            if let Some(state) = self.ivars().state.upgrade() {
                state.will_terminate();
            }
        }

        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _sender: &NSApplication, _flag: bool) -> bool {
            if let Some(state) = self.ivars().state.upgrade() {
                state.present_home(true);
            }
            false
        }
    }

    // SAFETY: the methods below match the protocol's signatures.
    unsafe impl NSMenuDelegate for MenuBarDelegate {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            if let Some(state) = self.ivars().state.upgrade() {
                state.rebuild_menu(menu);
            }
        }

        #[unsafe(method(menuWillOpen:))]
        fn menu_will_open(&self, menu: &NSMenu) {
            if let Some(state) = self.ivars().state.upgrade() {
                state.menu_will_open(menu);
            }
        }

        #[unsafe(method(menuDidClose:))]
        fn menu_did_close(&self, _menu: &NSMenu) {
            if let Some(state) = self.ivars().state.upgrade() {
                state.discovery_generation.set(state.discovery_generation.get() + 1);
            }
        }
    }

    impl MenuBarDelegate {
        #[unsafe(method(openDesktop:))]
        fn open_machine_item(&self, sender: &NSMenuItem) {
            let Some(state) = self.ivars().state.upgrade() else { return };
            let Some(id) = sender
                .representedObject()
                .and_then(|o| o.downcast_ref::<NSString>().map(|s| s.to_string()))
            else {
                return;
            };
            let title = sender.title().to_string();
            state.open_machine(id, title);
        }

        #[unsafe(method(openMainWindow:))]
        fn show_home(&self, _sender: Option<&AnyObject>) {
            if let Some(state) = self.ivars().state.upgrade() {
                state.present_home(true);
            }
        }

        #[unsafe(method(connectAgain:))]
        fn retry_tailnet(&self, _sender: Option<&AnyObject>) {
            if let Some(state) = self.ivars().state.upgrade() {
                state.join_tailnet();
            }
        }
    }
);

impl MenuBarDelegate {
    fn new(mtm: MainThreadMarker, state: Weak<AppState>) -> Retained<MenuBarDelegate> {
        let this = MenuBarDelegate::alloc(mtm).set_ivars(AppIvars { state });
        // SAFETY: `init` of NSObject.
        unsafe { msg_send![super(this), init] }
    }
}

fn menu_item(
    mtm: MainThreadMarker,
    title: &str,
    action: Option<Sel>,
    key: &str,
) -> Retained<NSMenuItem> {
    // SAFETY: a plain item; the action, if any, is sent to the target set by the caller or
    // along the responder chain.
    unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            action,
            &NSString::from_str(key),
        )
    }
}

fn recent_names() -> HashMap<String, String> {
    crate::system::default_string_map(RECENT_KEY)
}

fn is_login_launch(args: &[String]) -> bool {
    if args.iter().any(|a| a == "--headless") {
        return true;
    }
    let Some(event) = NSAppleEventManager::sharedAppleEventManager().currentAppleEvent() else {
        return false;
    };
    // SAFETY: `paramDescriptorForKeyword:` takes an AEKeyword (u32) and returns an optional
    // descriptor.
    let param: Option<Retained<objc2_foundation::NSAppleEventDescriptor>> =
        unsafe { msg_send![&*event, paramDescriptorForKeyword: KEY_AE_PROP_DATA] };
    param.is_some_and(|d| d.enumCodeValue() == KEY_AE_LAUNCHED_AS_LOGIN_ITEM)
}

impl AppState {
    fn new(mtm: MainThreadMarker, args: Vec<String>) -> Rc<AppState> {
        let selftest_mode = selftest::is_enabled(&args);
        let settings_path = polter_net::settings::default_path();
        let transfer = PlatformTransfer::new();
        let clipboard = ClipboardSync::new(transfer.clone());
        let downloads = clipboard.downloads();
        let displays = ScreenSet::new(mtm, FileDisplayStore::new());
        DispatchMain::install(
            mtm,
            MainServices {
                clipboard,
                displays: RefCell::new(Box::new(displays)),
            },
        );
        crate::transports::register_transports();
        let main: Arc<dyn MainExecutor> = Arc::new(DispatchMain);
        let host = Host::new(
            HostSystem::live(settings_path),
            main,
            transfer.clone(),
            crate::transports::make_backend(),
            Arc::new(AppEngineHooks),
        );
        let handler_host = host.clone();
        let upload_transfer = transfer;
        let server = HostServer::new(ServerConfig {
            port: if selftest_mode {
                0
            } else {
                tailnet::LOOPBACK_PORT
            },
            web: Arc::new(WebAssets::embedded_or_folder(
                std::env::var(crate::web::WEB_FOLDER_VARIABLE)
                    .ok()
                    .as_deref(),
            )),
            handler: Arc::new(move |request| handler_host.handle(request)),
            open_upload: Arc::new(move |spec| {
                let mut request = UploadRequest::new(&spec.filename, &spec.destination);
                request.relative_path = spec.subpath.as_deref();
                request.transfer_id = spec.batch.as_deref();
                request.is_directory = spec.folder;
                request.destination_path = spec.target_dir.as_deref();
                request.lease_folder = true;
                upload_transfer.open_leased_upload(&request)
            }),
            find_download: Arc::new(move |token| {
                downloads.get(token).map(|entry| (entry.path, entry.name))
            }),
            apple_touch_icon: None,
            pacer: polter_http::TransferPacer::shared(),
        });
        let applier_server = server.clone();
        host.set_gate_applier(Some(Arc::new(move |config| {
            applier_server.apply_gate(config).map_err(|e| e.to_string())
        })));

        let report_tailnet_faults = Arc::new(AtomicBool::new(false));
        let sync_host = host.clone();
        let sync_server = server.clone();
        let sync_log = report_tailnet_faults.clone();
        let recovery = Arc::new(TailnetMender::new(
            polter_net::RecoveryTiming::default(),
            move || resync_tailnet(&sync_host, &sync_server, sync_log.load(Ordering::SeqCst)),
        ));

        Rc::new_cyclic(|me| AppState {
            mtm,
            me: me.clone(),
            args,
            selftest_mode,
            host,
            server,
            recovery,
            report_tailnet_faults,
            delegate: OnceCell::new(),
            menu_bar_item: RefCell::new(None),
            boot_failure: RefCell::new(None),
            machines: RefCell::new(Vec::new()),
            scan_notice: RefCell::new(UiLanguage::shared().t("menu.looking")),
            discovery_generation: Cell::new(0),
            home_window: RefCell::new(None),
            home_model: RefCell::new(Weak::new()),
            launching_ids: RefCell::new(Vec::new()),
            wake_token: RefCell::new(None),
            path_watcher: RefCell::new(None),
            path_queue: RefCell::new(None),
        })
    }

    fn delegate(&self) -> Option<&Retained<MenuBarDelegate>> {
        self.delegate.get()
    }

    fn did_finish_launching(&self) {
        let mtm = self.mtm;
        let started_by_login = is_login_launch(&self.args);
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSSquareStatusItemLength);
        if let Some(button) = item.button(mtm) {
            button.setImage(Some(&status_bar_icon()));
            button.setToolTip(Some(&NSString::from_str(APP_NAME)));
        }
        let menu = NSMenu::new(mtm);
        if let Some(delegate) = self.delegate() {
            menu.setDelegate(Some(ProtocolObject::from_ref(&**delegate)));
        }
        item.setMenu(Some(&menu));
        *self.menu_bar_item.borrow_mut() = Some(item);

        if !self.selftest_mode && !crate::system::default_bool("ConfiguredLoginItem") {
            let status = crate::system::login_item_status();
            let result = if status != crate::system::LOGIN_ITEM_ENABLED
                && status != crate::system::LOGIN_ITEM_REQUIRES_APPROVAL
            {
                crate::system::set_starts_at_login(true)
            } else {
                Ok(())
            };
            match result {
                Ok(()) => crate::system::set_default_bool("ConfiguredLoginItem", true),
                Err(e) => eprintln!("{APP_NAME} login item: {e}"),
            }
        }

        let server = self.server.clone();
        std::thread::Builder::new()
            .name("http".to_string())
            .spawn(move || {
                if let Err(e) = server.run() {
                    let message = e.to_string();
                    eprintln!("{APP_NAME} HTTP: {message}");
                    post_to_app(move |app| *app.boot_failure.borrow_mut() = Some(message));
                }
            })
            .ok();
        if !started_by_login {
            self.present_home(false);
        }

        let server = self.server.clone();
        let host = self.host.clone();
        let selftest_mode = self.selftest_mode;
        std::thread::spawn(move || {
            if let Err(e) = server.wait_until_ready() {
                let message = e.to_string();
                if selftest_mode {
                    eprintln!("[selftest] server failed to start");
                    std::process::exit(1);
                }
                post_to_app(move |app| *app.boot_failure.borrow_mut() = Some(message));
                return;
            }
            if selftest_mode {
                post_to_app(|app| {
                    let args = app.args.clone();
                    selftest::run(app.mtm, &**app, &args);
                });
                return;
            }
            if host.gate_settings().enabled {
                match host.change_gate(Some(true), None, false) {
                    Ok(_) => post_to_app(|app| app.reload_host()),
                    Err(e) => eprintln!("{APP_NAME} Direct Network: {e}"),
                }
            }
            post_to_app(|app| {
                let restored =
                    DispatchMain::with(app.mtm, |s| s.displays.borrow_mut().revive_virtual());
                if let Some(Err(e)) = restored {
                    app.host.set_screen_problem(Some(e.message().to_string()));
                }
                app.reload_host();
                app.watch_tailnet();
                app.join_tailnet();
            });
        });
    }

    fn will_terminate(&self) {
        self.host.restore_windows();
        self.host.lift_privacy_screen();
        self.recovery.stop();
        self.discovery_generation
            .set(self.discovery_generation.get() + 1);
        if let Some(monitor) = self.path_watcher.borrow_mut().take() {
            // SAFETY: the monitor was created by `nw_path_monitor_create` and is still alive.
            unsafe { nw_path_monitor_cancel(monitor.0.as_ptr()) };
        }
        if let Some(observer) = self.wake_token.borrow_mut().take() {
            let center = NSWorkspace::sharedWorkspace().notificationCenter();
            // SAFETY: the token came from `addObserverForName:object:queue:usingBlock:`.
            unsafe { center.removeObserver(observer.as_ref()) };
        }
    }

    fn watch_tailnet(&self) {
        if self.wake_token.borrow().is_none() {
            let recovery = self.recovery.clone();
            let block = RcBlock::new(move |_n: NonNull<NSNotification>| recovery.on_system_wake());
            let center = NSWorkspace::sharedWorkspace().notificationCenter();
            // SAFETY: the block only touches thread-safe state; NSWorkspaceDidWakeNotification
            // is an immutable constant.
            let token = unsafe {
                center.addObserverForName_object_queue_usingBlock(
                    Some(NSWorkspaceDidWakeNotification),
                    None,
                    Some(&NSOperationQueue::mainQueue()),
                    &block,
                )
            };
            *self.wake_token.borrow_mut() = Some(token);
        }
        if self.path_watcher.borrow().is_none() {
            let queue = DispatchQueue::new(
                &format!("{}.path-monitor", polter_brand::BUNDLE_ID),
                DispatchQueueAttr::SERIAL,
            );
            let prior_path_status = Arc::new(AtomicI32::new(-1));
            let recovery = self.recovery.clone();
            let host = self.host.clone();
            let handler = RcBlock::new(move |path: *mut c_void| {
                // SAFETY: the handler receives a live nw_path_t.
                let status = unsafe { nw_path_get_status(path) };
                let had_initial = prior_path_status.swap(status, Ordering::SeqCst) != -1;
                if had_initial && status == NW_PATH_SATISFIED {
                    recovery.on_network_back(host.access().is_some());
                }
            });
            // SAFETY: creates a monitor (+1, kept for the app's lifetime); the queue outlives
            // it (stored below) and the handler block is copied by the framework.
            let monitor = unsafe { nw_path_monitor_create() };
            if let Some(monitor) = NonNull::new(monitor) {
                let queue_ptr = DispatchRetained::as_ptr(&queue).as_ptr() as *mut c_void;
                // SAFETY: valid monitor, queue and block.
                unsafe {
                    nw_path_monitor_set_queue(monitor.as_ptr(), queue_ptr);
                    nw_path_monitor_set_update_handler(monitor.as_ptr(), &handler);
                    nw_path_monitor_start(monitor.as_ptr());
                }
                *self.path_watcher.borrow_mut() = Some(NetPathWatcher(monitor));
                *self.path_queue.borrow_mut() = Some(queue);
            }
        }
    }

    fn reload_host(&self) {
        if let Some(model) = self.home_model.borrow().upgrade() {
            model.reload_host();
        }
    }

    /// Syncs Tailscale (logging errors from now on), then refreshes the hub's peers.
    fn join_tailnet(&self) {
        if self.selftest_mode {
            return;
        }
        self.report_tailnet_faults.store(true, Ordering::SeqCst);
        let recovery = self.recovery.clone();
        std::thread::spawn(move || {
            recovery.recover_now(false);
            post_to_app(|app| {
                if let Some(model) = app.home_model.borrow().upgrade() {
                    model.rescan_machines(true, false);
                }
            });
        });
    }

    fn machine_menu_items(&self) -> Vec<Retained<NSMenuItem>> {
        let mtm = self.mtm;
        let machines = self.machines.borrow();
        if machines.is_empty() {
            let item = menu_item(mtm, &self.scan_notice.borrow(), None, "");
            item.setTag(MACHINE_ITEM_TAG);
            return vec![item];
        }
        let lang = UiLanguage::shared();
        machines
            .iter()
            .map(|peer| {
                let title = if self.host.media().is_driven_by(&peer.id) {
                    lang.t_args("menu.controlling", &[("name", &peer.name)])
                } else if peer.available {
                    peer.name.clone()
                } else {
                    lang.t_args("menu.unavailable", &[("name", &peer.name)])
                };
                let action = peer.available.then(|| sel!(openDesktop:));
                let item = menu_item(mtm, &title, action, "");
                let id = NSString::from_str(&peer.id);
                let target: Option<&AnyObject> = self.delegate().map(|d| &****d);
                // SAFETY: the delegate outlives the menu; the represented object is an NSString.
                unsafe {
                    item.setTarget(target);
                    item.setRepresentedObject(Some(&id));
                }
                item.setTag(MACHINE_ITEM_TAG);
                item
            })
            .collect()
    }

    fn refresh_machine_items(&self, menu: &NSMenu) {
        let desired = self.machine_menu_items();
        let items = menu.itemArray();
        let existing: Vec<isize> = (0..items.count())
            .filter(|&i| items.objectAtIndex(i).tag() == MACHINE_ITEM_TAG)
            .map(|i| i as isize)
            .collect();
        let Some(&first) = existing.first() else {
            return;
        };
        if existing.len() == desired.len() {
            for (idx, next) in existing.iter().zip(&desired) {
                let Some(current) = menu.itemAtIndex(*idx) else {
                    continue;
                };
                if current.title().to_string() != next.title().to_string() {
                    current.setTitle(&next.title());
                }
                // SAFETY: copies target, action and represented object between menu items.
                unsafe {
                    if current.action() != next.action() {
                        current.setAction(next.action());
                    }
                    current.setTarget(next.target().as_deref());
                    current.setRepresentedObject(next.representedObject().as_deref());
                }
            }
            return;
        }
        for idx in existing.iter().rev() {
            menu.removeItemAtIndex(*idx);
        }
        for (offset, item) in desired.iter().enumerate() {
            menu.insertItem_atIndex(item, first + offset as isize);
        }
    }

    fn rebuild_menu(&self, menu: &NSMenu) {
        let mtm = self.mtm;
        let lang = UiLanguage::shared();
        menu.removeAllItems();
        let title = self.boot_failure.borrow().clone().unwrap_or_else(|| {
            if self.host.access().is_none() {
                lang.t("menu.local")
            } else {
                lang.t_args(
                    "menu.connected",
                    &[("count", &self.host.media().live_sessions().to_string())],
                )
            }
        });
        menu.addItem(&menu_item(mtm, &title, None, ""));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        for item in self.machine_menu_items() {
            menu.addItem(&item);
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        let target: Option<&AnyObject> = self.delegate().map(|d| &****d);
        let open = menu_item(mtm, &lang.t("menu.open"), Some(sel!(openMainWindow:)), ",");
        // SAFETY: the delegate outlives the menu.
        unsafe { open.setTarget(target) };
        menu.addItem(&open);
        if self.host.tailnet_problem().is_some() {
            let connect = menu_item(
                mtm,
                &lang.t("menu.connectTailscale"),
                Some(sel!(connectAgain:)),
                "",
            );
            // SAFETY: the delegate outlives the menu.
            unsafe { connect.setTarget(target) };
            menu.addItem(&connect);
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&menu_item(
            mtm,
            &lang.t("menu.quit"),
            Some(sel!(terminate:)),
            "q",
        ));
    }

    fn menu_will_open(&self, menu: &NSMenu) {
        let generation = self.discovery_generation.get() + 1;
        self.discovery_generation.set(generation);
        let recent = recent_names();
        let path = self.host.system().settings_path.clone();
        let menu = objc2::Message::retain(menu);
        let menu = dispatch2::MainThreadBound::new(menu, self.mtm);
        std::thread::spawn(move || {
            let result = desktops::discover(&recent, None, &path, None)
                .map(|found| found.iter().map(to_machine).collect::<Vec<_>>())
                .map_err(|e| e.message().to_string());
            post_to_app(move |app| {
                if app.discovery_generation.get() != generation {
                    return;
                }
                match result {
                    Ok(found) => {
                        *app.machines.borrow_mut() = found;
                        *app.scan_notice.borrow_mut() = UiLanguage::shared().t("menu.noPeers");
                    }
                    Err(e) => {
                        app.machines.borrow_mut().clear();
                        *app.scan_notice.borrow_mut() = e;
                    }
                }
                app.refresh_machine_items(menu.get(app.mtm));
            });
        });
    }

    fn set_opening(&self, ids: Vec<String>) {
        *self.launching_ids.borrow_mut() = ids.clone();
        if let Some(model) = self.home_model.borrow().upgrade() {
            model.set_opening_ids(ids);
        }
    }

    fn open_machine(&self, id: String, fallback_title: String) {
        if self.launching_ids.borrow().contains(&id) {
            return;
        }
        let mut ids = self.launching_ids.borrow().clone();
        ids.push(id.clone());
        self.set_opening(ids);
        let machine_name = self
            .machines
            .borrow()
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| fallback_title.clone());
        std::thread::spawn(move || {
            let finish = |id: String| {
                post_to_app(move |app| {
                    let ids: Vec<String> = app
                        .launching_ids
                        .borrow()
                        .iter()
                        .filter(|x| **x != id)
                        .cloned()
                        .collect();
                    app.set_opening(ids);
                });
            };
            let url = tailnet::peers()
                .map_err(|e| e.message().to_string())
                .and_then(|nodes| {
                    nodes
                        .iter()
                        .find(|n| n.id == id && n.online)
                        .and_then(|n| n.url())
                        .ok_or_else(|| "The file doesn’t exist.".to_string())
                });
            let url = match url {
                Ok(url) => url,
                Err(raw) => {
                    post_to_app(move |app| app.present_open_failed(&fallback_title, &raw));
                    finish(id);
                    return;
                }
            };
            let (opened, focused_existing) = crate::viewer::launch_viewer(&url, &machine_name);
            if opened {
                let (id2, name2) = (id.clone(), machine_name.clone());
                post_to_app(move |app| {
                    let mut recent = recent_names();
                    recent.insert(id2.clone(), name2);
                    crate::system::set_default_string_map(RECENT_KEY, &recent);
                    if let Some(model) = app.home_model.borrow().upgrade() {
                        model.mark_viewing(&id2, true);
                    }
                });
                let cooldown = if focused_existing {
                    Duration::from_millis(500)
                } else {
                    Duration::from_secs(3)
                };
                std::thread::sleep(cooldown);
                if let Some(actual) = desktops::is_being_viewed(&url) {
                    let id3 = id.clone();
                    post_to_app(move |app| {
                        if let Some(model) = app.home_model.borrow().upgrade() {
                            model.mark_viewing(&id3, actual);
                        }
                    });
                }
            }
            finish(id);
        });
    }

    fn present_open_failed(&self, title: &str, failure_text: &str) {
        let lang = UiLanguage::shared();
        let status = format!(
            "peer={title}, tailscaleConnected={}, networkError={}",
            self.host.access().is_some(),
            self.host
                .tailnet_problem()
                .unwrap_or_else(|| "none".to_string())
        );
        FloatingAlert::show_failure(
            self.mtm,
            "open-peer-failed",
            &lang.t_args("alert.openFailed", &[("name", title)]),
            &lang.t("alert.checkTailscale"),
            &format!("Open remote desktop ({title})"),
            failure_text,
            &status,
            Rc::new(put_brief_on_clipboard),
        );
    }

    fn present_home(&self, rescan_machines: bool) {
        if self.home_window.borrow().is_none() {
            let backend = AppBackend::new(self.host.clone(), self.backend_hooks(), Some(self.mtm));
            let model = HomeModel::new(Rc::new(backend), Rc::new(MainScheduler::new(self.mtm)));
            model.set_opening_ids(self.launching_ids.borrow().clone());
            *self.home_model.borrow_mut() = Rc::downgrade(&model);
            *self.home_window.borrow_mut() = Some(HomeWindowController::new(self.mtm, model));
        }
        let window = self.home_window.borrow().clone();
        if let Some(window) = window {
            window.show(rescan_machines);
        }
    }

    fn backend_hooks(&self) -> BackendHooks {
        let me = self.me.clone();
        let sync_me = self.me.clone();
        let open_me = self.me.clone();
        BackendHooks {
            sync_tailnet: Box::new(move |done: Done<()>| {
                let Some(app) = sync_me.upgrade() else {
                    done(());
                    return;
                };
                if app.selftest_mode {
                    done(());
                    return;
                }
                let done = dispatch2::MainThreadBound::new(done, app.mtm);
                let recovery = app.recovery.clone();
                std::thread::spawn(move || {
                    recovery.recover_now(false);
                    DispatchQueue::main().exec_async(move || {
                        if let Some(mtm) = MainThreadMarker::new() {
                            (done.into_inner(mtm))(());
                        }
                    });
                });
            }),
            open_machine: Box::new(move |peer: &Machine| {
                if let Some(app) = open_me.upgrade() {
                    app.open_machine(peer.id.clone(), peer.name.clone());
                }
            }),
            machines_changed: Box::new(move |found: &[Machine]| {
                if let Some(app) = me.upgrade() {
                    *app.machines.borrow_mut() = found.to_vec();
                    *app.scan_notice.borrow_mut() = UiLanguage::shared().t("menu.noPeers");
                }
            }),
            recent_names: Box::new(recent_names),
        }
    }
}

impl SelftestHost for AppState {
    fn home_window(&self) -> Option<Rc<HomeWindowController>> {
        self.home_window.borrow().clone()
    }

    fn present_home(&self, rescan_machines: bool) {
        AppState::present_home(self, rescan_machines);
    }

    fn rebuild_status_menu(&self) -> Option<usize> {
        let item = self.menu_bar_item.borrow().clone()?;
        let menu = item.menu(self.mtm)?;
        self.rebuild_menu(&menu);
        usize::try_from(menu.numberOfItems()).ok()
    }

    fn handle_reopen(&self) {
        AppState::present_home(self, true);
    }
}

fn put_brief_on_clipboard(context: &str, error: &str, status: &str) {
    let prompt = crate::troubleshoot::compose_brief(
        context,
        error,
        status,
        &UiLanguage::shared().active_code(),
        &crate::troubleshoot::os_summary(),
        &crate::troubleshoot::host_version(),
    );
    crate::system::copy_to_general_pasteboard(&prompt);
}

/// One Tailscale sync: connect (with a grace retry when already connected), then publish the
/// result to the server and host. Returns whether the tailnet is reachable.
fn resync_tailnet(host: &Host, server: &HostServer, log_errors: bool) -> bool {
    let had_link = host.access().is_some();
    match tailnet::connect_retrying(
        had_link,
        tailnet::RETRY_PAUSE,
        tailnet::connect,
        std::thread::sleep,
    ) {
        Ok(access) => {
            server.set_tailnet_link(Some(&access.url));
            host.set_access(Some(access));
            host.set_tailnet_problem(None);
        }
        Err(e) => {
            server.set_tailnet_link(None);
            host.set_access(None);
            host.set_tailnet_problem(Some(e.message().to_string()));
            if log_errors {
                eprintln!("{APP_NAME} Tailscale: {}", e.message());
            }
        }
    }
    post_to_app(|app| app.reload_host());
    host.access().is_some()
}

/// The 18 x 18 pt template icon: screen bezel, smiling face and pointer.
fn status_bar_icon() -> Retained<NSImage> {
    let handler = RcBlock::new(|_rect: NSRect| -> Bool {
        let Some(context) = NSGraphicsContext::currentContext() else {
            return Bool::NO;
        };
        let ctx = context.CGContext();
        draw_status_icon(&ctx);
        Bool::YES
    });
    let image =
        NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(18.0, 18.0), true, &handler);
    image.setTemplate(true);
    image.setAccessibilityDescription(Some(&NSString::from_str(APP_NAME)));
    image
}

fn draw_status_icon(ctx: &CGContext) {
    let c = Some(ctx);
    CGContext::set_gray_fill_color(c, 0.0, 1.0);
    CGContext::set_gray_stroke_color(c, 0.0, 1.0);
    // Icon geometry (combined bbox x 245.2..799, y 294.4..785) mapped into 18 x 18 pt.
    let scale = 16.0 / 554.0;
    let tx = 1.0 - 245.2 * scale;
    let ty = (18.0 - 491.0 * scale) * 0.5 - 294.4 * scale;
    let mv = |x: f64, y: f64| CGContext::move_to_point(c, x, y);
    let ln = |x: f64, y: f64| CGContext::add_line_to_point(c, x, y);
    let cv = |x: f64, y: f64, c1x: f64, c1y: f64, c2x: f64, c2y: f64| {
        CGContext::add_curve_to_point(c, c1x, c1y, c2x, c2y, x, y)
    };

    // Open screen bezel.
    CGContext::save_g_state(c);
    CGContext::translate_ctm(c, tx, ty);
    CGContext::scale_ctm(c, scale, scale);
    CGContext::translate_ctm(c, 40.96, 39.56);
    CGContext::scale_ctm(c, 0.92, 0.92);
    CGContext::begin_path(c);
    mv(326.0, 277.0);
    ln(698.0, 277.0);
    cv(802.0, 380.0, 766.0, 277.0, 802.0, 312.0);
    ln(802.0, 564.2);
    cv(777.0, 589.14, 802.0, 582.8, 792.2, 594.6);
    cv(754.0, 562.2, 761.7, 583.65, 754.0, 578.8);
    ln(754.0, 382.0);
    cv(697.0, 325.0, 754.0, 347.0, 733.0, 325.0);
    ln(327.0, 325.0);
    cv(270.0, 382.0, 291.0, 325.0, 270.0, 347.0);
    ln(270.0, 607.0);
    cv(327.0, 664.0, 270.0, 642.0, 291.0, 664.0);
    ln(534.8, 664.0);
    cv(557.6, 687.0, 547.5, 664.0, 553.4, 671.9);
    cv(536.6, 712.0, 561.7, 701.75, 552.7, 712.0);
    ln(326.0, 712.0);
    cv(222.0, 607.0, 255.0, 712.0, 222.0, 678.0);
    ln(222.0, 382.0);
    cv(326.0, 277.0, 222.0, 312.0, 256.0, 277.0);
    CGContext::close_path(c);
    CGContext::fill_path(c);

    // Smiling face inside the screen.
    CGContext::set_line_cap(c, CGLineCap::Round);
    CGContext::begin_path(c);
    mv(374.0, 474.0);
    ln(374.0, 482.0);
    mv(634.0, 474.0);
    ln(634.0, 482.0);
    CGContext::set_line_width(c, 38.0);
    CGContext::stroke_path(c);
    CGContext::begin_path(c);
    mv(468.0, 506.0);
    CGContext::add_quad_curve_to_point(c, 504.0, 548.0, 540.0, 506.0);
    CGContext::set_line_width(c, 28.0);
    CGContext::stroke_path(c);
    CGContext::restore_g_state(c);

    // Angled pointer.
    CGContext::save_g_state(c);
    CGContext::translate_ctm(c, tx, ty);
    CGContext::scale_ctm(c, scale, scale);
    CGContext::translate_ctm(c, 10.0, 9.0);
    CGContext::begin_path(c);
    mv(566.0, 580.0);
    cv(588.0, 559.0, 559.0, 559.0, 569.0, 552.0);
    ln(772.0, 625.0);
    cv(772.0, 656.0, 793.0, 632.0, 789.0, 652.0);
    ln(723.0, 669.0);
    ln(766.0, 718.0);
    cv(762.0, 766.0, 781.0, 735.0, 779.0, 753.0);
    cv(715.0, 763.0, 747.0, 778.0, 726.0, 776.0);
    ln(666.0, 706.0);
    ln(642.0, 747.0);
    cv(612.0, 745.0, 633.0, 763.0, 617.0, 761.0);
    CGContext::close_path(c);
    CGContext::fill_path(c);
    CGContext::restore_g_state(c);
}

/// Runs the app (status item, server, window) until it quits.
pub fn run(args: Vec<String>) {
    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("{APP_NAME} must start on the main thread");
        std::process::exit(1);
    };
    let state = AppState::new(mtm, args);
    let delegate = MenuBarDelegate::new(mtm, Rc::downgrade(&state));
    let _ = state.delegate.set(delegate.clone());
    APP.with(|cell| {
        let _ = cell.set(state.clone());
    });
    let app = NSApplication::sharedApplication(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.run();
    drop(state);
}
