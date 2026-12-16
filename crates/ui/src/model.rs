//! Data the window shows, the host interface it talks to, and the hub view model.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::time::{Duration, SystemTime};

use crate::language::UiLanguage;

/// Default port of the direct (LAN / VPN) network listener.
pub const GATE_DEFAULT_PORT: u16 = 7444;
/// Loopback port of the local HTTP server; the direct port may not use it.
pub const LOOPBACK_PORT: u16 = 17581;
/// Tailscale Serve port; the direct port may not use it.
pub const SERVE_PORT: u16 = polter_brand::DEFAULT_PORT;

/// Error text the host reports while Tailscale reconnects.
pub const TAILSCALE_RECONNECTING_ERROR: &str = "Waiting for Tailscale to reconnect...";

/// A LAN interface of a peer, used to send Wake-on-LAN packets.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WakeNic {
    /// Interface name ("en0").
    pub name: String,
    /// MAC address.
    pub mac: String,
    /// IPv4 address.
    pub ip: String,
    /// IPv4 broadcast address.
    pub broadcast: String,
    /// CIDR subnet, may be empty.
    pub subnet: String,
}

/// Another desktop on the tailnet.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Machine {
    /// Tailscale node id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Online and running the app.
    pub available: bool,
    /// Round-trip latency in milliseconds.
    pub ping_ms: Option<i64>,
    /// `direct`, `relay:` plus the DERP region, or absent.
    pub path_kind: Option<String>,
    /// This Mac is currently viewing that peer.
    pub viewing: bool,
    /// "desktop" or "laptop".
    pub mac_kind: Option<String>,
    /// Viewer URL of the peer.
    pub url: Option<String>,
    /// LAN interfaces usable for Wake-on-LAN.
    pub lan: Vec<WakeNic>,
    /// Last time the peer was seen online.
    pub seen_at: Option<SystemTime>,
}

impl Machine {
    /// True when the peer reported at least one LAN interface.
    pub fn is_wakeable(&self) -> bool {
        !self.lan.is_empty()
    }
}

/// An IPv4 interface that the direct network listens on.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GateAddress {
    /// Interface name.
    pub name: String,
    /// IPv4 address.
    pub address: String,
    /// Label shown in the picker (for example `Wi-Fi · 10.0.1.7`).
    pub label: String,
}

/// Direct network settings of the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateSettings {
    /// Listener enabled.
    pub enabled: bool,
    /// Listener port.
    pub port: u16,
    /// Access token.
    pub token: String,
}

impl Default for GateSettings {
    fn default() -> Self {
        GateSettings {
            enabled: false,
            port: GATE_DEFAULT_PORT,
            token: String::new(),
        }
    }
}

/// Everything the view model reads from the host in one refresh.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HostSnapshot {
    /// Localized computer name.
    pub mac_name: String,
    /// Tailscale share URL, set when the tailnet is reachable.
    pub tailnet_link: Option<String>,
    /// Tailscale setup error.
    pub tailnet_problem: Option<String>,
    /// Virtual display error.
    pub screen_problem: Option<String>,
    /// Screen Recording permission granted.
    pub can_capture: bool,
    /// Accessibility permission granted.
    pub accessibility: bool,
    /// Login item enabled.
    pub starts_at_login: bool,
    /// Lock Screen input helper enabled.
    pub unlock_helper: bool,
    /// Active viewer sessions.
    pub connections: usize,
    /// Direct network settings.
    pub gate_settings: GateSettings,
    /// Direct network error.
    pub gate_problem: Option<String>,
    /// Active IPv4 interfaces.
    pub gate_addresses: Vec<GateAddress>,
}

/// A change to the direct network settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateChange {
    /// Enable or disable the listener.
    Switch(bool),
    /// Generate a new access token.
    RenewToken,
    /// Move the listener to another port.
    Port(u16),
}

/// QR module matrix, row-major, `true` = dark; `size` x `size` modules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrMatrix {
    /// Modules per side.
    pub size: usize,
    /// `size * size` modules, row 0 first (top row).
    pub modules: Vec<bool>,
}

impl QrMatrix {
    /// Module at column `x`, row `y`.
    pub fn get(&self, x: usize, y: usize) -> bool {
        self.modules
            .get(y * self.size + x)
            .copied()
            .unwrap_or(false)
    }
}

/// Completion called once on the main thread.
pub type Done<T> = Box<dyn FnOnce(T)>;

/// What the window needs from the host. Every method is called on the main thread, and every
/// completion must be called exactly once, on the main thread (it may be called before the
/// method returns).
pub trait HomeBackend {
    /// Current host state.
    fn snapshot(&self) -> HostSnapshot;
    /// True when the tailnet is reachable (the host has Tailscale access).
    fn has_tailnet_access(&self) -> bool;
    /// Current Tailscale setup error.
    fn tailnet_problem(&self) -> Option<String>;
    /// True when the peer `machine_id` is controlling this Mac.
    fn is_controller(&self, machine_id: &str) -> bool;
    /// "desktop" or "laptop".
    fn this_mac_kind(&self) -> String;
    /// Stored share tab ("tailscale" or "direct").
    fn stored_share_mode(&self) -> Option<String>;
    /// Persists the share tab.
    fn store_share_mode(&self, tab: &str);
    /// Re-checks the Tailscale connection.
    fn sync_tailnet(&self, done: Done<()>);
    /// Discovers peers; `early_results` may report early results before `done`.
    fn scan_machines(
        &self,
        early_results: Option<Box<dyn Fn(Vec<Machine>)>>,
        done: Done<Result<Vec<Machine>, String>>,
    );
    /// The peer list changed (the status menu shows it).
    fn machines_changed(&self, machines: &[Machine]);
    /// Opens the viewer of `peer`.
    fn open_machine(&self, machine: &Machine);
    /// Asks the peer at `url` whether this Mac is viewing it.
    fn ask_viewing(&self, url: &str, done: Done<Option<bool>>);
    /// Sends Wake-on-LAN through an online peer; `Ok` carries the relay host name.
    fn wake_machine(
        &self,
        lan: &[WakeNic],
        online_machines: &[Machine],
        own_name: &str,
        done: Done<Result<String, String>>,
    );
    /// Applies a direct network change.
    fn change_gate(&self, change: GateChange, done: Done<Result<(), String>>);
    /// Requests a permission ("screen" or "control") or opens its settings pane.
    fn ask_grant(&self, kind: &str);
    /// Registers or unregisters the login item.
    fn set_starts_at_login(&self, enabled: bool, done: Done<Result<(), String>>);
    /// Enables or disables the Lock Screen input helper.
    fn set_unlock_helper(&self, enabled: bool, done: Done<Result<(), String>>);
    /// Puts `text` on the general pasteboard.
    fn copy_to_clipboard(&self, text: &str);
    /// Puts a troubleshooting prompt for an AI assistant on the pasteboard.
    fn put_brief_on_clipboard(&self, context: &str, error: &str, status: &str);
    /// Opens the troubleshooting documentation for the resolved language code.
    fn open_troubleshooting(&self, language_tag: &str);
    /// Encodes `text` as a QR matrix (error correction level L).
    fn qr_matrix(&self, text: &str) -> Option<QrMatrix>;
}

/// Runs a closure later on the main thread.
pub trait Scheduler {
    /// Runs `f` after `delay`.
    fn after(&self, delay: Duration, f: Box<dyn FnOnce()>);
}

/// True for simple prerequisite errors that have a clear user action (install or log in to
/// Tailscale, or enable HTTPS in the admin console).
pub fn is_tailnet_setup_step(error: &str) -> bool {
    error.contains("login.tailscale.com/admin/dns")
        || error == "Set up Tailscale to continue."
        || error == "Tailscale is not connected."
        || error == TAILSCALE_RECONNECTING_ERROR
}

/// Direct network share URL.
pub fn gate_link(ip: &str, port: u16, token: &str) -> String {
    format!("http://{ip}:{port}/?token={token}")
}

fn choose_gate_link(
    enabled: bool,
    token: &str,
    interfaces: &[GateAddress],
    selected: &str,
    port: u16,
) -> Option<String> {
    if !enabled || token.is_empty() {
        return None;
    }
    let ip = interfaces
        .iter()
        .find(|i| i.address == selected)
        .map(|i| i.address.clone())
        .or_else(|| interfaces.first().map(|i| i.address.clone()))?;
    Some(gate_link(&ip, port, token))
}

/// Which share card is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareMode {
    /// Tailscale URL card.
    Tailnet,
    /// Gate (direct network) card.
    Gate,
}

/// Which "Copy for AI" button shows "Copied".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BriefTopic {
    /// Tailscale share card.
    Tailnet,
    /// Gate share card.
    Gate,
    /// Devices section.
    Scan,
}

/// Transient status shown on an offline peer after a wake attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeNote {
    /// Short message.
    pub message: String,
    /// Shown in orange instead of green.
    pub is_failure: bool,
    /// Tooltip detail.
    pub detail: Option<String>,
}

/// Immutable snapshot the window renders.
#[derive(Debug, Clone, PartialEq)]
pub struct HomeState {
    /// Resolved language code.
    pub language_tag: String,
    /// Computer name.
    pub mac_name: String,
    /// Tailscale share URL.
    pub tailnet_link: Option<String>,
    /// Tailscale error.
    pub tailnet_problem: Option<String>,
    /// Virtual display error.
    pub screen_problem: Option<String>,
    /// Screen Recording granted.
    pub can_capture: bool,
    /// Accessibility granted.
    pub accessibility: bool,
    /// Login item enabled.
    pub starts_at_login: bool,
    /// Lock Screen input helper enabled.
    pub unlock_helper: bool,
    /// Active viewer sessions.
    pub connections: usize,
    /// Peers.
    pub machines: Vec<Machine>,
    /// Peers controlling this Mac.
    pub controller_ids: HashSet<String>,
    /// Peers being opened.
    pub opening_ids: Vec<String>,
    /// Peers being woken.
    pub waking_ids: Vec<String>,
    /// Wake feedback per peer.
    pub wake_notes: HashMap<String, WakeNote>,
    /// Peer whose URL was just copied.
    pub copied_machine: Option<String>,
    /// Discovery running.
    pub discovering: bool,
    /// Discovery error.
    pub scan_problem: Option<String>,
    /// Tailscale URL just copied.
    pub copied: bool,
    /// Direct network enabled.
    pub gate_on: bool,
    /// Direct network port.
    pub gate_port: u16,
    /// Direct network token.
    pub gate_token: String,
    /// Direct network interfaces.
    pub gate_addresses: Vec<GateAddress>,
    /// Selected interface address.
    pub gate_choice: String,
    /// Direct network error.
    pub gate_problem: Option<String>,
    /// Direct URL just copied.
    pub gate_copied: bool,
    /// Shown share card.
    pub share_mode: ShareMode,
    /// AI prompt just copied for this target.
    pub brief_copied: Option<BriefTopic>,
}

impl HomeState {
    /// Direct share URL for the selected (or first) interface.
    pub fn gate_link(&self) -> Option<String> {
        choose_gate_link(
            self.gate_on,
            &self.gate_token,
            &self.gate_addresses,
            &self.gate_choice,
            self.gate_port,
        )
    }
}

#[derive(Debug, Clone)]
struct Fields {
    mac_name: String,
    tailnet_link: Option<String>,
    tailnet_problem: Option<String>,
    screen_problem: Option<String>,
    can_capture: bool,
    accessibility: bool,
    starts_at_login: bool,
    unlock_helper: bool,
    connections: usize,
    machines: Vec<Machine>,
    opening_ids: Vec<String>,
    waking_ids: Vec<String>,
    wake_notes: HashMap<String, WakeNote>,
    copied_machine: Option<String>,
    brief_copied: Option<BriefTopic>,
    discovering: bool,
    scan_problem: Option<String>,
    copied: bool,
    gate_on: bool,
    gate_port: u16,
    gate_token: String,
    gate_addresses: Vec<GateAddress>,
    gate_choice: String,
    gate_problem: Option<String>,
    gate_copied: bool,
    share_mode: ShareMode,
}

#[derive(Default)]
struct Internal {
    gate_busy: bool,
    gate_wanted: Option<bool>,
    copy_gen: u64,
    gate_copy_gen: u64,
    machine_copy_gen: u64,
    ai_copy_gen: u64,
    wake_note_gen: HashMap<String, u64>,
    viewing_clock: u64,
    viewing_marks: HashMap<String, (bool, u64)>,
    scan_running: bool,
    next_gen: u64,
}

impl Internal {
    fn bump(&mut self) -> u64 {
        self.next_gen += 1;
        self.next_gen
    }
}

/// Receives every new state.
pub type ChangeHandler = Rc<dyn Fn(&HomeState)>;

/// Turns text into a QR matrix.
pub type QrEncoder = Rc<dyn Fn(&str) -> Option<QrMatrix>>;

/// The hub view model: holds what the window shows and performs its actions through the backend.
pub struct HomeModel {
    me: Weak<HomeModel>,
    backend: Rc<dyn HomeBackend>,
    scheduler: Rc<dyn Scheduler>,
    selftest_mode: bool,
    fields: RefCell<Fields>,
    internal: RefCell<Internal>,
    state_sink: RefCell<Option<ChangeHandler>>,
    batch_nesting: Cell<u32>,
    publish_pending: Cell<bool>,
}

macro_rules! field_accessors {
    ($($get:ident, $set:ident : $ty:ty;)*) => {
        $(
            /// Current value.
            pub fn $get(&self) -> $ty {
                self.fields.borrow().$get.clone()
            }
            /// Sets the value and notifies the window when it changed.
            pub fn $set(&self, value: $ty) {
                let changed = {
                    let mut f = self.fields.borrow_mut();
                    if f.$get != value {
                        f.$get = value;
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    self.publish_state();
                }
            }
        )*
    };
}

impl HomeModel {
    /// Creates the model and reads the host state once. UI-test mode follows the process
    /// arguments (`--ui-smoke` / `--ui-fuzz`).
    pub fn new(backend: Rc<dyn HomeBackend>, scheduler: Rc<dyn Scheduler>) -> Rc<HomeModel> {
        let args: Vec<String> = std::env::args().collect();
        Self::with_test_mode(backend, scheduler, crate::selftest::is_enabled(&args))
    }

    /// Creates the model with an explicit UI-test mode.
    pub fn with_test_mode(
        backend: Rc<dyn HomeBackend>,
        scheduler: Rc<dyn Scheduler>,
        selftest_mode: bool,
    ) -> Rc<HomeModel> {
        let share_mode = if backend.stored_share_mode().as_deref() == Some("direct") {
            ShareMode::Gate
        } else {
            ShareMode::Tailnet
        };
        let model = Rc::new_cyclic(|me| HomeModel {
            me: me.clone(),
            backend,
            scheduler,
            selftest_mode,
            fields: RefCell::new(Fields {
                mac_name: String::new(),
                tailnet_link: None,
                tailnet_problem: None,
                screen_problem: None,
                can_capture: false,
                accessibility: false,
                starts_at_login: false,
                unlock_helper: false,
                connections: 0,
                machines: Vec::new(),
                opening_ids: Vec::new(),
                waking_ids: Vec::new(),
                wake_notes: HashMap::new(),
                copied_machine: None,
                brief_copied: None,
                discovering: false,
                scan_problem: None,
                copied: false,
                gate_on: false,
                gate_port: GATE_DEFAULT_PORT,
                gate_token: String::new(),
                gate_addresses: Vec::new(),
                gate_choice: String::new(),
                gate_problem: None,
                gate_copied: false,
                share_mode,
            }),
            internal: RefCell::new(Internal::default()),
            state_sink: RefCell::new(None),
            batch_nesting: Cell::new(0),
            publish_pending: Cell::new(false),
        });
        model.reload_host();
        model
    }

    /// The host interface.
    pub fn backend(&self) -> &Rc<dyn HomeBackend> {
        &self.backend
    }

    /// True when the process runs the UI test harness.
    pub fn selftest_mode(&self) -> bool {
        self.selftest_mode
    }

    /// Sets the handler called with a new state after every change.
    pub fn set_state_sink(&self, handler: Option<ChangeHandler>) {
        *self.state_sink.borrow_mut() = handler;
    }

    field_accessors! {
        mac_name, set_mac_name: String;
        tailnet_link, set_tailnet_link: Option<String>;
        tailnet_problem, set_tailnet_problem: Option<String>;
        screen_problem, set_screen_problem: Option<String>;
        can_capture, set_can_capture: bool;
        accessibility, set_accessibility: bool;
        starts_at_login, store_starts_at_login: bool;
        unlock_helper, store_unlock_helper: bool;
        connections, set_connections: usize;
        machines, set_machines: Vec<Machine>;
        opening_ids, set_opening_ids: Vec<String>;
        waking_ids, set_waking_ids: Vec<String>;
        wake_notes, set_wake_notes: HashMap<String, WakeNote>;
        copied_machine, set_copied_machine: Option<String>;
        brief_copied, set_brief_copied: Option<BriefTopic>;
        discovering, set_discovering: bool;
        scan_problem, set_scan_problem: Option<String>;
        copied, set_copied: bool;
        gate_on, store_gate_on: bool;
        gate_port, store_gate_port: u16;
        gate_token, set_gate_token: String;
        gate_addresses, set_gate_addresses: Vec<GateAddress>;
        gate_choice, set_gate_choice: String;
        gate_problem, set_gate_problem: Option<String>;
        gate_copied, set_gate_copied: bool;
    }

    /// Shown share card.
    pub fn share_mode(&self) -> ShareMode {
        self.fields.borrow().share_mode
    }

    /// Selects the share card; persisted unless the UI test harness runs.
    pub fn set_share_mode(&self, tab: ShareMode) {
        let old = {
            let mut f = self.fields.borrow_mut();
            std::mem::replace(&mut f.share_mode, tab)
        };
        if !self.selftest_mode {
            self.backend.store_share_mode(if tab == ShareMode::Gate {
                "direct"
            } else {
                "tailscale"
            });
        }
        if tab != old {
            self.publish_state();
        }
    }

    /// Direct share URL for the selected (or first) interface.
    pub fn gate_link(&self) -> Option<String> {
        let f = self.fields.borrow();
        choose_gate_link(
            f.gate_on,
            &f.gate_token,
            &f.gate_addresses,
            &f.gate_choice,
            f.gate_port,
        )
    }

    /// Snapshot of everything the window renders.
    pub fn current_state(&self) -> HomeState {
        let f = self.fields.borrow().clone();
        let incoming: HashSet<String> = f
            .machines
            .iter()
            .filter(|p| self.backend.is_controller(&p.id))
            .map(|p| p.id.clone())
            .collect();
        HomeState {
            language_tag: UiLanguage::shared().active_code(),
            mac_name: f.mac_name,
            tailnet_link: f.tailnet_link,
            tailnet_problem: f.tailnet_problem,
            screen_problem: f.screen_problem,
            can_capture: f.can_capture,
            accessibility: f.accessibility,
            starts_at_login: f.starts_at_login,
            unlock_helper: f.unlock_helper,
            connections: f.connections,
            machines: f.machines,
            controller_ids: incoming,
            opening_ids: f.opening_ids,
            waking_ids: f.waking_ids,
            wake_notes: f.wake_notes,
            copied_machine: f.copied_machine,
            discovering: f.discovering,
            scan_problem: f.scan_problem,
            copied: f.copied,
            gate_on: f.gate_on,
            gate_port: f.gate_port,
            gate_token: f.gate_token,
            gate_addresses: f.gate_addresses,
            gate_choice: f.gate_choice,
            gate_problem: f.gate_problem,
            gate_copied: f.gate_copied,
            share_mode: f.share_mode,
            brief_copied: f.brief_copied,
        }
    }

    /// Sends the current state to the window, or defers it until the running batch ends.
    pub fn publish_state(&self) {
        if self.batch_nesting.get() > 0 {
            self.publish_pending.set(true);
            return;
        }
        self.emit();
    }

    fn emit(&self) {
        let handler = self.state_sink.borrow().clone();
        if let Some(handler) = handler {
            let state = self.current_state();
            handler(&state);
        }
    }

    /// Runs `updates` and sends at most one change notification at the end.
    pub fn batch_update(&self, updates: impl FnOnce()) {
        self.batch_nesting.set(self.batch_nesting.get() + 1);
        updates();
        self.batch_nesting.set(self.batch_nesting.get() - 1);
        if self.batch_nesting.get() == 0 && self.publish_pending.get() {
            self.publish_pending.set(false);
            self.emit();
        }
    }

    /// Re-reads the host state.
    pub fn reload_host(&self) {
        let snap = self.backend.snapshot();
        self.batch_update(|| {
            let mac_name = if snap.mac_name.is_empty() {
                "Mac".to_string()
            } else {
                snap.mac_name.clone()
            };
            self.set_mac_name(mac_name);
            self.set_tailnet_link(snap.tailnet_link.clone());
            self.set_tailnet_problem(snap.tailnet_problem.clone());
            self.set_screen_problem(snap.screen_problem.clone());
            self.set_can_capture(snap.can_capture);
            self.set_accessibility(snap.accessibility);
            self.store_starts_at_login(snap.starts_at_login);
            self.store_unlock_helper(snap.unlock_helper);
            self.set_connections(snap.connections);
            let in_flight = self.internal.borrow().gate_busy;
            if !in_flight {
                self.store_gate_on(snap.gate_settings.enabled);
            }
            self.store_gate_port(snap.gate_settings.port);
            self.set_gate_token(snap.gate_settings.token.clone());
            self.set_gate_problem(snap.gate_problem.clone());
            let ifaces = snap.gate_addresses.clone();
            self.set_gate_addresses(ifaces.clone());
            let selected = self.gate_choice();
            if !ifaces.iter().any(|i| i.address == selected) {
                self.set_gate_choice(
                    ifaces
                        .first()
                        .map(|i| i.address.clone())
                        .unwrap_or_default(),
                );
            }
        });
    }

    /// Re-discovers peers. `background` refreshes skip some work and keep a failed state quiet.
    pub fn rescan_machines(&self, skip_sync: bool, background: bool) {
        if background && !self.backend.has_tailnet_access() && self.gate_on() {
            return;
        }
        let scan_epoch = {
            let mut i = self.internal.borrow_mut();
            if i.scan_running {
                return;
            }
            i.scan_running = true;
            i.viewing_clock
        };
        let quiet_retry = background && self.scan_problem().is_some() && self.machines().is_empty();
        if !quiet_retry {
            self.batch_update(|| {
                self.set_discovering(true);
                self.set_scan_problem(None);
            });
        }
        let me = self.me.clone();
        let after_sync = move || {
            if let Some(this) = me.upgrade() {
                this.scan_after_sync(scan_epoch);
            }
        };
        if !skip_sync {
            self.backend.sync_tailnet(Box::new(move |()| after_sync()));
        } else {
            after_sync();
        }
    }

    fn finish_refresh(&self) {
        self.internal.borrow_mut().scan_running = false;
        self.set_discovering(false);
    }

    fn scan_after_sync(&self, scan_epoch: u64) {
        if !self.backend.has_tailnet_access() {
            let err = self.backend.tailnet_problem();
            self.batch_update(|| {
                self.set_machines(Vec::new());
                self.set_scan_problem(err);
            });
            self.backend.machines_changed(&[]);
            self.finish_refresh();
            return;
        }
        let early_results: Option<Box<dyn Fn(Vec<Machine>)>> = if self.machines().is_empty() {
            let me = self.me.clone();
            Some(Box::new(move |partial: Vec<Machine>| {
                let Some(this) = me.upgrade() else { return };
                if !this.internal.borrow().scan_running || partial.len() <= this.machines().len() {
                    return;
                }
                let merged = this.apply_viewing_marks(partial, scan_epoch);
                this.batch_update(|| {
                    this.set_scan_problem(None);
                    this.set_machines(merged.clone());
                });
                this.backend.machines_changed(&merged);
            }))
        } else {
            None
        };
        let me = self.me.clone();
        self.backend.scan_machines(
            early_results,
            Box::new(move |result| {
                let Some(this) = me.upgrade() else { return };
                match result {
                    Ok(found) => {
                        let merged = this.apply_viewing_marks(found, scan_epoch);
                        this.batch_update(|| {
                            this.set_scan_problem(None);
                            this.set_machines(merged.clone());
                        });
                        this.backend.machines_changed(&merged);
                    }
                    Err(e) => this.set_scan_problem(Some(e)),
                }
                this.finish_refresh();
            }),
        );
    }

    fn apply_viewing_marks(&self, found: Vec<Machine>, scan_epoch: u64) -> Vec<Machine> {
        let i = self.internal.borrow();
        apply_viewing_marks(found, scan_epoch, i.viewing_clock, &i.viewing_marks)
    }

    /// Copies the Tailscale URL and shows "Copied" for 1.6 s.
    pub fn copy_tailnet_link(&self) {
        let Some(url) = self.tailnet_link() else {
            return;
        };
        self.backend.copy_to_clipboard(&url);
        self.set_copied(true);
        let gen = {
            let mut i = self.internal.borrow_mut();
            let g = i.bump();
            i.copy_gen = g;
            g
        };
        let me = self.me.clone();
        self.scheduler.after(
            Duration::from_millis(1600),
            Box::new(move || {
                let Some(this) = me.upgrade() else { return };
                if this.internal.borrow().copy_gen != gen {
                    return;
                }
                this.set_copied(false);
            }),
        );
    }

    /// Turns the direct network on or off; repeated toggles while a change runs are coalesced.
    pub fn switch_gate(&self, enabled: bool) {
        self.store_gate_on(enabled);
        {
            let mut i = self.internal.borrow_mut();
            i.gate_wanted = Some(enabled);
            if i.gate_busy {
                return;
            }
            i.gate_busy = true;
        }
        self.drain_gate_switch();
    }

    fn drain_gate_switch(&self) {
        let target = self.internal.borrow_mut().gate_wanted.take();
        let Some(target) = target else {
            self.internal.borrow_mut().gate_busy = false;
            self.reload_host();
            return;
        };
        let me = self.me.clone();
        self.backend.change_gate(
            GateChange::Switch(target),
            Box::new(move |result| {
                let Some(this) = me.upgrade() else { return };
                match result {
                    Ok(()) => {
                        let snap = this.backend.snapshot();
                        this.batch_update(|| {
                            this.store_gate_port(snap.gate_settings.port);
                            this.set_gate_token(snap.gate_settings.token.clone());
                            this.set_gate_problem(snap.gate_problem.clone());
                        });
                    }
                    Err(e) => {
                        eprintln!("{} Direct Network: {}", polter_brand::APP_NAME, e);
                        this.set_gate_problem(Some(e));
                    }
                }
                this.drain_gate_switch();
            }),
        );
    }

    /// Rotates the direct network token.
    pub fn renew_gate_token(&self) {
        let me = self.me.clone();
        self.backend.change_gate(
            GateChange::RenewToken,
            Box::new(move |result| {
                let Some(this) = me.upgrade() else { return };
                if let Err(e) = result {
                    eprintln!("{} Direct Network: {}", polter_brand::APP_NAME, e);
                }
                this.reload_host();
            }),
        );
    }

    /// Moves the direct network to `port`; `done` gets an error message or `None`.
    pub fn move_gate(&self, port: u16, done: Done<Option<String>>) {
        let me = self.me.clone();
        self.backend.change_gate(
            GateChange::Port(port),
            Box::new(move |result| {
                if let Some(this) = me.upgrade() {
                    this.reload_host();
                }
                done(result.err());
            }),
        );
    }

    /// Copies the direct share URL and shows "Copied" for 1.6 s.
    pub fn copy_gate_link(&self) {
        let Some(url) = self.gate_link() else {
            return;
        };
        self.backend.copy_to_clipboard(&url);
        self.set_gate_copied(true);
        let gen = {
            let mut i = self.internal.borrow_mut();
            let g = i.bump();
            i.gate_copy_gen = g;
            g
        };
        let me = self.me.clone();
        self.scheduler.after(
            Duration::from_millis(1600),
            Box::new(move || {
                let Some(this) = me.upgrade() else { return };
                if this.internal.borrow().gate_copy_gen != gen {
                    return;
                }
                this.set_gate_copied(false);
            }),
        );
    }

    /// Copies a peer's viewer URL and shows "Copied" on its row for 1.5 s.
    pub fn copy_machine_link(&self, machine: &Machine) {
        let Some(url) = &machine.url else { return };
        self.backend.copy_to_clipboard(url);
        self.set_copied_machine(Some(machine.id.clone()));
        let gen = {
            let mut i = self.internal.borrow_mut();
            let g = i.bump();
            i.machine_copy_gen = g;
            g
        };
        let me = self.me.clone();
        self.scheduler.after(
            Duration::from_millis(1500),
            Box::new(move || {
                let Some(this) = me.upgrade() else { return };
                if this.internal.borrow().machine_copy_gen != gen {
                    return;
                }
                this.set_copied_machine(None);
            }),
        );
    }

    /// Copies an AI troubleshooting prompt for `target` and shows "Copied" for 2 s.
    pub fn copy_brief(&self, target: BriefTopic) {
        let f = self.fields.borrow().clone();
        match target {
            BriefTopic::Tailnet => {
                let Some(err) = &f.tailnet_problem else {
                    return;
                };
                let status = format!(
                    "tailscaleURL={}, directEnabled={}, directPort={}",
                    f.tailnet_link.as_deref().unwrap_or("none"),
                    f.gate_on,
                    f.gate_port
                );
                self.backend.put_brief_on_clipboard(
                    "Setting up Tailscale on this Mac",
                    err,
                    &status,
                );
            }
            BriefTopic::Gate => {
                let Some(err) = &f.gate_problem else { return };
                let status = format!(
                    "enabled={}, port={}, interfaces={}",
                    f.gate_on,
                    f.gate_port,
                    f.gate_addresses.len()
                );
                let context = format!("Direct Network (port {})", f.gate_port);
                self.backend.put_brief_on_clipboard(&context, err, &status);
            }
            BriefTopic::Scan => {
                let Some(err) = &f.scan_problem else {
                    return;
                };
                let status = format!(
                    "tailscaleURL={}, directEnabled={}",
                    f.tailnet_link.as_deref().unwrap_or("none"),
                    f.gate_on
                );
                self.backend.put_brief_on_clipboard(
                    "Finding other Macs on Tailscale",
                    err,
                    &status,
                );
            }
        }
        self.set_brief_copied(Some(target));
        let gen = {
            let mut i = self.internal.borrow_mut();
            let g = i.bump();
            i.ai_copy_gen = g;
            g
        };
        let me = self.me.clone();
        self.scheduler.after(
            Duration::from_secs(2),
            Box::new(move || {
                let Some(this) = me.upgrade() else { return };
                if this.internal.borrow().ai_copy_gen != gen {
                    return;
                }
                if this.brief_copied() == Some(target) {
                    this.set_brief_copied(None);
                }
            }),
        );
    }

    /// Requests a permission ("screen" or "control") and re-reads the state.
    pub fn ask_grant(&self, kind: &str) {
        self.backend.ask_grant(kind);
        self.reload_host();
    }

    /// Registers or unregisters the login item, then re-reads the state.
    pub fn set_starts_at_login(&self, enabled: bool) {
        let me = self.me.clone();
        self.backend.set_starts_at_login(
            enabled,
            Box::new(move |result| {
                if let Err(e) = result {
                    eprintln!("{} login item: {}", polter_brand::APP_NAME, e);
                }
                if let Some(this) = me.upgrade() {
                    this.reload_host();
                }
            }),
        );
    }

    /// Enables or disables the Lock Screen input helper, then re-reads the state.
    pub fn set_unlock_helper(&self, enabled: bool) {
        let me = self.me.clone();
        self.backend.set_unlock_helper(
            enabled,
            Box::new(move |result| {
                if let Err(e) = result {
                    eprintln!("{} daemon: {}", polter_brand::APP_NAME, e);
                }
                if let Some(this) = me.upgrade() {
                    this.reload_host();
                }
            }),
        );
    }

    /// Records that this Mac is (or is no longer) viewing peer `id`.
    pub fn mark_viewing(&self, id: &str, viewing: bool) {
        {
            let mut i = self.internal.borrow_mut();
            i.viewing_clock = i.viewing_clock.wrapping_add(1);
            let epoch = i.viewing_clock;
            i.viewing_marks.insert(id.to_string(), (viewing, epoch));
        }
        let mut machines = self.machines();
        let Some(idx) = machines.iter().position(|p| p.id == id) else {
            return;
        };
        if machines[idx].viewing == viewing {
            return;
        }
        machines[idx].viewing = viewing;
        self.set_machines(machines);
        let machines = self.machines();
        self.backend.machines_changed(&machines);
    }

    /// Re-checks every peer this Mac is viewing.
    pub fn recheck_viewing(&self) {
        let targets: Vec<(String, String)> = self
            .machines()
            .into_iter()
            .filter(|p| p.available && p.viewing)
            .filter_map(|p| p.url.map(|u| (p.id, u)))
            .collect();
        for (id, url) in targets {
            let me = self.me.clone();
            self.backend.ask_viewing(
                &url,
                Box::new(move |viewing| {
                    let Some(this) = me.upgrade() else { return };
                    let Some(viewing) = viewing else { return };
                    if !this.opening_ids().contains(&id) {
                        this.mark_viewing(&id, viewing);
                    }
                }),
            );
        }
    }

    /// True when peer `machine_id` is controlling this Mac.
    pub fn controls_this_mac(&self, machine_id: &str) -> bool {
        self.backend.is_controller(machine_id)
    }

    /// Opens the viewer of `peer` unless it is already being opened.
    pub fn connect(&self, machine: &Machine) {
        if self.opening_ids().contains(&machine.id) {
            return;
        }
        self.backend.open_machine(machine);
    }

    /// Sends Wake-on-LAN for an offline peer and shows the result on its row.
    pub fn wake(&self, machine: &Machine) {
        if machine.available || machine.lan.is_empty() || self.waking_ids().contains(&machine.id) {
            return;
        }
        let machine_id = machine.id.clone();
        let machines_now = self.machines();
        let this_mac_name = self.mac_name();
        let mut waking = self.waking_ids();
        waking.push(machine_id.clone());
        self.set_waking_ids(waking);
        self.clear_wake_note(&machine_id);
        {
            let mut i = self.internal.borrow_mut();
            let g = i.bump();
            i.wake_note_gen.insert(machine_id.clone(), g);
        }
        let me = self.me.clone();
        self.backend.wake_machine(
            &machine.lan,
            &machines_now,
            &this_mac_name,
            Box::new(move |result| {
                let Some(this) = me.upgrade() else { return };
                let gen = {
                    let mut i = this.internal.borrow_mut();
                    let g = i.bump();
                    i.wake_note_gen.insert(machine_id.clone(), g);
                    g
                };
                let (delay, refresh_after) = match result {
                    Ok(via) => {
                        let msg =
                            UiLanguage::shared().t_args("devices.wakeSentVia", &[("host", &via)]);
                        this.put_wake_note(
                            &machine_id,
                            WakeNote {
                                message: msg,
                                is_failure: false,
                                detail: None,
                            },
                        );
                        (Duration::from_secs(4), true)
                    }
                    Err(raw) => {
                        let no_relay = format!("no online {} peer", polter_brand::APP_NAME);
                        let key = if raw.contains(&no_relay) || raw.contains("Not on ") {
                            "devices.wakeNoRelay"
                        } else {
                            "devices.wakeFailed"
                        };
                        let msg = UiLanguage::shared().t(key);
                        let detail = if raw.is_empty() { None } else { Some(raw) };
                        this.put_wake_note(
                            &machine_id,
                            WakeNote {
                                message: msg,
                                is_failure: true,
                                detail,
                            },
                        );
                        (Duration::from_secs(5), false)
                    }
                };
                let me2 = this.me.clone();
                let id2 = machine_id.clone();
                this.scheduler.after(
                    delay,
                    Box::new(move || {
                        let Some(this) = me2.upgrade() else { return };
                        if this.internal.borrow().wake_note_gen.get(&id2) != Some(&gen) {
                            return;
                        }
                        this.clear_wake_note(&id2);
                        if refresh_after {
                            this.rescan_machines(false, true);
                        }
                    }),
                );
                let mut waking = this.waking_ids();
                waking.retain(|w| *w != machine_id);
                this.set_waking_ids(waking);
            }),
        );
    }

    fn put_wake_note(&self, id: &str, feedback: WakeNote) {
        let mut map = self.wake_notes();
        map.insert(id.to_string(), feedback);
        self.set_wake_notes(map);
    }

    fn clear_wake_note(&self, id: &str) {
        let mut map = self.wake_notes();
        map.remove(id);
        self.set_wake_notes(map);
    }
}

/// Applies viewing changes recorded after `scan_epoch` to freshly discovered peers.
pub fn apply_viewing_marks(
    found: Vec<Machine>,
    scan_epoch: u64,
    viewing_clock: u64,
    updates: &HashMap<String, (bool, u64)>,
) -> Vec<Machine> {
    if viewing_clock <= scan_epoch {
        return found;
    }
    found
        .into_iter()
        .map(|mut p| {
            if let Some(&(viewing, epoch)) = updates.get(&p.id) {
                if epoch > scan_epoch && viewing != p.viewing {
                    p.viewing = viewing;
                }
            }
            p
        })
        .collect()
}
