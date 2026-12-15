//! Data the window shows, the host interface it talks to, and the hub view model.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::time::{Duration, SystemTime};

use crate::language::AppLanguage;

/// Default port of the direct (LAN / VPN) network listener.
pub const DEFAULT_DIRECT_PORT: u16 = 7444;
/// Loopback port of the local HTTP server; the direct port may not use it.
pub const LOCAL_PORT: u16 = 17581;
/// Tailscale Serve port; the direct port may not use it.
pub const REMOTE_PORT: u16 = polter_brand::DEFAULT_PORT;

/// Error text the host reports while Tailscale reconnects.
pub const TAILSCALE_RECONNECTING_ERROR: &str = "Tailscale is reconnecting...";

/// A LAN interface of a peer, used to send Wake-on-LAN packets.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LanInterface {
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
pub struct DesktopPeer {
    /// Tailscale node id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Online and running the app.
    pub available: bool,
    /// Round-trip latency in milliseconds.
    pub latency_ms: Option<i64>,
    /// "direct", "relay:<region>" or absent.
    pub network_path: Option<String>,
    /// This Mac is currently viewing that peer.
    pub viewing: bool,
    /// "desktop" or "laptop".
    pub device_type: Option<String>,
    /// Viewer URL of the peer.
    pub url: Option<String>,
    /// LAN interfaces usable for Wake-on-LAN.
    pub lan: Vec<LanInterface>,
    /// Last time the peer was seen online.
    pub last_seen: Option<SystemTime>,
}

impl DesktopPeer {
    /// True when the peer reported at least one LAN interface.
    pub fn can_wake(&self) -> bool {
        !self.lan.is_empty()
    }
}

/// An IPv4 interface that the direct network listens on.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DirectNetworkInterface {
    /// Interface name.
    pub name: String,
    /// IPv4 address.
    pub address: String,
    /// Label shown in the picker ("Wi-Fi · 192.168.1.10").
    pub label: String,
}

/// Direct network settings of the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectConfig {
    /// Listener enabled.
    pub enabled: bool,
    /// Listener port.
    pub port: u16,
    /// Access token.
    pub token: String,
}

impl Default for DirectConfig {
    fn default() -> Self {
        DirectConfig {
            enabled: false,
            port: DEFAULT_DIRECT_PORT,
            token: String::new(),
        }
    }
}

/// Everything the view model reads from the host in one refresh.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HostSnapshot {
    /// Localized computer name.
    pub device_name: String,
    /// Tailscale share URL, set when the tailnet is reachable.
    pub remote_url: Option<String>,
    /// Tailscale setup error.
    pub network_error: Option<String>,
    /// Virtual display error.
    pub display_error: Option<String>,
    /// Screen Recording permission granted.
    pub screen_recording: bool,
    /// Accessibility permission granted.
    pub accessibility: bool,
    /// Login item enabled.
    pub launch_at_login: bool,
    /// Lock Screen input helper enabled.
    pub lock_screen_access: bool,
    /// Active viewer sessions.
    pub connections: usize,
    /// Direct network settings.
    pub direct_config: DirectConfig,
    /// Direct network error.
    pub direct_error: Option<String>,
    /// Active IPv4 interfaces.
    pub direct_interfaces: Vec<DirectNetworkInterface>,
}

/// A change to the direct network settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectChange {
    /// Enable or disable the listener.
    Enabled(bool),
    /// Generate a new access token.
    RotateToken,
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
pub trait HubBackend {
    /// Current host state.
    fn snapshot(&self) -> HostSnapshot;
    /// True when the tailnet is reachable (the host has Tailscale access).
    fn has_tailnet_access(&self) -> bool;
    /// Current Tailscale setup error.
    fn network_error(&self) -> Option<String>;
    /// True when the peer `peer_id` is controlling this Mac.
    fn is_controlled_by(&self, peer_id: &str) -> bool;
    /// "desktop" or "laptop".
    fn local_device_type(&self) -> String;
    /// Stored share tab ("tailscale" or "direct").
    fn stored_share_tab(&self) -> Option<String>;
    /// Persists the share tab.
    fn store_share_tab(&self, tab: &str);
    /// Re-checks the Tailscale connection.
    fn sync_tailnet(&self, done: Done<()>);
    /// Discovers peers; `on_partial` may report early results before `done`.
    fn discover_peers(
        &self,
        on_partial: Option<Box<dyn Fn(Vec<DesktopPeer>)>>,
        done: Done<Result<Vec<DesktopPeer>, String>>,
    );
    /// The peer list changed (the status menu shows it).
    fn peers_updated(&self, peers: &[DesktopPeer]);
    /// Opens the viewer of `peer`.
    fn open_peer(&self, peer: &DesktopPeer);
    /// Asks the peer at `url` whether this Mac is viewing it.
    fn probe_viewing(&self, url: &str, done: Done<Option<bool>>);
    /// Sends Wake-on-LAN through an online peer; `Ok` carries the relay host name.
    fn wake_peer(
        &self,
        lan: &[LanInterface],
        online_peers: &[DesktopPeer],
        local_device_name: &str,
        done: Done<Result<String, String>>,
    );
    /// Applies a direct network change.
    fn update_direct(&self, change: DirectChange, done: Done<Result<(), String>>);
    /// Requests a permission ("screen" or "control") or opens its settings pane.
    fn request_permission(&self, kind: &str);
    /// Registers or unregisters the login item.
    fn set_launch_at_login(&self, enabled: bool, done: Done<Result<(), String>>);
    /// Enables or disables the Lock Screen input helper.
    fn set_lock_screen_access(&self, enabled: bool, done: Done<Result<(), String>>);
    /// Puts `text` on the general pasteboard.
    fn copy_to_clipboard(&self, text: &str);
    /// Puts a troubleshooting prompt for an AI assistant on the pasteboard.
    fn copy_troubleshooting_prompt(&self, context: &str, error: &str, status: &str);
    /// Opens the troubleshooting documentation for the resolved language code.
    fn open_troubleshooting(&self, language_code: &str);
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
pub fn is_simple_tailscale_prerequisite(error: &str) -> bool {
    error.contains("login.tailscale.com/admin/dns")
        || error == "Connect Tailscale to continue."
        || error == "Connect to Tailscale."
        || error == TAILSCALE_RECONNECTING_ERROR
}

/// Direct network share URL.
pub fn direct_share_url(ip: &str, port: u16, token: &str) -> String {
    format!("http://{ip}:{port}/?token={token}")
}

fn pick_direct_share_url(
    enabled: bool,
    token: &str,
    interfaces: &[DirectNetworkInterface],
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
    Some(direct_share_url(&ip, port, token))
}

/// Which share card is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareTab {
    /// Tailscale URL card.
    Tailscale,
    /// Direct network card.
    Direct,
}

/// Which "Copy for AI" button shows "Copied".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiCopyTarget {
    /// Tailscale share card.
    Tailscale,
    /// Direct share card.
    Direct,
    /// Devices section.
    Discovery,
}

/// Transient status shown on an offline peer after a wake attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeFeedback {
    /// Short message.
    pub message: String,
    /// Shown in orange instead of green.
    pub is_error: bool,
    /// Tooltip detail.
    pub detail: Option<String>,
}

/// Immutable snapshot the window renders.
#[derive(Debug, Clone, PartialEq)]
pub struct HubState {
    /// Resolved language code.
    pub language_code: String,
    /// Computer name.
    pub device_name: String,
    /// Tailscale share URL.
    pub remote_url: Option<String>,
    /// Tailscale error.
    pub network_error: Option<String>,
    /// Virtual display error.
    pub display_error: Option<String>,
    /// Screen Recording granted.
    pub screen_recording: bool,
    /// Accessibility granted.
    pub accessibility: bool,
    /// Login item enabled.
    pub launch_at_login: bool,
    /// Lock Screen input helper enabled.
    pub lock_screen_access: bool,
    /// Active viewer sessions.
    pub connections: usize,
    /// Peers.
    pub peers: Vec<DesktopPeer>,
    /// Peers controlling this Mac.
    pub incoming_peer_ids: HashSet<String>,
    /// Peers being opened.
    pub connecting_peer_ids: Vec<String>,
    /// Peers being woken.
    pub waking_peer_ids: Vec<String>,
    /// Wake feedback per peer.
    pub peer_wake_feedback: HashMap<String, WakeFeedback>,
    /// Peer whose URL was just copied.
    pub copied_peer_id: Option<String>,
    /// Discovery running.
    pub discovering: bool,
    /// Discovery error.
    pub discovery_error: Option<String>,
    /// Tailscale URL just copied.
    pub copied: bool,
    /// Direct network enabled.
    pub direct_enabled: bool,
    /// Direct network port.
    pub direct_port: u16,
    /// Direct network token.
    pub direct_token: String,
    /// Direct network interfaces.
    pub direct_interfaces: Vec<DirectNetworkInterface>,
    /// Selected interface address.
    pub selected_direct_address: String,
    /// Direct network error.
    pub direct_error: Option<String>,
    /// Direct URL just copied.
    pub direct_copied: bool,
    /// Shown share card.
    pub share_tab: ShareTab,
    /// AI prompt just copied for this target.
    pub ai_copied_target: Option<AiCopyTarget>,
}

impl HubState {
    /// Direct share URL for the selected (or first) interface.
    pub fn direct_share_url(&self) -> Option<String> {
        pick_direct_share_url(
            self.direct_enabled,
            &self.direct_token,
            &self.direct_interfaces,
            &self.selected_direct_address,
            self.direct_port,
        )
    }
}

#[derive(Debug, Clone)]
struct Fields {
    device_name: String,
    remote_url: Option<String>,
    network_error: Option<String>,
    display_error: Option<String>,
    screen_recording: bool,
    accessibility: bool,
    launch_at_login: bool,
    lock_screen_access: bool,
    connections: usize,
    peers: Vec<DesktopPeer>,
    connecting_peer_ids: Vec<String>,
    waking_peer_ids: Vec<String>,
    peer_wake_feedback: HashMap<String, WakeFeedback>,
    copied_peer_id: Option<String>,
    ai_copied_target: Option<AiCopyTarget>,
    discovering: bool,
    discovery_error: Option<String>,
    copied: bool,
    direct_enabled: bool,
    direct_port: u16,
    direct_token: String,
    direct_interfaces: Vec<DirectNetworkInterface>,
    selected_direct_address: String,
    direct_error: Option<String>,
    direct_copied: bool,
    share_tab: ShareTab,
}

#[derive(Default)]
struct Internal {
    direct_in_flight: bool,
    desired_direct_enabled: Option<bool>,
    copy_gen: u64,
    direct_copy_gen: u64,
    peer_copy_gen: u64,
    ai_copy_gen: u64,
    wake_feedback_gen: HashMap<String, u64>,
    viewing_epoch: u64,
    peer_viewing_updates: HashMap<String, (bool, u64)>,
    refresh_in_flight: bool,
    next_gen: u64,
}

impl Internal {
    fn bump(&mut self) -> u64 {
        self.next_gen += 1;
        self.next_gen
    }
}

/// Receives every new state.
pub type ChangeHandler = Rc<dyn Fn(&HubState)>;

/// Turns text into a QR matrix.
pub type QrEncoder = Rc<dyn Fn(&str) -> Option<QrMatrix>>;

/// The hub view model: holds what the window shows and performs its actions through the backend.
pub struct HubViewModel {
    me: Weak<HubViewModel>,
    backend: Rc<dyn HubBackend>,
    scheduler: Rc<dyn Scheduler>,
    ui_test_mode: bool,
    fields: RefCell<Fields>,
    internal: RefCell<Internal>,
    on_change: RefCell<Option<ChangeHandler>>,
    batch_depth: Cell<u32>,
    pending_change: Cell<bool>,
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
                    self.notify_change();
                }
            }
        )*
    };
}

impl HubViewModel {
    /// Creates the model and reads the host state once. UI-test mode follows the process
    /// arguments (`--ui-smoke` / `--ui-fuzz`).
    pub fn new(backend: Rc<dyn HubBackend>, scheduler: Rc<dyn Scheduler>) -> Rc<HubViewModel> {
        let args: Vec<String> = std::env::args().collect();
        Self::with_test_mode(
            backend,
            scheduler,
            crate::ui_test_harness::is_enabled(&args),
        )
    }

    /// Creates the model with an explicit UI-test mode.
    pub fn with_test_mode(
        backend: Rc<dyn HubBackend>,
        scheduler: Rc<dyn Scheduler>,
        ui_test_mode: bool,
    ) -> Rc<HubViewModel> {
        let share_tab = if backend.stored_share_tab().as_deref() == Some("direct") {
            ShareTab::Direct
        } else {
            ShareTab::Tailscale
        };
        let model = Rc::new_cyclic(|me| HubViewModel {
            me: me.clone(),
            backend,
            scheduler,
            ui_test_mode,
            fields: RefCell::new(Fields {
                device_name: String::new(),
                remote_url: None,
                network_error: None,
                display_error: None,
                screen_recording: false,
                accessibility: false,
                launch_at_login: false,
                lock_screen_access: false,
                connections: 0,
                peers: Vec::new(),
                connecting_peer_ids: Vec::new(),
                waking_peer_ids: Vec::new(),
                peer_wake_feedback: HashMap::new(),
                copied_peer_id: None,
                ai_copied_target: None,
                discovering: false,
                discovery_error: None,
                copied: false,
                direct_enabled: false,
                direct_port: DEFAULT_DIRECT_PORT,
                direct_token: String::new(),
                direct_interfaces: Vec::new(),
                selected_direct_address: String::new(),
                direct_error: None,
                direct_copied: false,
                share_tab,
            }),
            internal: RefCell::new(Internal::default()),
            on_change: RefCell::new(None),
            batch_depth: Cell::new(0),
            pending_change: Cell::new(false),
        });
        model.refresh_local();
        model
    }

    /// The host interface.
    pub fn backend(&self) -> &Rc<dyn HubBackend> {
        &self.backend
    }

    /// True when the process runs the UI test harness.
    pub fn ui_test_mode(&self) -> bool {
        self.ui_test_mode
    }

    /// Sets the handler called with a new state after every change.
    pub fn set_on_change(&self, handler: Option<ChangeHandler>) {
        *self.on_change.borrow_mut() = handler;
    }

    field_accessors! {
        device_name, set_device_name: String;
        remote_url, set_remote_url: Option<String>;
        network_error, set_network_error: Option<String>;
        display_error, set_display_error: Option<String>;
        screen_recording, set_screen_recording: bool;
        accessibility, set_accessibility: bool;
        launch_at_login, set_launch_at_login_value: bool;
        lock_screen_access, set_lock_screen_access_value: bool;
        connections, set_connections: usize;
        peers, set_peers: Vec<DesktopPeer>;
        connecting_peer_ids, set_connecting_peer_ids: Vec<String>;
        waking_peer_ids, set_waking_peer_ids: Vec<String>;
        peer_wake_feedback, set_peer_wake_feedback: HashMap<String, WakeFeedback>;
        copied_peer_id, set_copied_peer_id: Option<String>;
        ai_copied_target, set_ai_copied_target: Option<AiCopyTarget>;
        discovering, set_discovering: bool;
        discovery_error, set_discovery_error: Option<String>;
        copied, set_copied: bool;
        direct_enabled, set_direct_enabled_value: bool;
        direct_port, set_direct_port_value: u16;
        direct_token, set_direct_token: String;
        direct_interfaces, set_direct_interfaces: Vec<DirectNetworkInterface>;
        selected_direct_address, set_selected_direct_address: String;
        direct_error, set_direct_error: Option<String>;
        direct_copied, set_direct_copied: bool;
    }

    /// Shown share card.
    pub fn share_tab(&self) -> ShareTab {
        self.fields.borrow().share_tab
    }

    /// Selects the share card; persisted unless the UI test harness runs.
    pub fn set_share_tab(&self, tab: ShareTab) {
        let old = {
            let mut f = self.fields.borrow_mut();
            std::mem::replace(&mut f.share_tab, tab)
        };
        if !self.ui_test_mode {
            self.backend.store_share_tab(if tab == ShareTab::Direct {
                "direct"
            } else {
                "tailscale"
            });
        }
        if tab != old {
            self.notify_change();
        }
    }

    /// Direct share URL for the selected (or first) interface.
    pub fn direct_share_url(&self) -> Option<String> {
        let f = self.fields.borrow();
        pick_direct_share_url(
            f.direct_enabled,
            &f.direct_token,
            &f.direct_interfaces,
            &f.selected_direct_address,
            f.direct_port,
        )
    }

    /// Snapshot of everything the window renders.
    pub fn make_state(&self) -> HubState {
        let f = self.fields.borrow().clone();
        let incoming: HashSet<String> = f
            .peers
            .iter()
            .filter(|p| self.backend.is_controlled_by(&p.id))
            .map(|p| p.id.clone())
            .collect();
        HubState {
            language_code: AppLanguage::shared().resolved_code(),
            device_name: f.device_name,
            remote_url: f.remote_url,
            network_error: f.network_error,
            display_error: f.display_error,
            screen_recording: f.screen_recording,
            accessibility: f.accessibility,
            launch_at_login: f.launch_at_login,
            lock_screen_access: f.lock_screen_access,
            connections: f.connections,
            peers: f.peers,
            incoming_peer_ids: incoming,
            connecting_peer_ids: f.connecting_peer_ids,
            waking_peer_ids: f.waking_peer_ids,
            peer_wake_feedback: f.peer_wake_feedback,
            copied_peer_id: f.copied_peer_id,
            discovering: f.discovering,
            discovery_error: f.discovery_error,
            copied: f.copied,
            direct_enabled: f.direct_enabled,
            direct_port: f.direct_port,
            direct_token: f.direct_token,
            direct_interfaces: f.direct_interfaces,
            selected_direct_address: f.selected_direct_address,
            direct_error: f.direct_error,
            direct_copied: f.direct_copied,
            share_tab: f.share_tab,
            ai_copied_target: f.ai_copied_target,
        }
    }

    /// Sends the current state to the window, or defers it until the running batch ends.
    pub fn notify_change(&self) {
        if self.batch_depth.get() > 0 {
            self.pending_change.set(true);
            return;
        }
        self.emit();
    }

    fn emit(&self) {
        let handler = self.on_change.borrow().clone();
        if let Some(handler) = handler {
            let state = self.make_state();
            handler(&state);
        }
    }

    /// Runs `updates` and sends at most one change notification at the end.
    pub fn perform_batch(&self, updates: impl FnOnce()) {
        self.batch_depth.set(self.batch_depth.get() + 1);
        updates();
        self.batch_depth.set(self.batch_depth.get() - 1);
        if self.batch_depth.get() == 0 && self.pending_change.get() {
            self.pending_change.set(false);
            self.emit();
        }
    }

    /// Re-reads the host state.
    pub fn refresh_local(&self) {
        let snap = self.backend.snapshot();
        self.perform_batch(|| {
            let device_name = if snap.device_name.is_empty() {
                "Mac".to_string()
            } else {
                snap.device_name.clone()
            };
            self.set_device_name(device_name);
            self.set_remote_url(snap.remote_url.clone());
            self.set_network_error(snap.network_error.clone());
            self.set_display_error(snap.display_error.clone());
            self.set_screen_recording(snap.screen_recording);
            self.set_accessibility(snap.accessibility);
            self.set_launch_at_login_value(snap.launch_at_login);
            self.set_lock_screen_access_value(snap.lock_screen_access);
            self.set_connections(snap.connections);
            let in_flight = self.internal.borrow().direct_in_flight;
            if !in_flight {
                self.set_direct_enabled_value(snap.direct_config.enabled);
            }
            self.set_direct_port_value(snap.direct_config.port);
            self.set_direct_token(snap.direct_config.token.clone());
            self.set_direct_error(snap.direct_error.clone());
            let ifaces = snap.direct_interfaces.clone();
            self.set_direct_interfaces(ifaces.clone());
            let selected = self.selected_direct_address();
            if !ifaces.iter().any(|i| i.address == selected) {
                self.set_selected_direct_address(
                    ifaces
                        .first()
                        .map(|i| i.address.clone())
                        .unwrap_or_default(),
                );
            }
        });
    }

    /// Re-discovers peers. `background` refreshes skip some work and keep a failed state quiet.
    pub fn refresh_peers(&self, skip_sync: bool, background: bool) {
        if background && !self.backend.has_tailnet_access() && self.direct_enabled() {
            return;
        }
        let start_epoch = {
            let mut i = self.internal.borrow_mut();
            if i.refresh_in_flight {
                return;
            }
            i.refresh_in_flight = true;
            i.viewing_epoch
        };
        let silent_retry =
            background && self.discovery_error().is_some() && self.peers().is_empty();
        if !silent_retry {
            self.perform_batch(|| {
                self.set_discovering(true);
                self.set_discovery_error(None);
            });
        }
        let me = self.me.clone();
        let after_sync = move || {
            if let Some(this) = me.upgrade() {
                this.discover_after_sync(start_epoch);
            }
        };
        if !skip_sync {
            self.backend.sync_tailnet(Box::new(move |()| after_sync()));
        } else {
            after_sync();
        }
    }

    fn finish_refresh(&self) {
        self.internal.borrow_mut().refresh_in_flight = false;
        self.set_discovering(false);
    }

    fn discover_after_sync(&self, start_epoch: u64) {
        if !self.backend.has_tailnet_access() {
            let err = self.backend.network_error();
            self.perform_batch(|| {
                self.set_peers(Vec::new());
                self.set_discovery_error(err);
            });
            self.backend.peers_updated(&[]);
            self.finish_refresh();
            return;
        }
        let on_partial: Option<Box<dyn Fn(Vec<DesktopPeer>)>> = if self.peers().is_empty() {
            let me = self.me.clone();
            Some(Box::new(move |partial: Vec<DesktopPeer>| {
                let Some(this) = me.upgrade() else { return };
                if !this.internal.borrow().refresh_in_flight || partial.len() <= this.peers().len()
                {
                    return;
                }
                let merged = this.reconcile_viewing(partial, start_epoch);
                this.perform_batch(|| {
                    this.set_discovery_error(None);
                    this.set_peers(merged.clone());
                });
                this.backend.peers_updated(&merged);
            }))
        } else {
            None
        };
        let me = self.me.clone();
        self.backend.discover_peers(
            on_partial,
            Box::new(move |result| {
                let Some(this) = me.upgrade() else { return };
                match result {
                    Ok(found) => {
                        let merged = this.reconcile_viewing(found, start_epoch);
                        this.perform_batch(|| {
                            this.set_discovery_error(None);
                            this.set_peers(merged.clone());
                        });
                        this.backend.peers_updated(&merged);
                    }
                    Err(e) => this.set_discovery_error(Some(e)),
                }
                this.finish_refresh();
            }),
        );
    }

    fn reconcile_viewing(&self, found: Vec<DesktopPeer>, start_epoch: u64) -> Vec<DesktopPeer> {
        let i = self.internal.borrow();
        reconcile_viewing(found, start_epoch, i.viewing_epoch, &i.peer_viewing_updates)
    }

    /// Copies the Tailscale URL and shows "Copied" for 1.6 s.
    pub fn copy_url(&self) {
        let Some(url) = self.remote_url() else { return };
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
    pub fn set_direct_enabled(&self, enabled: bool) {
        self.set_direct_enabled_value(enabled);
        {
            let mut i = self.internal.borrow_mut();
            i.desired_direct_enabled = Some(enabled);
            if i.direct_in_flight {
                return;
            }
            i.direct_in_flight = true;
        }
        self.run_direct_loop();
    }

    fn run_direct_loop(&self) {
        let target = self.internal.borrow_mut().desired_direct_enabled.take();
        let Some(target) = target else {
            self.internal.borrow_mut().direct_in_flight = false;
            self.refresh_local();
            return;
        };
        let me = self.me.clone();
        self.backend.update_direct(
            DirectChange::Enabled(target),
            Box::new(move |result| {
                let Some(this) = me.upgrade() else { return };
                match result {
                    Ok(()) => {
                        let snap = this.backend.snapshot();
                        this.perform_batch(|| {
                            this.set_direct_port_value(snap.direct_config.port);
                            this.set_direct_token(snap.direct_config.token.clone());
                            this.set_direct_error(snap.direct_error.clone());
                        });
                    }
                    Err(e) => {
                        eprintln!("{} Direct Network: {}", polter_brand::APP_NAME, e);
                        this.set_direct_error(Some(e));
                    }
                }
                this.run_direct_loop();
            }),
        );
    }

    /// Rotates the direct network token.
    pub fn rotate_direct_token(&self) {
        let me = self.me.clone();
        self.backend.update_direct(
            DirectChange::RotateToken,
            Box::new(move |result| {
                let Some(this) = me.upgrade() else { return };
                if let Err(e) = result {
                    eprintln!("{} Direct Network: {}", polter_brand::APP_NAME, e);
                }
                this.refresh_local();
            }),
        );
    }

    /// Moves the direct network to `port`; `done` gets an error message or `None`.
    pub fn set_direct_port(&self, port: u16, done: Done<Option<String>>) {
        let me = self.me.clone();
        self.backend.update_direct(
            DirectChange::Port(port),
            Box::new(move |result| {
                if let Some(this) = me.upgrade() {
                    this.refresh_local();
                }
                done(result.err());
            }),
        );
    }

    /// Copies the direct share URL and shows "Copied" for 1.6 s.
    pub fn copy_direct_url(&self) {
        let Some(url) = self.direct_share_url() else {
            return;
        };
        self.backend.copy_to_clipboard(&url);
        self.set_direct_copied(true);
        let gen = {
            let mut i = self.internal.borrow_mut();
            let g = i.bump();
            i.direct_copy_gen = g;
            g
        };
        let me = self.me.clone();
        self.scheduler.after(
            Duration::from_millis(1600),
            Box::new(move || {
                let Some(this) = me.upgrade() else { return };
                if this.internal.borrow().direct_copy_gen != gen {
                    return;
                }
                this.set_direct_copied(false);
            }),
        );
    }

    /// Copies a peer's viewer URL and shows "Copied" on its row for 1.5 s.
    pub fn copy_peer_url(&self, peer: &DesktopPeer) {
        let Some(url) = &peer.url else { return };
        self.backend.copy_to_clipboard(url);
        self.set_copied_peer_id(Some(peer.id.clone()));
        let gen = {
            let mut i = self.internal.borrow_mut();
            let g = i.bump();
            i.peer_copy_gen = g;
            g
        };
        let me = self.me.clone();
        self.scheduler.after(
            Duration::from_millis(1500),
            Box::new(move || {
                let Some(this) = me.upgrade() else { return };
                if this.internal.borrow().peer_copy_gen != gen {
                    return;
                }
                this.set_copied_peer_id(None);
            }),
        );
    }

    /// Copies an AI troubleshooting prompt for `target` and shows "Copied" for 2 s.
    pub fn copy_troubleshooting_for_ai(&self, target: AiCopyTarget) {
        let f = self.fields.borrow().clone();
        match target {
            AiCopyTarget::Tailscale => {
                let Some(err) = &f.network_error else { return };
                let status = format!(
                    "tailscaleURL={}, directEnabled={}, directPort={}",
                    f.remote_url.as_deref().unwrap_or("none"),
                    f.direct_enabled,
                    f.direct_port
                );
                self.backend
                    .copy_troubleshooting_prompt("Tailscale host setup", err, &status);
            }
            AiCopyTarget::Direct => {
                let Some(err) = &f.direct_error else { return };
                let status = format!(
                    "enabled={}, port={}, interfaces={}",
                    f.direct_enabled,
                    f.direct_port,
                    f.direct_interfaces.len()
                );
                let context = format!("Direct Network (port {})", f.direct_port);
                self.backend
                    .copy_troubleshooting_prompt(&context, err, &status);
            }
            AiCopyTarget::Discovery => {
                let Some(err) = &f.discovery_error else {
                    return;
                };
                let status = format!(
                    "tailscaleURL={}, directEnabled={}",
                    f.remote_url.as_deref().unwrap_or("none"),
                    f.direct_enabled
                );
                self.backend
                    .copy_troubleshooting_prompt("Tailscale peer discovery", err, &status);
            }
        }
        self.set_ai_copied_target(Some(target));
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
                if this.ai_copied_target() == Some(target) {
                    this.set_ai_copied_target(None);
                }
            }),
        );
    }

    /// Requests a permission ("screen" or "control") and re-reads the state.
    pub fn request_permission(&self, kind: &str) {
        self.backend.request_permission(kind);
        self.refresh_local();
    }

    /// Registers or unregisters the login item, then re-reads the state.
    pub fn set_launch_at_login(&self, enabled: bool) {
        let me = self.me.clone();
        self.backend.set_launch_at_login(
            enabled,
            Box::new(move |result| {
                if let Err(e) = result {
                    eprintln!("{} login item: {}", polter_brand::APP_NAME, e);
                }
                if let Some(this) = me.upgrade() {
                    this.refresh_local();
                }
            }),
        );
    }

    /// Enables or disables the Lock Screen input helper, then re-reads the state.
    pub fn set_lock_screen_access(&self, enabled: bool) {
        let me = self.me.clone();
        self.backend.set_lock_screen_access(
            enabled,
            Box::new(move |result| {
                if let Err(e) = result {
                    eprintln!("{} daemon: {}", polter_brand::APP_NAME, e);
                }
                if let Some(this) = me.upgrade() {
                    this.refresh_local();
                }
            }),
        );
    }

    /// Records that this Mac is (or is no longer) viewing peer `id`.
    pub fn set_peer_viewing(&self, id: &str, viewing: bool) {
        {
            let mut i = self.internal.borrow_mut();
            i.viewing_epoch = i.viewing_epoch.wrapping_add(1);
            let epoch = i.viewing_epoch;
            i.peer_viewing_updates
                .insert(id.to_string(), (viewing, epoch));
        }
        let mut peers = self.peers();
        let Some(idx) = peers.iter().position(|p| p.id == id) else {
            return;
        };
        if peers[idx].viewing == viewing {
            return;
        }
        peers[idx].viewing = viewing;
        self.set_peers(peers);
        let peers = self.peers();
        self.backend.peers_updated(&peers);
    }

    /// Re-checks every peer this Mac is viewing.
    pub fn refresh_viewing_peers(&self) {
        let targets: Vec<(String, String)> = self
            .peers()
            .into_iter()
            .filter(|p| p.available && p.viewing)
            .filter_map(|p| p.url.map(|u| (p.id, u)))
            .collect();
        for (id, url) in targets {
            let me = self.me.clone();
            self.backend.probe_viewing(
                &url,
                Box::new(move |viewing| {
                    let Some(this) = me.upgrade() else { return };
                    let Some(viewing) = viewing else { return };
                    if !this.connecting_peer_ids().contains(&id) {
                        this.set_peer_viewing(&id, viewing);
                    }
                }),
            );
        }
    }

    /// True when peer `peer_id` is controlling this Mac.
    pub fn is_controlled(&self, peer_id: &str) -> bool {
        self.backend.is_controlled_by(peer_id)
    }

    /// Opens the viewer of `peer` unless it is already being opened.
    pub fn connect(&self, peer: &DesktopPeer) {
        if self.connecting_peer_ids().contains(&peer.id) {
            return;
        }
        self.backend.open_peer(peer);
    }

    /// Sends Wake-on-LAN for an offline peer and shows the result on its row.
    pub fn wake(&self, peer: &DesktopPeer) {
        if peer.available || peer.lan.is_empty() || self.waking_peer_ids().contains(&peer.id) {
            return;
        }
        let peer_id = peer.id.clone();
        let online_snapshot = self.peers();
        let local_name = self.device_name();
        let mut waking = self.waking_peer_ids();
        waking.push(peer_id.clone());
        self.set_waking_peer_ids(waking);
        self.remove_wake_feedback(&peer_id);
        {
            let mut i = self.internal.borrow_mut();
            let g = i.bump();
            i.wake_feedback_gen.insert(peer_id.clone(), g);
        }
        let me = self.me.clone();
        self.backend.wake_peer(
            &peer.lan,
            &online_snapshot,
            &local_name,
            Box::new(move |result| {
                let Some(this) = me.upgrade() else { return };
                let gen = {
                    let mut i = this.internal.borrow_mut();
                    let g = i.bump();
                    i.wake_feedback_gen.insert(peer_id.clone(), g);
                    g
                };
                let (delay, refresh_after) = match result {
                    Ok(via) => {
                        let msg =
                            AppLanguage::shared().t_args("devices.wakeSentVia", &[("host", &via)]);
                        this.insert_wake_feedback(
                            &peer_id,
                            WakeFeedback {
                                message: msg,
                                is_error: false,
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
                        let msg = AppLanguage::shared().t(key);
                        let detail = if raw.is_empty() { None } else { Some(raw) };
                        this.insert_wake_feedback(
                            &peer_id,
                            WakeFeedback {
                                message: msg,
                                is_error: true,
                                detail,
                            },
                        );
                        (Duration::from_secs(5), false)
                    }
                };
                let me2 = this.me.clone();
                let id2 = peer_id.clone();
                this.scheduler.after(
                    delay,
                    Box::new(move || {
                        let Some(this) = me2.upgrade() else { return };
                        if this.internal.borrow().wake_feedback_gen.get(&id2) != Some(&gen) {
                            return;
                        }
                        this.remove_wake_feedback(&id2);
                        if refresh_after {
                            this.refresh_peers(false, true);
                        }
                    }),
                );
                let mut waking = this.waking_peer_ids();
                waking.retain(|w| *w != peer_id);
                this.set_waking_peer_ids(waking);
            }),
        );
    }

    fn insert_wake_feedback(&self, id: &str, feedback: WakeFeedback) {
        let mut map = self.peer_wake_feedback();
        map.insert(id.to_string(), feedback);
        self.set_peer_wake_feedback(map);
    }

    fn remove_wake_feedback(&self, id: &str) {
        let mut map = self.peer_wake_feedback();
        map.remove(id);
        self.set_peer_wake_feedback(map);
    }
}

/// Applies viewing changes recorded after `start_epoch` to freshly discovered peers.
pub fn reconcile_viewing(
    found: Vec<DesktopPeer>,
    start_epoch: u64,
    viewing_epoch: u64,
    updates: &HashMap<String, (bool, u64)>,
) -> Vec<DesktopPeer> {
    if viewing_epoch <= start_epoch {
        return found;
    }
    found
        .into_iter()
        .map(|mut p| {
            if let Some(&(viewing, epoch)) = updates.get(&p.id) {
                if epoch > start_epoch && viewing != p.viewing {
                    p.viewing = viewing;
                }
            }
            p
        })
        .collect()
}
