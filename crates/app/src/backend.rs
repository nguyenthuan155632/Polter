//! The hub window's view of the host ([`HomeBackend`]).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use dispatch2::{DispatchQueue, MainThreadBound};
use objc2::MainThreadMarker;
use polter_net::wol::{self, WakeContext};
use polter_ui::model::{Done, GateChange};
use polter_ui::{
    GateAddress, GateSettings, HomeBackend, HostSnapshot, Machine, QrMatrix, UiLanguage, WakeNic,
};

use crate::host::Host;

/// Converts a discovered peer to the window's form.
pub fn to_machine(peer: &polter_net::PeerHost) -> Machine {
    let seen_at = peer
        .seen_at
        .and_then(|secs| u64::try_from(secs).ok())
        .map(|secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs));
    Machine {
        id: peer.id.clone(),
        name: peer.name.clone(),
        available: peer.available,
        ping_ms: peer.probe_ms,
        path_kind: peer.route.clone(),
        viewing: peer.viewing,
        mac_kind: peer.device_kind.clone(),
        url: peer.url.clone(),
        lan: peer.lan.iter().map(to_wake_nic).collect(),
        seen_at,
    }
}

/// Converts the window's machine back to a discovered peer.
pub fn to_net_peer(machine: &Machine) -> polter_net::PeerHost {
    let seen_at = machine
        .seen_at
        .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
        .and_then(|age| i64::try_from(age.as_secs()).ok());
    polter_net::PeerHost {
        id: machine.id.clone(),
        name: machine.name.clone(),
        available: machine.available,
        probe_ms: machine.ping_ms,
        route: machine.path_kind.clone(),
        viewing: machine.viewing,
        device_kind: machine.mac_kind.clone(),
        url: machine.url.clone(),
        lan: machine.lan.iter().map(to_net_lan).collect(),
        seen_at,
    }
}

fn to_wake_nic(lan: &polter_net::LanSegment) -> WakeNic {
    WakeNic {
        name: lan.name.clone(),
        mac: lan.mac.clone(),
        ip: lan.ip.clone(),
        broadcast: lan.broadcast.clone(),
        subnet: lan.subnet.clone(),
    }
}

fn to_net_lan(nic: &WakeNic) -> polter_net::LanSegment {
    polter_net::LanSegment {
        name: nic.name.clone(),
        mac: nic.mac.clone(),
        ip: nic.ip.clone(),
        broadcast: nic.broadcast.clone(),
        subnet: nic.subnet.clone(),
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
pub type MachinesChanged = Box<dyn Fn(&[Machine])>;

/// Hooks the window shares with the status item.
pub struct BackendHooks {
    /// Re-checks Tailscale, then calls the completion.
    pub sync_tailnet: Box<dyn Fn(Done<()>)>,
    /// Opens a peer's viewer.
    pub open_machine: Box<dyn Fn(&Machine)>,
    /// Peer list changed.
    pub machines_changed: MachinesChanged,
    /// Recently opened peer names by id.
    pub recent_names: Box<dyn Fn() -> HashMap<String, String>>,
}

/// The live [`HomeBackend`]: host state plus background work whose completions return to the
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

impl HomeBackend for AppBackend {
    fn snapshot(&self) -> HostSnapshot {
        let system = self.host.system();
        let (screen, control) = (system.permissions)();
        let config = self.host.gate_settings();
        HostSnapshot {
            mac_name: self.host.mac_name(),
            tailnet_link: self.host.access().map(|a| a.url),
            tailnet_problem: self.host.tailnet_problem(),
            screen_problem: self.host.screen_problem(),
            can_capture: screen,
            accessibility: control,
            starts_at_login: (system.starts_at_login)(),
            unlock_helper: (system.unlock_helper)(),
            connections: self.host.media().live_sessions(),
            gate_settings: GateSettings {
                enabled: config.enabled,
                port: config.port,
                token: config.token,
            },
            gate_problem: self.host.gate_problem(),
            gate_addresses: (system.gate_addresses)()
                .into_iter()
                .map(|i| GateAddress {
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

    fn tailnet_problem(&self) -> Option<String> {
        self.host.tailnet_problem()
    }

    fn is_controller(&self, machine_id: &str) -> bool {
        self.host.media().is_driven_by(machine_id)
    }

    fn this_mac_kind(&self) -> String {
        self.host.system().mac_kind.clone()
    }

    fn stored_share_mode(&self) -> Option<String> {
        crate::system::default_string("ShareTab")
    }

    fn store_share_mode(&self, tab: &str) {
        crate::system::set_default_string("ShareTab", tab);
    }

    fn sync_tailnet(&self, done: Done<()>) {
        (self.hooks.sync_tailnet)(done);
    }

    fn scan_machines(
        &self,
        early_results: Option<Box<dyn Fn(Vec<Machine>)>>,
        done: Done<Result<Vec<Machine>, String>>,
    ) {
        let recent = (self.hooks.recent_names)();
        let nodes = self.host.access().map(|a| a.peers);
        let path = self.host.system().settings_path.clone();
        let partial = match (early_results, self.mtm) {
            (Some(f), Some(mtm)) => Some(Arc::new(MainThreadBound::new(f, mtm))),
            _ => None,
        };
        self.background(
            move || {
                let report = |found: Vec<polter_net::PeerHost>| {
                    let Some(partial) = partial.clone() else {
                        return;
                    };
                    let machines: Vec<Machine> = found.iter().map(to_machine).collect();
                    DispatchQueue::main().exec_async(move || {
                        if let Some(mtm) = MainThreadMarker::new() {
                            (partial.get(mtm))(machines);
                        }
                    });
                };
                polter_net::desktops::discover(&recent, nodes, &path, Some(&report))
                    .map(|found| found.iter().map(to_machine).collect())
                    .map_err(|e| e.message().to_string())
            },
            done,
        );
    }

    fn machines_changed(&self, machines: &[Machine]) {
        (self.hooks.machines_changed)(machines);
    }

    fn open_machine(&self, machine: &Machine) {
        (self.hooks.open_machine)(machine);
    }

    fn ask_viewing(&self, url: &str, done: Done<Option<bool>>) {
        let url = url.to_string();
        self.background(move || polter_net::desktops::is_being_viewed(&url), done);
    }

    fn wake_machine(
        &self,
        lan: &[WakeNic],
        online_machines: &[Machine],
        own_name: &str,
        done: Done<Result<String, String>>,
    ) {
        let lan: Vec<polter_net::LanSegment> = lan.iter().map(to_net_lan).collect();
        let online: Vec<polter_net::PeerHost> = online_machines.iter().map(to_net_peer).collect();
        let name = own_name.to_string();
        self.background(
            move || {
                let ctx = WakeContext::new(&online, &name);
                wol::wake_segments(&lan, None, &ctx)
                    .map(|r| r.via)
                    .map_err(|e| e.message().to_string())
            },
            done,
        );
    }

    fn change_gate(&self, change: GateChange, done: Done<Result<(), String>>) {
        let host = self.host.clone();
        self.background(
            move || {
                let result = match change {
                    GateChange::Switch(enabled) => host.change_gate(Some(enabled), None, false),
                    GateChange::RenewToken => host.change_gate(None, None, true),
                    GateChange::Port(port) => host.change_gate(None, Some(port), false),
                };
                result.map(|_| ()).map_err(|e| e.message)
            },
            done,
        );
    }

    fn ask_grant(&self, kind: &str) {
        if let Some(mtm) = self.mtm {
            polter_platform::permissions::request(mtm, kind);
        }
    }

    fn set_starts_at_login(&self, enabled: bool, done: Done<Result<(), String>>) {
        self.background(
            move || {
                let result = crate::system::set_starts_at_login(enabled);
                if let Err(e) = &result {
                    eprintln!("{} login item: {e}", polter_brand::APP_NAME);
                }
                result
            },
            done,
        );
    }

    fn set_unlock_helper(&self, enabled: bool, done: Done<Result<(), String>>) {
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

    fn put_brief_on_clipboard(&self, context: &str, error: &str, status: &str) {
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

    fn open_troubleshooting(&self, _language_code: &str) {
        if let Some(url) = crate::troubleshoot::GUIDE_URL {
            crate::system::open_link(url);
        }
    }

    fn qr_matrix(&self, text: &str) -> Option<QrMatrix> {
        qr_matrix(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peers_survive_the_trip_through_the_window_model() {
        let peer = polter_net::PeerHost {
            id: "n7".into(),
            name: "Studio".into(),
            available: true,
            probe_ms: Some(12),
            route: Some("relay:fra".into()),
            viewing: true,
            device_kind: Some("Mac14,13".into()),
            url: Some("https://studio.example.ts.net:7443".into()),
            lan: vec![polter_net::LanSegment {
                name: "en0".into(),
                mac: "3C:22:FB:10:6A:01".into(),
                ip: "10.20.30.50".into(),
                broadcast: "10.20.30.255".into(),
                subnet: "10.20.30.0/24".into(),
            }],
            seen_at: Some(1_700_000_000),
        };
        let machine = to_machine(&peer);
        assert_eq!(machine.ping_ms, Some(12));
        assert_eq!(machine.path_kind.as_deref(), Some("relay:fra"));
        assert_eq!(machine.lan[0].mac, "3C:22:FB:10:6A:01");
        assert_eq!(
            machine.seen_at,
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        );
        assert_eq!(to_net_peer(&machine), peer);
    }

    #[test]
    fn negative_last_seen_is_dropped() {
        let peer = polter_net::PeerHost {
            seen_at: Some(-5),
            ..Default::default()
        };
        assert_eq!(to_machine(&peer).seen_at, None);
    }
}
