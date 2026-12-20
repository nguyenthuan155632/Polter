//! Host route tests (wake, drop-target, status, update, offer validation, displays) on test
//! doubles, plus the hub view model driven by the live backend adapter. Nothing here touches the
//! real pasteboard, displays, Tailscale or the network beyond loopback.

mod common;

use std::collections::HashMap;

use common::*;

fn wake(f: &HostFixture, body: &str, direct: bool) -> u16 {
    let mut req = host_request("POST", "/api/wake", body);
    req.direct = direct;
    req.local = !direct;
    f.host.handle(req).status
}

#[test]
fn wake_endpoint_rejects_direct_network_and_invalid_input() {
    let f = host_fixture("wake");
    assert_eq!(wake(&f, r#"{"mac":"AA:BB:CC:DD:EE:01"}"#, true), 403);
    assert_eq!(wake(&f, r#"{"mac":"AA-BB-CC-DD-EE-01"}"#, false), 400);
    assert_eq!(
        wake(
            &f,
            r#"{"mac":"AA:BB:CC:DD:EE:01","broadcast":"127.0.0.1"}"#,
            false
        ),
        400
    );
    assert_eq!(
        wake(
            &f,
            r#"{"mac":"AA:BB:CC:DD:EE:01","broadcast":"8.8.8.8"}"#,
            false
        ),
        400
    );
}

#[test]
fn drop_target_endpoint_validates_coords_and_returns_payload() {
    let f = host_fixture("drop");
    let mut missing = host_request("GET", "/api/drop-target", "");
    missing.query = HashMap::from([("x".to_string(), "0.5".to_string())]);
    let response = f.host.handle(missing);
    assert_eq!(response.status, 400);
    assert_eq!(
        body_json(&response).str("error"),
        Some("x and y must be finite numbers.")
    );
    let mut nan = host_request("GET", "/api/drop-target", "");
    nan.query = HashMap::from([
        ("x".to_string(), "nan".to_string()),
        ("y".to_string(), "0.5".to_string()),
    ]);
    assert_eq!(f.host.handle(nan).status, 400);
    assert_eq!(
        f.host
            .handle(host_request("POST", "/api/drop-target", r#"{"x":0.5}"#))
            .status,
        400
    );
}

/// The OK paths use a test double for the probe, so they run headless. The live accessibility probe itself is only exercised by a live run.
#[test]
fn drop_target_ok_paths_use_the_probe() {
    let f = host_fixture("drop-ok");
    let mut ok = host_request("GET", "/api/drop-target", "");
    ok.query = HashMap::from([
        ("x".to_string(), "0.5".to_string()),
        ("y".to_string(), "0.5".to_string()),
    ]);
    let response = f.host.handle(ok);
    assert_eq!(response.status, 200);
    let json = body_json(&response);
    assert!(["folder", "desktop", "app", "downloads"].contains(&json.str("kind").unwrap()));
    assert!(json.str("label").is_some());
    let paste = if cfg!(target_os = "macos") {
        "⌘V"
    } else {
        "Ctrl+V"
    };
    assert_eq!(json.str("pasteShortcut"), Some(paste));
    let post = f.host.handle(host_request(
        "POST",
        "/api/drop-target",
        r#"{"x":0.25,"y":0.75}"#,
    ));
    assert_eq!(post.status, 200);
    let probes = f.probes.lock().unwrap().clone();
    assert_eq!(probes, [(0.5, 0.5, 1), (0.25, 0.75, 1)]);
}

#[test]
fn status_reports_host_state_without_tailscale() {
    let f = host_fixture("status");
    f.host
        .set_tailnet_problem(Some("Set up Tailscale to continue.".into()));
    let response = f.host.handle(host_request("GET", "/api/status", ""));
    assert_eq!(response.status, 200);
    let json = body_json(&response);
    assert_eq!(json.str("name"), Some("Test Mac"));
    let platform = if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    assert_eq!(json.str("platform"), Some(platform));
    assert_eq!(
        json.str("networkError"),
        Some("Set up Tailscale to continue.")
    );
    assert_eq!(json.bool("screenRecording"), Some(true));
    assert_eq!(json.bool("accessibility"), Some(false));
    assert_eq!(json.int("connections"), Some(0));
    assert_eq!(json.bool("localSettings"), Some(true));
    let update = json.object("update").unwrap();
    assert_eq!(update.str("current"), Some("9.9.9"));
    assert_eq!(update.str("state"), Some("idle"));
    let displays = json.array("displays").unwrap();
    assert_eq!(displays.len(), 1);
}

#[test]
fn status_never_carries_the_screen_sharing_token() {
    let f = host_fixture("status-secret");
    let store = polter_net::settings::SettingsStore::new(f.root.join("settings.json"));
    store
        .set_portal_restore_token(Some("portal-secret-0123"))
        .unwrap();
    for (local, direct) in [(true, false), (false, false), (false, true)] {
        let mut req = host_request("GET", "/api/status", "");
        req.local = local;
        req.direct = direct;
        let response = f.host.handle(req);
        assert_eq!(response.status, 200);
        assert!(!String::from_utf8_lossy(&response.body).contains("portal-secret"));
    }
}

#[test]
fn start_at_login_changes_only_from_this_computer() {
    let f = host_fixture("autostart");
    let call = |method: &str, body: &str, local: bool, direct: bool| {
        let mut req = host_request(method, "/api/autostart", body);
        req.local = local;
        req.direct = direct;
        f.host.handle(req)
    };
    let read = call("GET", "", true, false);
    assert_eq!(read.status, 200);
    assert_eq!(
        String::from_utf8_lossy(&read.body),
        r#"{"enabled":false,"available":true}"#
    );
    let on = call("POST", r#"{"enabled":true}"#, true, false);
    assert_eq!(on.status, 200);
    assert_eq!(body_json(&on).bool("enabled"), Some(true));
    assert!(f.login.lock().unwrap().0);
    let status = body_json(&f.host.handle(host_request("GET", "/api/status", "")));
    assert_eq!(status.bool("launchAtLogin"), Some(true));
    // Over the tailnet or the Direct Network: refused, and nothing changes.
    for (local, direct) in [(false, false), (false, true)] {
        for method in ["GET", "POST"] {
            let refused = call(method, r#"{"enabled":false}"#, local, direct);
            assert_eq!(refused.status, 403, "{method} direct={direct}");
        }
    }
    assert!(f.login.lock().unwrap().0);
    assert_eq!(call("POST", r#"{"enabled":"no"}"#, true, false).status, 400);
    assert_eq!(call("POST", "{}", true, false).status, 400);
    // No user service: the state is read, and a change is refused with the reason.
    f.login.lock().unwrap().1 = Some("the polter.service user service is not installed".into());
    let unavailable = body_json(&call("GET", "", true, false));
    assert_eq!(unavailable.bool("available"), Some(false));
    assert_eq!(
        unavailable.str("reason"),
        Some("the polter.service user service is not installed")
    );
    let refused = call("POST", r#"{"enabled":false}"#, true, false);
    assert_eq!(refused.status, 409);
    assert_eq!(
        body_json(&refused).str("error"),
        Some("the polter.service user service is not installed")
    );
    assert!(f.login.lock().unwrap().0);
}

#[test]
fn update_routes_answer_as_when_no_update_exists() {
    let f = host_fixture("update");
    let check = f.host.handle(host_request("POST", "/api/update/check", ""));
    assert_eq!(check.status, 200);
    assert_eq!(
        String::from_utf8(check.body.clone()).unwrap(),
        r#"{"ok":true,"update":{"current":"9.9.9","state":"idle"}}"#
    );
    let mut remote = host_request("POST", "/api/update/check", "");
    remote.local = false;
    assert_eq!(f.host.handle(remote).status, 403);
    let install = f
        .host
        .handle(host_request("POST", "/api/update/install", ""));
    assert_eq!(install.status, 409);
    assert_eq!(
        body_json(&install).str("error"),
        Some("There is no update to install.")
    );
}

#[test]
fn offer_validates_payload_display_and_frame_rate() {
    let f = host_fixture("offer");
    let invalid = f.host.handle(host_request("POST", "/api/offer", "{}"));
    assert_eq!(invalid.status, 400);
    assert_eq!(
        body_json(&invalid).str("error"),
        Some("The offer could not be read.")
    );
    let unknown = f.host.handle(host_request(
        "POST",
        "/api/offer",
        r#"{"sdp":"v=0","displayID":"nope","fps":60,"audio":false}"#,
    ));
    assert_eq!(unknown.status, 404);
    let rate = f.host.handle(host_request(
        "POST",
        "/api/offer",
        r#"{"sdp":"v=0","displayID":"main","fps":7,"audio":false}"#,
    ));
    assert_eq!(rate.status, 400);
    assert_eq!(
        body_json(&rate).str("error"),
        Some("That frame rate is not supported.")
    );
    let status = body_json(&f.host.handle(host_request("GET", "/api/status", "")));
    assert_eq!(
        status.str("lastSessionError"),
        Some("That frame rate is not supported.")
    );
}

#[test]
fn virtual_display_create_and_delete_run_on_the_main_executor() {
    let f = host_fixture("displays");
    let small = f.host.handle(host_request(
        "POST",
        "/api/displays",
        r#"{"width":100,"height":100,"hiDPI":false}"#,
    ));
    assert_eq!(small.status, 400);
    let created = f.host.handle(host_request(
        "POST",
        "/api/displays",
        r#"{"width":1920,"height":1080,"hiDPI":true}"#,
    ));
    assert_eq!(created.status, 200);
    assert_eq!(body_json(&created).str("id"), Some("virt-9"));
    let missing = f
        .host
        .handle(host_request("DELETE", "/api/displays/main-1", ""));
    assert_eq!(missing.status, 404);
    let deleted = f
        .host
        .handle(host_request("DELETE", "/api/displays/virt-9", ""));
    assert_eq!(deleted.status, 200);
    let calls = f.display_calls.lock().unwrap().clone();
    assert!(calls.contains(&"ensure_virtual 1920x1080 true".to_string()));
    assert!(calls.contains(&"drop_virtual".to_string()));
}

#[test]
fn unknown_route_is_not_found() {
    let f = host_fixture("unknown");
    let response = f.host.handle(host_request("GET", "/api/nope", ""));
    assert_eq!(response.status, 404);
}

// MARK: Hub view model with the live backend adapter

/// The hub window's view model on the live backend adapter (macOS only: Linux has no window).
#[cfg(target_os = "macos")]
mod hub {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::time::Duration;

    use super::common::*;
    use polter_app::backend::{AppBackend, BackendHooks};
    use polter_ui::{HomeModel, Scheduler};

    struct NoScheduler;

    impl Scheduler for NoScheduler {
        fn after(&self, _delay: Duration, _f: Box<dyn FnOnce()>) {}
    }

    struct Hub {
        model: Rc<HomeModel>,
        sync_calls: Rc<Cell<u32>>,
        saw_discovering_during_sync: Rc<Cell<bool>>,
        saw_nil_error_during_sync: Rc<Cell<bool>>,
        _fixture: HostFixture,
    }

    fn hub(tag: &str) -> Hub {
        let fixture = host_fixture(tag);
        fixture.host.set_access(None);
        fixture
            .host
            .set_tailnet_problem(Some("Set up Tailscale to continue.".into()));
        let sync_calls = Rc::new(Cell::new(0));
        let saw_discovering = Rc::new(Cell::new(false));
        let saw_nil_error = Rc::new(Cell::new(false));
        let model_ref: Rc<RefCell<Option<Rc<HomeModel>>>> = Rc::default();
        let (calls, discovering, nil_error, slot) = (
            sync_calls.clone(),
            saw_discovering.clone(),
            saw_nil_error.clone(),
            model_ref.clone(),
        );
        let hooks = BackendHooks {
            sync_tailnet: Box::new(move |done| {
                calls.set(calls.get() + 1);
                if let Some(model) = slot.borrow().as_ref() {
                    if model.discovering() {
                        discovering.set(true);
                    }
                    if model.scan_problem().is_none() {
                        nil_error.set(true);
                    }
                }
                done(());
            }),
            open_machine: Box::new(|_| {}),
            machines_changed: Box::new(|_| {}),
            recent_names: Box::new(HashMap::new),
        };
        let backend = Rc::new(AppBackend::new(fixture.host.clone(), hooks, None));
        let model = HomeModel::with_test_mode(backend, Rc::new(NoScheduler), false);
        *model_ref.borrow_mut() = Some(model.clone());
        Hub {
            model,
            sync_calls,
            saw_discovering_during_sync: saw_discovering,
            saw_nil_error_during_sync: saw_nil_error,
            _fixture: fixture,
        }
    }

    #[test]
    fn refresh_peers_background_skips_sync_in_direct_only_mode() {
        let h = hub("hub-direct");
        h.model.store_gate_on(true);
        h.model
            .set_scan_problem(Some("Set up Tailscale to continue.".into()));
        let changes: Rc<RefCell<Vec<bool>>> = Rc::default();
        let seen = changes.clone();
        h.model.set_state_sink(Some(Rc::new(move |state| {
            seen.borrow_mut().push(state.discovering)
        })));
        h.model.rescan_machines(false, true);
        assert_eq!(h.sync_calls.get(), 0);
        assert!(!h.model.discovering());
        assert!(changes.borrow().is_empty());
        assert_eq!(
            h.model.scan_problem().as_deref(),
            Some("Set up Tailscale to continue.")
        );
    }

    #[test]
    fn refresh_peers_background_preserves_discovery_error_without_flicker() {
        let h = hub("hub-background");
        h.model.store_gate_on(false);
        h.model
            .set_scan_problem(Some("Set up Tailscale to continue.".into()));
        let change_count = Rc::new(Cell::new(0));
        let saw_discovering = Rc::new(Cell::new(false));
        let (count, discovering) = (change_count.clone(), saw_discovering.clone());
        h.model.set_state_sink(Some(Rc::new(move |state| {
            count.set(count.get() + 1);
            if state.discovering {
                discovering.set(true);
            }
        })));
        h.model.rescan_machines(false, true);
        assert_eq!(h.sync_calls.get(), 1);
        assert!(!saw_discovering.get());
        assert!(!h.saw_discovering_during_sync.get());
        assert!(!h.saw_nil_error_during_sync.get());
        assert!(!h.model.discovering());
        assert_eq!(
            h.model.scan_problem().as_deref(),
            Some("Set up Tailscale to continue.")
        );
        assert_eq!(change_count.get(), 0);
    }

    #[test]
    fn refresh_peers_manual_still_syncs_in_direct_only_mode() {
        let h = hub("hub-manual");
        h.model.store_gate_on(true);
        h.model.rescan_machines(false, false);
        assert_eq!(h.sync_calls.get(), 1);
        assert!(h.saw_discovering_during_sync.get());
        assert!(!h.model.discovering());
        assert_eq!(
            h.model.scan_problem().as_deref(),
            Some("Set up Tailscale to continue.")
        );
    }
}

/// Windows for the window sharing routes: two windows on display 1, nothing ever moved.
struct TableWindows(Vec<polter_app::window::WindowInfo>);

impl polter_app::window::WindowSystem for TableWindows {
    fn list(&self) -> Vec<polter_app::window::WindowInfo> {
        self.0.clone()
    }
    fn window(&self, id: u32) -> Option<polter_app::window::WindowInfo> {
        self.0.iter().find(|w| w.id == id).cloned()
    }
    fn visible_area(&self, _display: u32) -> Option<polter_app::window::Rect> {
        None
    }
    fn display_bounds(&self, _display: u32) -> Option<polter_app::window::Rect> {
        Some(polter_app::window::Rect::new(0.0, 0.0, 1512.0, 982.0))
    }
    fn can_arrange(&self) -> bool {
        false
    }
    fn is_full_screen(&self, _window: &polter_app::window::WindowInfo) -> bool {
        false
    }
    fn set_frame(
        &self,
        _window: &polter_app::window::WindowInfo,
        _frame: polter_app::window::Rect,
    ) -> Option<polter_app::window::Rect> {
        None
    }
    fn front_window(&self) -> Option<(u32, i32, polter_app::window::Rect)> {
        None
    }
    fn raise(&self, _window: &polter_app::window::WindowInfo) -> bool {
        false
    }
    fn app_id(&self, window: &polter_app::window::WindowInfo) -> Option<String> {
        (window.app == "Ghostty").then(|| "com.mitchellh.ghostty".to_string())
    }
}

fn window_fixture(tag: &str) -> HostFixture {
    host_fixture_with(tag, Some(table_windows()))
}

/// Ghostty (123) in front of Notes (77), both on display 1.
fn table_windows() -> std::sync::Arc<dyn polter_app::window::WindowSystem> {
    use polter_app::window::{Rect, WindowInfo};
    let window = |id: u32, app: &str, title: &str| WindowInfo {
        id,
        pid: 500 + id as i32,
        app: app.into(),
        title: title.into(),
        frame: Rect::new(100.0, 50.0, 1200.4, 799.6),
        display: 1,
        on_screen: true,
    };
    std::sync::Arc::new(TableWindows(vec![
        window(123, "Ghostty", "~/work"),
        window(77, "Notes", "<b>list</b>"),
    ]))
}

#[test]
fn window_sharing_is_reported_and_absent_without_a_window_system() {
    let f = host_fixture("windows-off");
    let status = body_json(&f.host.handle(host_request("GET", "/api/status", "")));
    assert_eq!(status.bool("windowSharing"), Some(false));
    assert_eq!(
        f.host
            .handle(host_request("GET", "/api/windows", ""))
            .status,
        404
    );
    let display = f.host.handle(host_request(
        "POST",
        "/api/sessions/S1/display",
        r#"{"windowId":"123","displayId":"main-1"}"#,
    ));
    assert_eq!(display.status, 404);

    let f = window_fixture("windows-on");
    let status = body_json(&f.host.handle(host_request("GET", "/api/status", "")));
    assert_eq!(status.bool("windowSharing"), Some(true));
}

/// Displays that log what the privacy screen did to them.
#[derive(Default)]
struct LoggedPanel(std::sync::Mutex<Vec<&'static str>>);

impl polter_app::privacy::Blackout for LoggedPanel {
    fn black_out(&self) {
        self.0.lock().unwrap().push("dark");
    }
    fn light_up(&self) {
        self.0.lock().unwrap().push("light");
    }
    fn covered(&self) -> bool {
        false
    }
}

#[test]
fn the_privacy_screen_is_offered_only_where_the_displays_can_be_blacked_out() {
    let f = host_fixture("privacy-off");
    let status = body_json(&f.host.handle(host_request("GET", "/api/status", "")));
    assert_eq!(status.bool("privacyScreen"), Some(false));
    let refused = f.host.handle(host_request(
        "POST",
        "/api/sessions/S1/privacy",
        r#"{"on":true}"#,
    ));
    assert_eq!(refused.status, 404);
    assert_eq!(
        body_json(&refused).str("error"),
        Some("This computer cannot hide its screen.")
    );

    let panel = std::sync::Arc::new(LoggedPanel::default());
    let f = host_fixture_blackout("privacy-on", panel.clone());
    let status = body_json(&f.host.handle(host_request("GET", "/api/status", "")));
    assert_eq!(status.bool("privacyScreen"), Some(true));
}

#[test]
fn the_privacy_screen_needs_a_live_session_and_a_clear_choice() {
    let panel = std::sync::Arc::new(LoggedPanel::default());
    let f = host_fixture_blackout("privacy-calls", panel.clone());
    let ended = f.host.handle(host_request(
        "POST",
        "/api/sessions/S1/privacy",
        r#"{"on":true}"#,
    ));
    assert_eq!(ended.status, 404);
    assert_eq!(
        body_json(&ended).str("error"),
        Some("The session has ended.")
    );
    let unclear = f.host.handle(host_request(
        "POST",
        "/api/sessions/S1/privacy",
        r#"{"on":"yes"}"#,
    ));
    assert_eq!(unclear.status, 400);
    // Quitting with nothing dark leaves the displays alone.
    f.host.lift_privacy_screen();
    assert!(panel.0.lock().unwrap().is_empty());
}

#[test]
fn windows_are_listed_front_to_back_with_their_display() {
    let f = window_fixture("windows-list");
    let response = f.host.handle(host_request("GET", "/api/windows", ""));
    assert_eq!(response.status, 200);
    let json = body_json(&response);
    let rows = json.object_array("windows").unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].str("id"), Some("123"));
    assert_eq!(rows[0].str("app"), Some("Ghostty"));
    assert_eq!(rows[0].str("title"), Some("~/work"));
    assert_eq!(rows[0].int("width"), Some(1200));
    assert_eq!(rows[0].int("height"), Some(800));
    assert_eq!(rows[0].str("displayId"), Some("main-1"));
    assert_eq!(rows[0].str("appId"), Some("com.mitchellh.ghostty"));
    assert_eq!(rows[1].str("id"), Some("77"));
    // An app without a known identity is listed without one.
    assert_eq!(rows[1].str("app"), Some("Notes"));
    assert!(!rows[1].contains_key("appId"));
}

#[test]
fn switching_a_gone_session_or_to_an_unknown_window_is_refused() {
    let f = window_fixture("windows-switch");
    let ended = f.host.handle(host_request(
        "POST",
        "/api/sessions/S1/display",
        r#"{"windowId":"123","windowFit":{"width":844,"height":390}}"#,
    ));
    assert_eq!(ended.status, 404);
    assert_eq!(
        body_json(&ended).str("error"),
        Some("The session has ended.")
    );
    let bad_rate = f.host.handle(host_request(
        "POST",
        "/api/sessions/S1/display",
        r#"{"windowId":"123","fps":7}"#,
    ));
    assert_eq!(bad_rate.status, 400);
}

#[test]
fn drop_points_follow_a_window_only_while_it_is_shared() {
    let f = window_fixture("windows-drop");
    // No session shares window 123: the point stays relative to the display, as before.
    let response = f.host.handle(host_request(
        "POST",
        "/api/drop-target",
        r#"{"x":0.25,"y":0.75,"windowId":123}"#,
    ));
    assert_eq!(response.status, 200);
    let mut get = host_request("GET", "/api/drop-target", "");
    get.query = HashMap::from([
        ("x".to_string(), "0.5".to_string()),
        ("y".to_string(), "0.5".to_string()),
        ("windowId".to_string(), "999".to_string()),
    ]);
    assert_eq!(f.host.handle(get).status, 200);
    let probes = f.probes.lock().unwrap().clone();
    assert_eq!(probes, [(0.25, 0.75, 1), (0.5, 0.5, 1)]);
}

/// Stills for the thumbnail routes: answers `jpeg:<window>@<width>`, or what `result` says.
#[derive(Default)]
struct FakeCamera {
    asked: std::sync::Mutex<Vec<(u32, u32)>>,
    result: Option<polter_app::thumbnail::StillError>,
    delay: std::time::Duration,
}

impl polter_app::thumbnail::StillCamera for FakeCamera {
    fn capture(
        &self,
        window: u32,
        width: u32,
    ) -> Result<Vec<u8>, polter_app::thumbnail::StillError> {
        self.asked.lock().unwrap().push((window, width));
        std::thread::sleep(self.delay);
        match &self.result {
            Some(error) => Err(error.clone()),
            None => Ok(format!("jpeg:{window}@{width}").into_bytes()),
        }
    }
}

fn still_fixture(
    tag: &str,
    camera: FakeCamera,
    screen_recording: bool,
) -> (HostFixture, std::sync::Arc<FakeCamera>) {
    let camera = std::sync::Arc::new(camera);
    let f = host_fixture_stills(
        tag,
        Some(table_windows()),
        Some(camera.clone()),
        screen_recording,
    );
    (f, camera)
}

fn thumbnail(f: &HostFixture, path: &str, width: Option<&str>) -> polter_http::Response {
    let mut req = host_request("GET", path, "");
    if let Some(width) = width {
        req.query = HashMap::from([("width".to_string(), width.to_string())]);
    }
    f.host.handle(req)
}

#[test]
fn window_stills_are_offered_only_with_a_camera_and_window_sharing() {
    let (f, _) = still_fixture("stills-status", FakeCamera::default(), true);
    let status = body_json(&f.host.handle(host_request("GET", "/api/status", "")));
    assert_eq!(status.bool("windowThumbnails"), Some(true));

    let f = window_fixture("stills-none");
    let status = body_json(&f.host.handle(host_request("GET", "/api/status", "")));
    assert!(!status.contains_key("windowThumbnails"));
    assert_eq!(
        thumbnail(&f, "/api/windows/123/thumbnail", None).status,
        404
    );

    let camera: std::sync::Arc<dyn polter_app::thumbnail::StillCamera> =
        std::sync::Arc::new(FakeCamera::default());
    let f = host_fixture_stills("stills-no-windows", None, Some(camera), true);
    let status = body_json(&f.host.handle(host_request("GET", "/api/status", "")));
    assert!(!status.contains_key("windowThumbnails"));
}

#[test]
fn a_window_still_is_a_jpeg_at_the_asked_width_never_stored() {
    let (f, camera) = still_fixture("stills-ok", FakeCamera::default(), true);
    let response = thumbnail(&f, "/api/windows/123/thumbnail", None);
    assert_eq!(response.status, 200);
    assert_eq!(response.header("content-type"), Some("image/jpeg"));
    assert_eq!(response.header("cache-control"), Some("no-store"));
    assert_eq!(response.body, b"jpeg:123@360");
    for (asked, width) in [("50", 120), ("9999", 640), ("480", 480), ("x", 360)] {
        let response = thumbnail(&f, "/api/windows/77/thumbnail", Some(asked));
        assert_eq!(response.status, 200);
        assert_eq!(response.body, format!("jpeg:77@{width}").into_bytes());
    }
    assert_eq!(
        *camera.asked.lock().unwrap(),
        [(123, 360), (77, 120), (77, 640), (77, 480), (77, 360)]
    );
    // Repeats within a moment are answered from memory.
    assert_eq!(
        thumbnail(&f, "/api/windows/123/thumbnail", None).status,
        200
    );
    assert_eq!(camera.asked.lock().unwrap().len(), 5);
}

#[test]
fn only_listed_windows_are_pictured() {
    let (f, camera) = still_fixture("stills-404", FakeCamera::default(), true);
    for path in [
        "/api/windows/999/thumbnail",
        "/api/windows/abc/thumbnail",
        "/api/windows//thumbnail",
        "/api/windows/123/4/thumbnail",
    ] {
        assert_eq!(thumbnail(&f, path, None).status, 404, "{path}");
    }
    let post = f
        .host
        .handle(host_request("POST", "/api/windows/123/thumbnail", ""));
    assert_eq!(post.status, 404);
    assert!(camera.asked.lock().unwrap().is_empty());

    let gone = FakeCamera {
        result: Some(polter_app::thumbnail::StillError::Gone),
        ..FakeCamera::default()
    };
    let (f, _) = still_fixture("stills-gone", gone, true);
    assert_eq!(
        thumbnail(&f, "/api/windows/123/thumbnail", None).status,
        404
    );
}

#[test]
fn no_still_without_screen_recording_or_in_time_is_503() {
    let (f, camera) = still_fixture("stills-denied", FakeCamera::default(), false);
    let response = thumbnail(&f, "/api/windows/123/thumbnail", None);
    assert_eq!(response.status, 503);
    assert!(body_json(&response).str("error").is_some());
    assert!(camera.asked.lock().unwrap().is_empty());

    let failing = FakeCamera {
        result: Some(polter_app::thumbnail::StillError::Unavailable),
        ..FakeCamera::default()
    };
    let (f, _) = still_fixture("stills-failing", failing, true);
    assert_eq!(
        thumbnail(&f, "/api/windows/123/thumbnail", None).status,
        503
    );

    let slow = FakeCamera {
        delay: std::time::Duration::from_millis(2500),
        ..FakeCamera::default()
    };
    let (f, _) = still_fixture("stills-slow", slow, true);
    let started = std::time::Instant::now();
    assert_eq!(
        thumbnail(&f, "/api/windows/123/thumbnail", None).status,
        503
    );
    let took = started.elapsed();
    assert!(took >= polter_app::thumbnail::STILL_WAIT, "{took:?}");
    assert!(took < std::time::Duration::from_millis(2300), "{took:?}");
}

#[test]
fn start_at_login_is_refused_over_the_direct_network_listener() {
    let f = host_fixture("autostart-wire");
    let handler = f.host.clone();
    let server = ServerFixture::serving("autostart-wire", std::sync::Arc::new(move |call| handler.handle(call)));
    let body = br#"{"enabled":true}"#;
    let origin = server.origin();
    let json = [("Content-Type", "application/json"), ("Origin", origin.as_str())];
    let changed = server.request("/api/autostart", "POST", &json, body);
    assert_eq!(changed.status, 200, "{}", changed.text());
    assert_eq!(changed.json().bool("enabled"), Some(true));
    let port = unused_port();
    server.direct(port);
    let cookie = format!("polter_direct={SECRET}");
    let direct_origin = format!("http://127.0.0.1:{port}");
    for (method, payload) in [("GET", &b""[..]), ("POST", &br#"{"enabled":false}"#[..])] {
        let refused = request_on(
            port,
            "/api/autostart",
            method,
            &[
                ("Cookie", cookie.as_str()),
                ("Content-Type", "application/json"),
                ("Origin", direct_origin.as_str()),
            ],
            payload,
        )
        .unwrap();
        assert_eq!(refused.status, 403, "{method}: {}", refused.text());
    }
    assert!(f.login.lock().unwrap().0);
}
