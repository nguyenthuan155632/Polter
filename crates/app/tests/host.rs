//! Host route tests (wake, drop-target, status, update, offer validation, displays) on test
//! doubles, plus the hub view model driven by the live backend adapter. Nothing here touches the
//! real pasteboard, displays, Tailscale or the network beyond loopback.

mod common;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use common::*;
use polter_app::backend::{AppBackend, BackendHooks};
use polter_ui::{HubViewModel, Scheduler};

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
        Some("Supply finite x and y coordinates.")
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
    assert_eq!(json.str("pasteShortcut"), Some("⌘V"));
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
        .set_network_error(Some("Connect Tailscale to continue.".into()));
    let response = f.host.handle(host_request("GET", "/api/status", ""));
    assert_eq!(response.status, 200);
    let json = body_json(&response);
    assert_eq!(json.str("name"), Some("Test Mac"));
    assert_eq!(json.str("platform"), Some("macos"));
    assert_eq!(
        json.str("networkError"),
        Some("Connect Tailscale to continue.")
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
        Some("No update available.")
    );
}

#[test]
fn offer_validates_payload_display_and_frame_rate() {
    let f = host_fixture("offer");
    let invalid = f.host.handle(host_request("POST", "/api/offer", "{}"));
    assert_eq!(invalid.status, 400);
    assert_eq!(
        body_json(&invalid).str("error"),
        Some("Invalid offer payload.")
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
        Some("Unsupported frame rate.")
    );
    let status = body_json(&f.host.handle(host_request("GET", "/api/status", "")));
    assert_eq!(
        status.str("lastSessionError"),
        Some("Unsupported frame rate.")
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
    assert!(calls.contains(&"set_virtual 1920x1080 true".to_string()));
    assert!(calls.contains(&"remove_virtual".to_string()));
}

#[test]
fn unknown_route_is_not_found() {
    let f = host_fixture("unknown");
    let response = f.host.handle(host_request("GET", "/api/nope", ""));
    assert_eq!(response.status, 404);
}

// MARK: Hub view model with the live backend adapter

struct NoScheduler;

impl Scheduler for NoScheduler {
    fn after(&self, _delay: Duration, _f: Box<dyn FnOnce()>) {}
}

struct Hub {
    model: Rc<HubViewModel>,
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
        .set_network_error(Some("Connect Tailscale to continue.".into()));
    let sync_calls = Rc::new(Cell::new(0));
    let saw_discovering = Rc::new(Cell::new(false));
    let saw_nil_error = Rc::new(Cell::new(false));
    let model_ref: Rc<RefCell<Option<Rc<HubViewModel>>>> = Rc::default();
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
                if model.discovery_error().is_none() {
                    nil_error.set(true);
                }
            }
            done(());
        }),
        open_peer: Box::new(|_| {}),
        peers_updated: Box::new(|_| {}),
        read_recent: Box::new(HashMap::new),
    };
    let backend = Rc::new(AppBackend::new(fixture.host.clone(), hooks, None));
    let model = HubViewModel::with_test_mode(backend, Rc::new(NoScheduler), false);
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
    h.model.set_direct_enabled_value(true);
    h.model
        .set_discovery_error(Some("Connect Tailscale to continue.".into()));
    let changes: Rc<RefCell<Vec<bool>>> = Rc::default();
    let seen = changes.clone();
    h.model.set_on_change(Some(Rc::new(move |state| {
        seen.borrow_mut().push(state.discovering)
    })));
    h.model.refresh_peers(false, true);
    assert_eq!(h.sync_calls.get(), 0);
    assert!(!h.model.discovering());
    assert!(changes.borrow().is_empty());
    assert_eq!(
        h.model.discovery_error().as_deref(),
        Some("Connect Tailscale to continue.")
    );
}

#[test]
fn refresh_peers_background_preserves_discovery_error_without_flicker() {
    let h = hub("hub-background");
    h.model.set_direct_enabled_value(false);
    h.model
        .set_discovery_error(Some("Connect Tailscale to continue.".into()));
    let change_count = Rc::new(Cell::new(0));
    let saw_discovering = Rc::new(Cell::new(false));
    let (count, discovering) = (change_count.clone(), saw_discovering.clone());
    h.model.set_on_change(Some(Rc::new(move |state| {
        count.set(count.get() + 1);
        if state.discovering {
            discovering.set(true);
        }
    })));
    h.model.refresh_peers(false, true);
    assert_eq!(h.sync_calls.get(), 1);
    assert!(!saw_discovering.get());
    assert!(!h.saw_discovering_during_sync.get());
    assert!(!h.saw_nil_error_during_sync.get());
    assert!(!h.model.discovering());
    assert_eq!(
        h.model.discovery_error().as_deref(),
        Some("Connect Tailscale to continue.")
    );
    assert_eq!(change_count.get(), 0);
}

#[test]
fn refresh_peers_manual_still_syncs_in_direct_only_mode() {
    let h = hub("hub-manual");
    h.model.set_direct_enabled_value(true);
    h.model.refresh_peers(false, false);
    assert_eq!(h.sync_calls.get(), 1);
    assert!(h.saw_discovering_during_sync.get());
    assert!(!h.model.discovering());
    assert_eq!(
        h.model.discovery_error().as_deref(),
        Some("Connect Tailscale to continue.")
    );
}
