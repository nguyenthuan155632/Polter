//! The hub window's view of the host ([`HubBackend`]).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use dispatch2::{DispatchQueue, MainThreadBound};
use objc2::MainThreadMarker;
use polter_net::wake_on_lan::{self, WakeContext};
use polter_ui::model::{DirectChange, Done};
use polter_ui::{
    AppLanguage, DesktopPeer, DirectConfig, DirectNetworkInterface, HostSnapshot, HubBackend,
    LanInterface, QrMatrix,
};

use crate::host::Host;

/// Converts a discovered peer to the window's form.
pub fn ui_peer(p: &polter_net::DesktopPeer) -> DesktopPeer {
    DesktopPeer {
        id: p.id.clone(),
        name: p.name.clone(),
        available: p.available,
        latency_ms: p.latency_ms,
        network_path: p.network_path.clone(),
        viewing: p.viewing,
        device_type: p.device_type.clone(),
        url: p.url.clone(),
        lan: p.lan.iter().map(ui_lan).collect(),
        last_seen: p
            .last_seen
            .and_then(|s| u64::try_from(s).ok())
            .map(|s| SystemTime::UNIX_EPOCH + Duration::from_secs(s)),
    }
}

/// Converts the window's peer back.
pub fn net_peer(p: &DesktopPeer) -> polter_net::DesktopPeer {
    polter_net::DesktopPeer {
        id: p.id.clone(),
        name: p.name.clone(),
        available: p.available,
        latency_ms: p.latency_ms,
        network_path: p.network_path.clone(),
        viewing: p.viewing,
        device_type: p.device_type.clone(),
        url: p.url.clone(),
        lan: p.lan.iter().map(net_lan).collect(),
        last_seen: p
            .last_seen
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .and_then(|d| i64::try_from(d.as_secs()).ok()),
    }
}

fn ui_lan(l: &polter_net::LanInterface) -> LanInterface {
    LanInterface {
        name: l.name.clone(),
        mac: l.mac.clone(),
        ip: l.ip.clone(),
        broadcast: l.broadcast.clone(),
        subnet: l.subnet.clone(),
    }
}

fn net_lan(l: &LanInterface) -> polter_net::LanInterface {
    polter_net::LanInterface {
        name: l.name.clone(),
        mac: l.mac.clone(),
        ip: l.ip.clone(),
        broadcast: l.broadcast.clone(),
        subnet: l.subnet.clone(),
    }
}

/// Encodes `text` as a QR code (level L, versions 1 to 10).
pub fn qr_matrix(text: &str) -> Option<QrMatrix> {
    let mut buf = [0u8; polter_qr::BUF_LEN];
    if !polter_qr::encode(text.as_bytes(), &mut buf) {
        return None;
    }
    let size = polter_qr::get_size(&buf);
    let n = usize::try_from(size).ok()?;
    let mut modules = Vec::with_capacity(n * n);
    for y in 0..size {
        for x in 0..size {
            modules.push(polter_qr::get_module(&buf, x, y));
        }
    }
    Some(QrMatrix { size: n, modules })
}

/// Receives the current peer list.
pub type PeersUpdated = Box<dyn Fn(&[DesktopPeer])>;

/// Hooks the window shares with the status item.
pub struct BackendHooks {
    /// Re-checks Tailscale, then calls the completion.
    pub sync_tailnet: Box<dyn Fn(Done<()>)>,
    /// Opens a peer's viewer.
    pub open_peer: Box<dyn Fn(&DesktopPeer)>,
    /// Peer list changed.
    pub peers_updated: PeersUpdated,
    /// Recently opened peer names by id.
    pub read_recent: Box<dyn Fn() -> HashMap<String, String>>,
}

/// The live [`HubBackend`]: host state plus background work whose completions return to the
/// main thread.
pub struct AppBackend {
    host: Arc<Host>,
    hooks: BackendHooks,
    mtm: Option<MainThreadMarker>,
}

impl AppBackend {
    /// Backend on the host. With `mtm`, slow work runs on a background thread and completes
    /// on the main queue; without it (tests) work runs inline.
    pub fn new(host: Arc<Host>, hooks: BackendHooks, mtm: Option<MainThreadMarker>) -> AppBackend {
        AppBackend { host, hooks, mtm }
    }

    fn background<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
        done: Done<T>,
    ) {
        let Some(mtm) = self.mtm else {
            done(work());
            return;
        };
        let done = MainThreadBound::new(done, mtm);
        std::thread::spawn(move || {
            let value = work();
            DispatchQueue::main().exec_async(move || {
                if let Some(mtm) = MainThreadMarker::new() {
                    (done.into_inner(mtm))(value);
                }
            });
        });
    }
}

impl HubBackend for AppBackend {
    fn snapshot(&self) -> HostSnapshot {
        let system = self.host.system();
        let (screen, control) = (system.permissions)();
        let config = self.host.direct_config();
        HostSnapshot {
            device_name: self.host.device_name(),
            remote_url: self.host.access().map(|a| a.url),
            network_error: self.host.network_error(),
            display_error: self.host.display_error(),
            screen_recording: screen,
            accessibility: control,
            launch_at_login: (system.launch_at_login)(),
            lock_screen_access: (system.lock_screen_access)(),
            connections: self.host.media().session_count(),
            direct_config: DirectConfig {
                enabled: config.enabled,
                port: config.port,
                token: config.token,
            },
            direct_error: self.host.direct_error(),
            direct_interfaces: (system.direct_interfaces)()
                .into_iter()
                .map(|i| DirectNetworkInterface {
                    name: i.name,
                    address: i.address,
                    label: i.label,
                })
                .collect(),
        }
    }

    fn has_tailnet_access(&self) -> bool {
        self.host.access().is_some()
    }

    fn network_error(&self) -> Option<String> {
        self.host.network_error()
    }

    fn is_controlled_by(&self, peer_id: &str) -> bool {
        self.host.media().is_controlled(peer_id)
    }

    fn local_device_type(&self) -> String {
        self.host.system().device_type.clone()
    }

    fn stored_share_tab(&self) -> Option<String> {
        crate::system::default_string("ShareTab")
    }

    fn store_share_tab(&self, tab: &str) {
        crate::system::set_default_string("ShareTab", tab);
    }

    fn sync_tailnet(&self, done: Done<()>) {
        (self.hooks.sync_tailnet)(done);
    }

    fn discover_peers(
        &self,
        on_partial: Option<Box<dyn Fn(Vec<DesktopPeer>)>>,
        done: Done<Result<Vec<DesktopPeer>, String>>,
    ) {
        let recent = (self.hooks.read_recent)();
        let nodes = self.host.access().map(|a| a.peers);
        let path = self.host.system().settings_path.clone();
        let partial = match (on_partial, self.mtm) {
            (Some(f), Some(mtm)) => Some(Arc::new(MainThreadBound::new(f, mtm))),
            _ => None,
        };
        self.background(
            move || {
                let report = |found: Vec<polter_net::DesktopPeer>| {
                    let Some(partial) = partial.clone() else {
                        return;
                    };
                    let peers: Vec<DesktopPeer> = found.iter().map(ui_peer).collect();
                    DispatchQueue::main().exec_async(move || {
                        if let Some(mtm) = MainThreadMarker::new() {
                            (partial.get(mtm))(peers);
                        }
                    });
                };
                polter_net::peer_discovery::discover(&recent, nodes, &path, Some(&report))
                    .map(|found| found.iter().map(ui_peer).collect())
                    .map_err(|e| e.message().to_string())
            },
            done,
        );
    }

    fn peers_updated(&self, peers: &[DesktopPeer]) {
        (self.hooks.peers_updated)(peers);
    }

    fn open_peer(&self, peer: &DesktopPeer) {
        (self.hooks.open_peer)(peer);
    }

    fn probe_viewing(&self, url: &str, done: Done<Option<bool>>) {
        let url = url.to_string();
        self.background(
            move || polter_net::peer_discovery::probe_viewing(&url),
            done,
        );
    }

    fn wake_peer(
        &self,
        lan: &[LanInterface],
        online_peers: &[DesktopPeer],
        local_device_name: &str,
        done: Done<Result<String, String>>,
    ) {
        let lan: Vec<polter_net::LanInterface> = lan.iter().map(net_lan).collect();
        let online: Vec<polter_net::DesktopPeer> = online_peers.iter().map(net_peer).collect();
        let name = local_device_name.to_string();
        self.background(
            move || {
                let ctx = WakeContext::new(&online, &name);
                wake_on_lan::wake_interfaces(&lan, None, &ctx)
                    .map(|r| r.via)
                    .map_err(|e| e.message().to_string())
            },
            done,
        );
    }

    fn update_direct(&self, change: DirectChange, done: Done<Result<(), String>>) {
        let host = self.host.clone();
        self.background(
            move || {
                let result = match change {
                    DirectChange::Enabled(enabled) => {
                        host.update_direct(Some(enabled), None, false)
                    }
                    DirectChange::RotateToken => host.update_direct(None, None, true),
                    DirectChange::Port(port) => host.update_direct(None, Some(port), false),
                };
                result.map(|_| ()).map_err(|e| e.message)
            },
            done,
        );
    }

    fn request_permission(&self, kind: &str) {
        if let Some(mtm) = self.mtm {
            polter_platform::permissions::request(mtm, kind);
        }
    }

    fn set_launch_at_login(&self, enabled: bool, done: Done<Result<(), String>>) {
        self.background(
            move || {
                let result = crate::system::set_launch_at_login(enabled);
                if let Err(e) = &result {
                    eprintln!("{} login item: {e}", polter_brand::APP_NAME);
                }
                result
            },
            done,
        );
    }

    fn set_lock_screen_access(&self, enabled: bool, done: Done<Result<(), String>>) {
        self.background(
            move || {
                let result = polter_input::PrivilegedDaemonService::set_enabled(enabled)
                    .map_err(|e| e.to_string());
                if let Err(e) = &result {
                    eprintln!("{} daemon: {e}", polter_brand::APP_NAME);
                }
                result
            },
            done,
        );
    }

    fn copy_to_clipboard(&self, text: &str) {
        crate::system::copy_to_general_pasteboard(text);
    }

    fn copy_troubleshooting_prompt(&self, context: &str, error: &str, status: &str) {
        let prompt = crate::troubleshoot::build_prompt(
            context,
            error,
            status,
            &AppLanguage::shared().resolved_code(),
            &crate::troubleshoot::platform_description(),
            &crate::troubleshoot::app_version(),
        );
        crate::system::copy_to_general_pasteboard(&prompt);
    }

    fn open_troubleshooting(&self, _language_code: &str) {
        if let Some(url) = crate::troubleshoot::SKILL_URL {
            crate::system::open_url(url);
        }
    }

    fn qr_matrix(&self, text: &str) -> Option<QrMatrix> {
        qr_matrix(text)
    }
}
