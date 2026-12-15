use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use polter_ui::model::{reconcile_viewing, DirectChange, Done, DEFAULT_DIRECT_PORT};
use polter_ui::{
    AiCopyTarget, AppLanguage, DesktopPeer, DirectConfig, DirectNetworkInterface, HostSnapshot,
    HubBackend, HubState, HubViewModel, LanInterface, QrMatrix, Scheduler, ShareTab,
};

type Partial = Box<dyn Fn(Vec<DesktopPeer>)>;
type DiscoverCall = (Option<Partial>, Done<Result<Vec<DesktopPeer>, String>>);
type DirectCall = (DirectChange, Done<Result<(), String>>);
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
    direct_calls: RefCell<Vec<DirectCall>>,
    wake_calls: RefCell<Vec<Done<Result<String, String>>>>,
    probes: RefCell<Vec<(String, Done<Option<bool>>)>>,
    login: RefCell<Vec<bool>>,
}

impl HubBackend for Fake {
    fn snapshot(&self) -> HostSnapshot {
        self.snap.borrow().clone()
    }
    fn has_tailnet_access(&self) -> bool {
        self.access.get()
    }
    fn network_error(&self) -> Option<String> {
        self.snap.borrow().network_error.clone()
    }
    fn is_controlled_by(&self, peer_id: &str) -> bool {
        self.controlled.borrow().iter().any(|p| p == peer_id)
    }
    fn local_device_type(&self) -> String {
        "desktop".into()
    }
    fn stored_share_tab(&self) -> Option<String> {
        self.stored_tab.borrow().clone()
    }
    fn store_share_tab(&self, tab: &str) {
        *self.stored_tab.borrow_mut() = Some(tab.into());
    }
    fn sync_tailnet(&self, done: Done<()>) {
        self.sync_done.borrow_mut().push(done);
    }
    fn discover_peers(
        &self,
        on_partial: Option<Partial>,
        done: Done<Result<Vec<DesktopPeer>, String>>,
    ) {
        self.discover.borrow_mut().push((on_partial, done));
    }
    fn peers_updated(&self, peers: &[DesktopPeer]) {
        self.updated.borrow_mut().push(peers.len());
    }
    fn open_peer(&self, peer: &DesktopPeer) {
        self.opened.borrow_mut().push(peer.id.clone());
    }
    fn probe_viewing(&self, url: &str, done: Done<Option<bool>>) {
        self.probes.borrow_mut().push((url.into(), done));
    }
    fn wake_peer(
        &self,
        _: &[LanInterface],
        _: &[DesktopPeer],
        _: &str,
        done: Done<Result<String, String>>,
    ) {
        self.wake_calls.borrow_mut().push(done);
    }
    fn update_direct(&self, change: DirectChange, done: Done<Result<(), String>>) {
        self.direct_calls.borrow_mut().push((change, done));
    }
    fn request_permission(&self, kind: &str) {
        self.permissions.borrow_mut().push(kind.into());
    }
    fn set_launch_at_login(&self, enabled: bool, done: Done<Result<(), String>>) {
        self.login.borrow_mut().push(enabled);
        self.snap.borrow_mut().launch_at_login = enabled;
        done(Ok(()));
    }
    fn set_lock_screen_access(&self, enabled: bool, done: Done<Result<(), String>>) {
        done(if enabled {
            Err("denied".into())
        } else {
            Ok(())
        });
    }
    fn copy_to_clipboard(&self, text: &str) {
        self.clipboard.borrow_mut().push(text.into());
    }
    fn copy_troubleshooting_prompt(&self, context: &str, error: &str, status: &str) {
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

fn iface(addr: &str) -> DirectNetworkInterface {
    DirectNetworkInterface {
        name: "en0".into(),
        address: addr.into(),
        label: format!("Wi-Fi · {addr}"),
    }
}

fn peer(id: &str, available: bool) -> DesktopPeer {
    DesktopPeer {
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
    model: Rc<HubViewModel>,
    renders: Rc<RefCell<Vec<HubState>>>,
}

fn env_with(snap: HostSnapshot) -> Env {
    let fake = Rc::new(Fake::default());
    *fake.snap.borrow_mut() = snap;
    fake.access.set(true);
    let sched = Rc::new(ManualScheduler::default());
    let model = HubViewModel::with_test_mode(fake.clone(), sched.clone(), false);
    let renders = Rc::new(RefCell::new(Vec::new()));
    let r = renders.clone();
    model.set_on_change(Some(Rc::new(move |s: &HubState| {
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
        device_name: "Desk".into(),
        remote_url: Some("https://desk.ts.net:7443".into()),
        screen_recording: true,
        accessibility: true,
        connections: 2,
        direct_config: DirectConfig {
            enabled: true,
            port: 7444,
            token: "tok".into(),
        },
        direct_interfaces: vec![iface("192.168.1.10"), iface("10.0.0.5")],
        ..Default::default()
    }
}

#[test]
fn refresh_local_reads_snapshot_and_selects_first_interface() {
    let e = env_with(base_snapshot());
    let s = e.model.make_state();
    assert_eq!(s.device_name, "Desk");
    assert_eq!(s.connections, 2);
    assert!(s.direct_enabled);
    assert_eq!(s.selected_direct_address, "192.168.1.10");
    assert_eq!(
        s.direct_share_url().as_deref(),
        Some("http://192.168.1.10:7444/?token=tok")
    );
    e.model.set_selected_direct_address("10.0.0.5".into());
    assert_eq!(
        e.model.direct_share_url().as_deref(),
        Some("http://10.0.0.5:7444/?token=tok")
    );
    e.fake.snap.borrow_mut().direct_interfaces = vec![iface("172.16.0.2")];
    e.model.refresh_local();
    assert_eq!(e.model.selected_direct_address(), "172.16.0.2");
}

#[test]
fn empty_device_name_becomes_mac() {
    let e = env_with(HostSnapshot::default());
    assert_eq!(e.model.device_name(), "Mac");
    assert_eq!(e.model.direct_port(), DEFAULT_DIRECT_PORT);
}

#[test]
fn batch_emits_one_change() {
    let e = env_with(base_snapshot());
    e.renders.borrow_mut().clear();
    e.model.perform_batch(|| {
        e.model.set_screen_recording(false);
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
    e.model.refresh_local();
    assert_eq!(e.renders.borrow().len(), 2);
}

#[test]
fn share_tab_is_persisted() {
    let e = env_with(base_snapshot());
    assert_eq!(e.model.share_tab(), ShareTab::Tailscale);
    e.model.set_share_tab(ShareTab::Direct);
    assert_eq!(e.fake.stored_tab.borrow().as_deref(), Some("direct"));
    let fake = e.fake.clone();
    let model2 = HubViewModel::with_test_mode(fake, e.sched.clone(), false);
    assert_eq!(model2.share_tab(), ShareTab::Direct);
    let fake3 = Rc::new(Fake::default());
    let m3 = HubViewModel::with_test_mode(fake3.clone(), e.sched.clone(), true);
    m3.set_share_tab(ShareTab::Direct);
    assert!(
        fake3.stored_tab.borrow().is_none(),
        "UI test mode does not persist"
    );
}

#[test]
fn copy_url_shows_copied_then_resets() {
    let e = env_with(base_snapshot());
    e.model.copy_url();
    assert!(e.model.copied());
    assert_eq!(
        e.fake.clipboard.borrow().as_slice(),
        ["https://desk.ts.net:7443"]
    );
    e.model.copy_url();
    let delays = e.sched.fire_all();
    assert_eq!(delays, vec![Duration::from_millis(1600); 2]);
    assert!(!e.model.copied());
}

#[test]
fn stale_copy_reset_is_ignored() {
    let e = env_with(base_snapshot());
    e.model.copy_url();
    let first: Vec<_> = e.sched.queue.borrow_mut().drain(..).collect();
    e.model.copy_url();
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
    e.model.copy_url();
    e.model.copy_direct_url();
    assert!(e.fake.clipboard.borrow().is_empty());
    assert!(!e.model.copied() && !e.model.direct_copied());
}

#[test]
fn copy_direct_and_peer_url() {
    let e = env_with(base_snapshot());
    e.model.copy_direct_url();
    assert!(e.model.direct_copied());
    let p = peer("p1", true);
    e.model.copy_peer_url(&p);
    assert_eq!(e.model.copied_peer_id().as_deref(), Some("p1"));
    let delays = e.sched.fire_all();
    assert_eq!(
        delays,
        vec![Duration::from_millis(1600), Duration::from_millis(1500)]
    );
    assert!(!e.model.direct_copied());
    assert!(e.model.copied_peer_id().is_none());
    let mut no_url = peer("p2", true);
    no_url.url = None;
    e.model.copy_peer_url(&no_url);
    assert!(e.model.copied_peer_id().is_none());
}

#[test]
fn ai_prompts_have_context_and_status() {
    let mut snap = base_snapshot();
    snap.network_error = Some("boom".into());
    snap.direct_error = Some("Port in use".into());
    let e = env_with(snap);
    e.model.copy_troubleshooting_for_ai(AiCopyTarget::Tailscale);
    e.model.copy_troubleshooting_for_ai(AiCopyTarget::Direct);
    e.model.copy_troubleshooting_for_ai(AiCopyTarget::Discovery);
    let prompts = e.fake.prompts.borrow().clone();
    assert_eq!(
        prompts[0],
        (
            "Tailscale host setup".into(),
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
    assert_eq!(e.model.ai_copied_target(), Some(AiCopyTarget::Direct));
    let delays = e.sched.fire_all();
    assert_eq!(delays, vec![Duration::from_secs(2); 2]);
    assert_eq!(e.model.ai_copied_target(), None);
}

#[test]
fn direct_toggle_coalesces_and_refreshes() {
    let e = env_with(base_snapshot());
    e.model.set_direct_enabled(false);
    assert!(!e.model.direct_enabled());
    e.model.set_direct_enabled(true);
    e.model.set_direct_enabled(false);
    assert_eq!(e.fake.direct_calls.borrow().len(), 1);
    let (change, done) = e.fake.direct_calls.borrow_mut().remove(0);
    assert_eq!(change, DirectChange::Enabled(false));
    e.fake.snap.borrow_mut().direct_config = DirectConfig {
        enabled: false,
        port: 7500,
        token: "new".into(),
    };
    done(Ok(()));
    assert_eq!(e.model.direct_port(), 7500);
    assert_eq!(e.model.direct_token(), "new");
    let (change, done) = e.fake.direct_calls.borrow_mut().remove(0);
    assert_eq!(
        change,
        DirectChange::Enabled(false),
        "only the last desired value runs"
    );
    assert!(
        !e.model.direct_enabled(),
        "in-flight value is kept over the snapshot"
    );
    done(Err("bind failed".into()));
    assert_eq!(
        e.model.direct_error(),
        None,
        "refresh_local after the loop reads the host error"
    );
    assert!(e.fake.direct_calls.borrow().is_empty());
}

#[test]
fn direct_error_is_shown_until_refresh() {
    let e = env_with(base_snapshot());
    e.model.set_direct_enabled(true);
    let (_, done) = e.fake.direct_calls.borrow_mut().remove(0);
    e.fake.snap.borrow_mut().direct_error = Some("bind failed".into());
    done(Err("bind failed".into()));
    assert_eq!(e.model.direct_error().as_deref(), Some("bind failed"));
}

#[test]
fn set_direct_port_reports_error() {
    let e = env_with(base_snapshot());
    let got = Rc::new(RefCell::new(None));
    let g = got.clone();
    e.model
        .set_direct_port(9000, Box::new(move |r| *g.borrow_mut() = Some(r)));
    let (change, done) = e.fake.direct_calls.borrow_mut().remove(0);
    assert_eq!(change, DirectChange::Port(9000));
    done(Err("in use".into()));
    assert_eq!(*got.borrow(), Some(Some("in use".to_string())));
    e.model.rotate_direct_token();
    let (change, _) = e.fake.direct_calls.borrow_mut().remove(0);
    assert_eq!(change, DirectChange::RotateToken);
}

#[test]
fn refresh_peers_syncs_then_discovers() {
    let e = env_with(base_snapshot());
    e.model.refresh_peers(false, false);
    assert!(e.model.discovering());
    e.model.refresh_peers(false, false);
    assert_eq!(
        e.fake.sync_done.borrow().len(),
        1,
        "second refresh ignored while in flight"
    );
    let done = e.fake.sync_done.borrow_mut().remove(0);
    done(());
    let (partial, done) = e.fake.discover.borrow_mut().remove(0);
    let partial = partial.expect("partial callback when no peers yet");
    partial(vec![peer("a", true)]);
    assert_eq!(e.model.peers().len(), 1);
    partial(vec![peer("a", true)]);
    assert_eq!(
        e.fake.updated.borrow().as_slice(),
        [1],
        "not more peers: ignored"
    );
    done(Ok(vec![peer("a", true), peer("b", false)]));
    assert_eq!(e.model.peers().len(), 2);
    assert!(!e.model.discovering());
    assert_eq!(e.fake.updated.borrow().as_slice(), [1, 2]);

    e.model.refresh_peers(true, false);
    let (partial, done) = e.fake.discover.borrow_mut().remove(0);
    assert!(partial.is_none(), "peers already known: no partial updates");
    done(Err("timeout".into()));
    assert_eq!(e.model.discovery_error().as_deref(), Some("timeout"));
    assert_eq!(e.model.peers().len(), 2);
}

#[test]
fn refresh_peers_without_access_clears_peers() {
    let mut snap = base_snapshot();
    snap.network_error = Some("Connect to Tailscale.".into());
    let e = env_with(snap);
    e.model.set_peers(vec![peer("a", true)]);
    e.fake.access.set(false);
    e.model.refresh_peers(true, false);
    assert!(e.model.peers().is_empty());
    assert_eq!(
        e.model.discovery_error().as_deref(),
        Some("Connect to Tailscale.")
    );
    assert_eq!(e.fake.updated.borrow().last(), Some(&0));
    assert!(!e.model.discovering());
}

#[test]
fn background_refresh_skips_when_only_direct() {
    let e = env_with(base_snapshot());
    e.fake.access.set(false);
    e.model.refresh_peers(false, true);
    assert!(e.fake.sync_done.borrow().is_empty());
    assert!(!e.model.discovering());
}

#[test]
fn silent_retry_keeps_error_visible() {
    let mut snap = base_snapshot();
    snap.direct_config.enabled = false;
    let e = env_with(snap);
    e.model.set_discovery_error(Some("down".into()));
    e.model.refresh_peers(true, true);
    assert!(!e.model.discovering());
    assert_eq!(e.model.discovery_error().as_deref(), Some("down"));
    let (_, done) = e.fake.discover.borrow_mut().remove(0);
    done(Ok(vec![peer("a", true)]));
    assert_eq!(e.model.discovery_error(), None);
}

#[test]
fn viewing_changes_survive_a_running_discovery() {
    let e = env_with(base_snapshot());
    e.model.set_peers(vec![peer("a", true)]);
    e.model.refresh_peers(true, false);
    e.model.set_peer_viewing("a", true);
    assert!(e.model.peers()[0].viewing);
    let (_, done) = e.fake.discover.borrow_mut().remove(0);
    done(Ok(vec![peer("a", true), peer("b", true)]));
    let peers = e.model.peers();
    assert!(peers[0].viewing, "update made after discovery started wins");
    assert!(!peers[1].viewing);
}

#[test]
fn reconcile_viewing_rules() {
    let mut updates = HashMap::new();
    updates.insert("a".to_string(), (true, 3));
    updates.insert("b".to_string(), (true, 1));
    let found = vec![peer("a", true), peer("b", true)];
    let out = reconcile_viewing(found.clone(), 2, 3, &updates);
    assert!(out[0].viewing);
    assert!(!out[1].viewing, "older update ignored");
    let out = reconcile_viewing(found, 3, 3, &updates);
    assert!(!out[0].viewing, "no new epoch: unchanged");
}

#[test]
fn refresh_viewing_peers_probes_viewed_peers() {
    let e = env_with(base_snapshot());
    let mut a = peer("a", true);
    a.viewing = true;
    let mut b = peer("b", true);
    b.viewing = true;
    e.model.set_peers(vec![a, b, peer("c", true)]);
    e.model.set_connecting_peer_ids(vec!["b".into()]);
    e.model.refresh_viewing_peers();
    let probes: Vec<_> = e.fake.probes.borrow_mut().drain(..).collect();
    assert_eq!(probes.len(), 2);
    for (_, done) in probes {
        done(Some(false));
    }
    let peers = e.model.peers();
    assert!(!peers[0].viewing);
    assert!(peers[1].viewing, "connecting peers are not overwritten");
}

#[test]
fn connect_skips_peers_being_opened() {
    let e = env_with(base_snapshot());
    let p = peer("a", true);
    e.model.connect(&p);
    e.model.set_connecting_peer_ids(vec!["a".into()]);
    e.model.connect(&p);
    assert_eq!(e.fake.opened.borrow().as_slice(), ["a"]);
}

#[test]
fn incoming_peers_come_from_backend() {
    let e = env_with(base_snapshot());
    e.fake.controlled.borrow_mut().push("b".into());
    e.model.set_peers(vec![peer("a", true), peer("b", true)]);
    let s = e.model.make_state();
    assert!(s.incoming_peer_ids.contains("b") && !s.incoming_peer_ids.contains("a"));
    assert!(e.model.is_controlled("b"));
}

fn lan_peer(id: &str) -> DesktopPeer {
    let mut p = peer(id, false);
    p.lan = vec![LanInterface {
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
    AppLanguage::shared().set_override_code(Some("en"));
    let e = env_with(base_snapshot());
    let p = lan_peer("w");
    e.model.wake(&p);
    e.model.wake(&p);
    assert_eq!(e.fake.wake_calls.borrow().len(), 1);
    assert_eq!(e.model.waking_peer_ids(), vec!["w".to_string()]);
    let done = e.fake.wake_calls.borrow_mut().remove(0);
    done(Ok("mini".into()));
    assert!(e.model.waking_peer_ids().is_empty());
    let fb = e.model.peer_wake_feedback()["w"].clone();
    assert_eq!(fb.message, "Wake packet sent via mini");
    assert!(!fb.is_error);
    let delays = e.sched.fire_all();
    assert_eq!(delays, vec![Duration::from_secs(4)]);
    assert!(e.model.peer_wake_feedback().is_empty());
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
    let fb = e.model.peer_wake_feedback()["w"].clone();
    assert_eq!(fb.message, "No LAN relay");
    assert!(fb.is_error);
    assert!(fb.detail.unwrap().starts_with("no online"));

    e.model.wake(&p);
    assert!(
        e.model.peer_wake_feedback().is_empty(),
        "new wake clears feedback"
    );
    let done = e.fake.wake_calls.borrow_mut().remove(0);
    done(Err(String::new()));
    let fb = e.model.peer_wake_feedback()["w"].clone();
    assert_eq!(fb.message, "Wake failed");
    assert_eq!(fb.detail, None);
    let delays = e.sched.fire_all();
    assert_eq!(delays, vec![Duration::from_secs(5), Duration::from_secs(5)]);
    assert!(e.model.peer_wake_feedback().is_empty());
}

#[test]
fn wake_requires_offline_peer_with_lan() {
    let e = env_with(base_snapshot());
    e.model.wake(&peer("x", false));
    let mut online = lan_peer("y");
    online.available = true;
    e.model.wake(&online);
    assert!(e.fake.wake_calls.borrow().is_empty());
}

#[test]
fn permissions_and_login_item_refresh_state() {
    let e = env_with(base_snapshot());
    e.model.request_permission("screen");
    assert_eq!(e.fake.permissions.borrow().as_slice(), ["screen"]);
    e.model.set_launch_at_login(true);
    assert!(e.model.launch_at_login());
    e.model.set_lock_screen_access(true);
    assert!(!e.model.lock_screen_access());
}
