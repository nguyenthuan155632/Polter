use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use polter_ui::model::{apply_viewing_marks, Done, GateChange, GATE_DEFAULT_PORT};
use polter_ui::{
    BriefTopic, GateAddress, GateSettings, HomeBackend, HomeModel, HomeState, HostSnapshot,
    Machine, QrMatrix, Scheduler, ShareMode, UiLanguage, WakeNic,
};

type Partial = Box<dyn Fn(Vec<Machine>)>;
type DiscoverCall = (Option<Partial>, Done<Result<Vec<Machine>, String>>);
type GateCall = (GateChange, Done<Result<(), String>>);
type Queued = (Duration, Box<dyn FnOnce()>);

#[derive(Default)]
struct Fake {
    snap: RefCell<HostSnapshot>,
    access: Cell<bool>,
    controlled: RefCell<Vec<String>>,
    stored_tab: RefCell<Option<String>>,
    clipboard: RefCell<Vec<String>>,
    prompts: RefCell<Vec<(String, String, String)>>,
    permissions: RefCell<Vec<String>>,
    opened: RefCell<Vec<String>>,
    updated: RefCell<Vec<usize>>,
    sync_done: RefCell<Vec<Done<()>>>,
    discover: RefCell<Vec<DiscoverCall>>,
    gate_calls: RefCell<Vec<GateCall>>,
    wake_calls: RefCell<Vec<Done<Result<String, String>>>>,
    probes: RefCell<Vec<(String, Done<Option<bool>>)>>,
    login: RefCell<Vec<bool>>,
}

impl HomeBackend for Fake {
    fn snapshot(&self) -> HostSnapshot {
        self.snap.borrow().clone()
    }
    fn has_tailnet_access(&self) -> bool {
        self.access.get()
    }
    fn tailnet_problem(&self) -> Option<String> {
        self.snap.borrow().tailnet_problem.clone()
    }
    fn is_controller(&self, machine_id: &str) -> bool {
        self.controlled.borrow().iter().any(|p| p == machine_id)
    }
    fn this_mac_kind(&self) -> String {
        "desktop".into()
    }
    fn stored_share_mode(&self) -> Option<String> {
        self.stored_tab.borrow().clone()
    }
    fn store_share_mode(&self, tab: &str) {
        *self.stored_tab.borrow_mut() = Some(tab.into());
    }
    fn sync_tailnet(&self, done: Done<()>) {
        self.sync_done.borrow_mut().push(done);
    }
    fn scan_machines(
        &self,
        early_results: Option<Partial>,
        done: Done<Result<Vec<Machine>, String>>,
    ) {
        self.discover.borrow_mut().push((early_results, done));
    }
    fn machines_changed(&self, machines: &[Machine]) {
        self.updated.borrow_mut().push(machines.len());
    }
    fn open_machine(&self, machine: &Machine) {
        self.opened.borrow_mut().push(machine.id.clone());
    }
    fn ask_viewing(&self, url: &str, done: Done<Option<bool>>) {
        self.probes.borrow_mut().push((url.into(), done));
    }
    fn wake_machine(
        &self,
        _: &[WakeNic],
        _: &[Machine],
        _: &str,
        done: Done<Result<String, String>>,
    ) {
        self.wake_calls.borrow_mut().push(done);
    }
    fn change_gate(&self, change: GateChange, done: Done<Result<(), String>>) {
        self.gate_calls.borrow_mut().push((change, done));
    }
    fn ask_grant(&self, kind: &str) {
        self.permissions.borrow_mut().push(kind.into());
    }
    fn set_starts_at_login(&self, enabled: bool, done: Done<Result<(), String>>) {
        self.login.borrow_mut().push(enabled);
        self.snap.borrow_mut().starts_at_login = enabled;
        done(Ok(()));
    }
    fn set_unlock_helper(&self, enabled: bool, done: Done<Result<(), String>>) {
        done(if enabled {
            Err("denied".into())
        } else {
            Ok(())
        });
    }
    fn copy_to_clipboard(&self, text: &str) {
        self.clipboard.borrow_mut().push(text.into());
    }
    fn put_brief_on_clipboard(&self, context: &str, error: &str, status: &str) {
        self.prompts
            .borrow_mut()
            .push((context.into(), error.into(), status.into()));
    }
    fn open_troubleshooting(&self, _: &str) {}
    fn qr_matrix(&self, _: &str) -> Option<QrMatrix> {
        None
    }
}

#[derive(Default)]
struct ManualScheduler {
    queue: RefCell<Vec<Queued>>,
}

impl Scheduler for ManualScheduler {
    fn after(&self, delay: Duration, f: Box<dyn FnOnce()>) {
        self.queue.borrow_mut().push((delay, f));
    }
}

impl ManualScheduler {
    fn fire_all(&self) -> Vec<Duration> {
        let items: Vec<_> = self.queue.borrow_mut().drain(..).collect();
        let mut delays = Vec::new();
        for (d, f) in items {
            delays.push(d);
            f();
        }
        delays
    }
}

fn iface(addr: &str) -> GateAddress {
    GateAddress {
        name: "en0".into(),
        address: addr.into(),
        label: format!("Wi-Fi · {addr}"),
    }
}

fn machine(id: &str, available: bool) -> Machine {
    Machine {
        id: id.into(),
        name: id.to_uppercase(),
        available,
        url: Some(format!("https://{id}.ts.net:7443")),
        ..Default::default()
    }
}

struct Env {
    fake: Rc<Fake>,
    sched: Rc<ManualScheduler>,
    model: Rc<HomeModel>,
    renders: Rc<RefCell<Vec<HomeState>>>,
}

fn env_with(snap: HostSnapshot) -> Env {
    let fake = Rc::new(Fake::default());
    *fake.snap.borrow_mut() = snap;
    fake.access.set(true);
    let sched = Rc::new(ManualScheduler::default());
    let model = HomeModel::with_test_mode(fake.clone(), sched.clone(), false);
    let renders = Rc::new(RefCell::new(Vec::new()));
    let r = renders.clone();
    model.set_state_sink(Some(Rc::new(move |s: &HomeState| {
        r.borrow_mut().push(s.clone())
    })));
    Env {
        fake,
        sched,
        model,
        renders,
    }
}

fn base_snapshot() -> HostSnapshot {
    HostSnapshot {
        mac_name: "Desk".into(),
        tailnet_link: Some("https://desk.ts.net:7443".into()),
        can_capture: true,
        accessibility: true,
        connections: 2,
        gate_settings: GateSettings {
            enabled: true,
            port: 7444,
            token: "tok".into(),
        },
        gate_addresses: vec![iface("192.168.1.10"), iface("10.0.0.5")],
        ..Default::default()
    }
}

#[test]
fn refresh_local_reads_snapshot_and_selects_first_interface() {
    let e = env_with(base_snapshot());
    let s = e.model.current_state();
    assert_eq!(s.mac_name, "Desk");
    assert_eq!(s.connections, 2);
    assert!(s.gate_on);
    assert_eq!(s.gate_choice, "192.168.1.10");
    assert_eq!(
        s.gate_link().as_deref(),
        Some("http://192.168.1.10:7444/?token=tok")
    );
    e.model.set_gate_choice("10.0.0.5".into());
    assert_eq!(
        e.model.gate_link().as_deref(),
        Some("http://10.0.0.5:7444/?token=tok")
    );
    e.fake.snap.borrow_mut().gate_addresses = vec![iface("172.16.0.2")];
    e.model.reload_host();
    assert_eq!(e.model.gate_choice(), "172.16.0.2");
}

#[test]
fn empty_device_name_becomes_mac() {
    let e = env_with(HostSnapshot::default());
    assert_eq!(e.model.mac_name(), "Mac");
    assert_eq!(e.model.gate_port(), GATE_DEFAULT_PORT);
}

#[test]
fn batch_emits_one_change() {
    let e = env_with(base_snapshot());
    e.renders.borrow_mut().clear();
    e.model.batch_update(|| {
        e.model.set_can_capture(false);
        e.model.set_accessibility(false);
        e.model.set_connections(5);
    });
    assert_eq!(e.renders.borrow().len(), 1);
    e.model.set_connections(5);
    assert_eq!(
        e.renders.borrow().len(),
        1,
        "unchanged value does not notify"
    );
    e.model.reload_host();
    assert_eq!(e.renders.borrow().len(), 2);
}

#[test]
fn share_tab_is_persisted() {
    let e = env_with(base_snapshot());
    assert_eq!(e.model.share_mode(), ShareMode::Tailnet);
    e.model.set_share_mode(ShareMode::Gate);
    assert_eq!(e.fake.stored_tab.borrow().as_deref(), Some("direct"));
    let fake = e.fake.clone();
    let model2 = HomeModel::with_test_mode(fake, e.sched.clone(), false);
    assert_eq!(model2.share_mode(), ShareMode::Gate);
    let fake3 = Rc::new(Fake::default());
    let m3 = HomeModel::with_test_mode(fake3.clone(), e.sched.clone(), true);
    m3.set_share_mode(ShareMode::Gate);
    assert!(
        fake3.stored_tab.borrow().is_none(),
        "UI test mode does not persist"
    );
}

#[test]
fn copy_url_shows_copied_then_resets() {
    let e = env_with(base_snapshot());
    e.model.copy_tailnet_link();
    assert!(e.model.copied());
    assert_eq!(
        e.fake.clipboard.borrow().as_slice(),
        ["https://desk.ts.net:7443"]
    );
    e.model.copy_tailnet_link();
    let delays = e.sched.fire_all();
    assert_eq!(delays, vec![Duration::from_millis(1600); 2]);
    assert!(!e.model.copied());
}

#[test]
fn stale_copy_reset_is_ignored() {
    let e = env_with(base_snapshot());
    e.model.copy_tailnet_link();
    let first: Vec<_> = e.sched.queue.borrow_mut().drain(..).collect();
    e.model.copy_tailnet_link();
    for (_, f) in first {
        f();
    }
    assert!(
        e.model.copied(),
        "the first reset was cancelled by the second copy"
    );
    e.sched.fire_all();
    assert!(!e.model.copied());
}

#[test]
fn copy_without_url_does_nothing() {
    let e = env_with(HostSnapshot::default());
    e.model.copy_tailnet_link();
    e.model.copy_gate_link();
    assert!(e.fake.clipboard.borrow().is_empty());
    assert!(!e.model.copied() && !e.model.gate_copied());
}

#[test]
fn copy_direct_and_peer_url() {
    let e = env_with(base_snapshot());
    e.model.copy_gate_link();
    assert!(e.model.gate_copied());
    let p = machine("p1", true);
    e.model.copy_machine_link(&p);
    assert_eq!(e.model.copied_machine().as_deref(), Some("p1"));
    let delays = e.sched.fire_all();
    assert_eq!(
        delays,
        vec![Duration::from_millis(1600), Duration::from_millis(1500)]
    );
    assert!(!e.model.gate_copied());
    assert!(e.model.copied_machine().is_none());
    let mut no_url = machine("p2", true);
    no_url.url = None;
    e.model.copy_machine_link(&no_url);
    assert!(e.model.copied_machine().is_none());
}

#[test]
fn ai_prompts_have_context_and_status() {
    let mut snap = base_snapshot();
    snap.tailnet_problem = Some("boom".into());
    snap.gate_problem = Some("Port in use".into());
    let e = env_with(snap);
    e.model.copy_brief(BriefTopic::Tailnet);
    e.model.copy_brief(BriefTopic::Gate);
    e.model.copy_brief(BriefTopic::Scan);
    let prompts = e.fake.prompts.borrow().clone();
    assert_eq!(
        prompts[0],
        (
            "Setting up Tailscale on this Mac".into(),
            "boom".into(),
            "tailscaleURL=https://desk.ts.net:7443, directEnabled=true, directPort=7444".into()
        )
    );
    assert_eq!(
        prompts[1],
        (
            "Direct Network (port 7444)".into(),
            "Port in use".into(),
            "enabled=true, port=7444, interfaces=2".into()
        )
    );
    assert_eq!(prompts.len(), 2, "no discovery error: nothing copied");
    assert_eq!(e.model.brief_copied(), Some(BriefTopic::Gate));
    let delays = e.sched.fire_all();
    assert_eq!(delays, vec![Duration::from_secs(2); 2]);
    assert_eq!(e.model.brief_copied(), None);
}

#[test]
fn direct_toggle_coalesces_and_refreshes() {
    let e = env_with(base_snapshot());
    e.model.switch_gate(false);
    assert!(!e.model.gate_on());
    e.model.switch_gate(true);
    e.model.switch_gate(false);
    assert_eq!(e.fake.gate_calls.borrow().len(), 1);
    let (change, done) = e.fake.gate_calls.borrow_mut().remove(0);
    assert_eq!(change, GateChange::Switch(false));
    e.fake.snap.borrow_mut().gate_settings = GateSettings {
        enabled: false,
        port: 7500,
        token: "new".into(),
    };
    done(Ok(()));
    assert_eq!(e.model.gate_port(), 7500);
    assert_eq!(e.model.gate_token(), "new");
    let (change, done) = e.fake.gate_calls.borrow_mut().remove(0);
    assert_eq!(
        change,
        GateChange::Switch(false),
        "only the last desired value runs"
    );
    assert!(
        !e.model.gate_on(),
        "in-flight value is kept over the snapshot"
    );
    done(Err("bind failed".into()));
    assert_eq!(
        e.model.gate_problem(),
        None,
        "refresh_local after the loop reads the host error"
    );
    assert!(e.fake.gate_calls.borrow().is_empty());
}

#[test]
fn direct_error_is_shown_until_refresh() {
    let e = env_with(base_snapshot());
    e.model.switch_gate(true);
    let (_, done) = e.fake.gate_calls.borrow_mut().remove(0);
    e.fake.snap.borrow_mut().gate_problem = Some("bind failed".into());
    done(Err("bind failed".into()));
    assert_eq!(e.model.gate_problem().as_deref(), Some("bind failed"));
}

#[test]
fn set_direct_port_reports_error() {
    let e = env_with(base_snapshot());
    let got = Rc::new(RefCell::new(None));
    let g = got.clone();
    e.model
        .move_gate(9000, Box::new(move |r| *g.borrow_mut() = Some(r)));
    let (change, done) = e.fake.gate_calls.borrow_mut().remove(0);
    assert_eq!(change, GateChange::Port(9000));
    done(Err("in use".into()));
    assert_eq!(*got.borrow(), Some(Some("in use".to_string())));
    e.model.renew_gate_token();
    let (change, _) = e.fake.gate_calls.borrow_mut().remove(0);
    assert_eq!(change, GateChange::RenewToken);
}

#[test]
fn refresh_peers_syncs_then_discovers() {
    let e = env_with(base_snapshot());
    e.model.rescan_machines(false, false);
    assert!(e.model.discovering());
    e.model.rescan_machines(false, false);
    assert_eq!(
        e.fake.sync_done.borrow().len(),
        1,
        "second refresh ignored while in flight"
    );
    let done = e.fake.sync_done.borrow_mut().remove(0);
    done(());
    let (partial, done) = e.fake.discover.borrow_mut().remove(0);
    let partial = partial.expect("partial callback when no peers yet");
    partial(vec![machine("a", true)]);
    assert_eq!(e.model.machines().len(), 1);
    partial(vec![machine("a", true)]);
    assert_eq!(
        e.fake.updated.borrow().as_slice(),
        [1],
        "not more peers: ignored"
    );
    done(Ok(vec![machine("a", true), machine("b", false)]));
    assert_eq!(e.model.machines().len(), 2);
    assert!(!e.model.discovering());
    assert_eq!(e.fake.updated.borrow().as_slice(), [1, 2]);

    e.model.rescan_machines(true, false);
    let (partial, done) = e.fake.discover.borrow_mut().remove(0);
    assert!(partial.is_none(), "peers already known: no partial updates");
    done(Err("timeout".into()));
    assert_eq!(e.model.scan_problem().as_deref(), Some("timeout"));
    assert_eq!(e.model.machines().len(), 2);
}

#[test]
fn refresh_peers_without_access_clears_peers() {
    let mut snap = base_snapshot();
    snap.tailnet_problem = Some("Tailscale is not connected.".into());
    let e = env_with(snap);
    e.model.set_machines(vec![machine("a", true)]);
    e.fake.access.set(false);
    e.model.rescan_machines(true, false);
    assert!(e.model.machines().is_empty());
    assert_eq!(
        e.model.scan_problem().as_deref(),
        Some("Tailscale is not connected.")
    );
    assert_eq!(e.fake.updated.borrow().last(), Some(&0));
    assert!(!e.model.discovering());
}

#[test]
fn background_refresh_skips_when_only_direct() {
    let e = env_with(base_snapshot());
    e.fake.access.set(false);
    e.model.rescan_machines(false, true);
    assert!(e.fake.sync_done.borrow().is_empty());
    assert!(!e.model.discovering());
}

#[test]
fn silent_retry_keeps_error_visible() {
    let mut snap = base_snapshot();
    snap.gate_settings.enabled = false;
    let e = env_with(snap);
    e.model.set_scan_problem(Some("down".into()));
    e.model.rescan_machines(true, true);
    assert!(!e.model.discovering());
    assert_eq!(e.model.scan_problem().as_deref(), Some("down"));
    let (_, done) = e.fake.discover.borrow_mut().remove(0);
    done(Ok(vec![machine("a", true)]));
    assert_eq!(e.model.scan_problem(), None);
}

#[test]
fn viewing_changes_survive_a_running_discovery() {
    let e = env_with(base_snapshot());
    e.model.set_machines(vec![machine("a", true)]);
    e.model.rescan_machines(true, false);
    e.model.mark_viewing("a", true);
    assert!(e.model.machines()[0].viewing);
    let (_, done) = e.fake.discover.borrow_mut().remove(0);
    done(Ok(vec![machine("a", true), machine("b", true)]));
    let machines = e.model.machines();
    assert!(
        machines[0].viewing,
        "update made after discovery started wins"
    );
    assert!(!machines[1].viewing);
}

#[test]
fn reconcile_viewing_rules() {
    let mut updates = HashMap::new();
    updates.insert("a".to_string(), (true, 3));
    updates.insert("b".to_string(), (true, 1));
    let found = vec![machine("a", true), machine("b", true)];
    let out = apply_viewing_marks(found.clone(), 2, 3, &updates);
    assert!(out[0].viewing);
    assert!(!out[1].viewing, "older update ignored");
    let out = apply_viewing_marks(found, 3, 3, &updates);
    assert!(!out[0].viewing, "no new epoch: unchanged");
}

#[test]
fn refresh_viewing_peers_probes_viewed_peers() {
    let e = env_with(base_snapshot());
    let mut a = machine("a", true);
    a.viewing = true;
    let mut b = machine("b", true);
    b.viewing = true;
    e.model.set_machines(vec![a, b, machine("c", true)]);
    e.model.set_opening_ids(vec!["b".into()]);
    e.model.recheck_viewing();
    let probes: Vec<_> = e.fake.probes.borrow_mut().drain(..).collect();
    assert_eq!(probes.len(), 2);
    for (_, done) in probes {
        done(Some(false));
    }
    let machines = e.model.machines();
    assert!(!machines[0].viewing);
    assert!(machines[1].viewing, "connecting peers are not overwritten");
}

#[test]
fn connect_skips_peers_being_opened() {
    let e = env_with(base_snapshot());
    let p = machine("a", true);
    e.model.connect(&p);
    e.model.set_opening_ids(vec!["a".into()]);
    e.model.connect(&p);
    assert_eq!(e.fake.opened.borrow().as_slice(), ["a"]);
}

#[test]
fn incoming_peers_come_from_backend() {
    let e = env_with(base_snapshot());
    e.fake.controlled.borrow_mut().push("b".into());
    e.model
        .set_machines(vec![machine("a", true), machine("b", true)]);
    let s = e.model.current_state();
    assert!(s.controller_ids.contains("b") && !s.controller_ids.contains("a"));
    assert!(e.model.controls_this_mac("b"));
}

fn lan_peer(id: &str) -> Machine {
    let mut p = machine(id, false);
    p.lan = vec![WakeNic {
        name: "en0".into(),
        mac: "AA:BB:CC:DD:EE:FF".into(),
        ..Default::default()
    }];
    p
}

static LANG: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn wake_success_and_failure_feedback() {
    let _g = LANG.lock().unwrap_or_else(|e| e.into_inner());
    UiLanguage::shared().set_forced_code(Some("en"));
    let e = env_with(base_snapshot());
    let p = lan_peer("w");
    e.model.wake(&p);
    e.model.wake(&p);
    assert_eq!(e.fake.wake_calls.borrow().len(), 1);
    assert_eq!(e.model.waking_ids(), vec!["w".to_string()]);
    let done = e.fake.wake_calls.borrow_mut().remove(0);
    done(Ok("mini".into()));
    assert!(e.model.waking_ids().is_empty());
    let fb = e.model.wake_notes()["w"].clone();
    assert_eq!(fb.message, "Wake packet sent via mini");
    assert!(!fb.is_failure);
    let delays = e.sched.fire_all();
    assert_eq!(delays, vec![Duration::from_secs(4)]);
    assert!(e.model.wake_notes().is_empty());
    assert_eq!(
        e.fake.sync_done.borrow().len(),
        1,
        "background refresh after a successful wake"
    );

    e.model.wake(&p);
    let done = e.fake.wake_calls.borrow_mut().remove(0);
    done(Err(format!(
        "no online {} peer on that LAN",
        polter_brand::APP_NAME
    )));
    let fb = e.model.wake_notes()["w"].clone();
    assert_eq!(fb.message, "No LAN relay");
    assert!(fb.is_failure);
    assert!(fb.detail.unwrap().starts_with("no online"));

    e.model.wake(&p);
    assert!(e.model.wake_notes().is_empty(), "new wake clears feedback");
    let done = e.fake.wake_calls.borrow_mut().remove(0);
    done(Err(String::new()));
    let fb = e.model.wake_notes()["w"].clone();
    assert_eq!(fb.message, "Wake failed");
    assert_eq!(fb.detail, None);
    let delays = e.sched.fire_all();
    assert_eq!(delays, vec![Duration::from_secs(5), Duration::from_secs(5)]);
    assert!(e.model.wake_notes().is_empty());
}

#[test]
fn wake_requires_offline_peer_with_lan() {
    let e = env_with(base_snapshot());
    e.model.wake(&machine("x", false));
    let mut online = lan_peer("y");
    online.available = true;
    e.model.wake(&online);
    assert!(e.fake.wake_calls.borrow().is_empty());
}

#[test]
fn permissions_and_login_item_refresh_state() {
    let e = env_with(base_snapshot());
    e.model.ask_grant("screen");
    assert_eq!(e.fake.permissions.borrow().as_slice(), ["screen"]);
    e.model.set_starts_at_login(true);
    assert!(e.model.starts_at_login());
    e.model.set_unlock_helper(true);
    assert!(!e.model.unlock_helper());
}
