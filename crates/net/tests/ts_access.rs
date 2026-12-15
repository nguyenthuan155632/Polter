//! Tailscale access checks: command resolution, status and Serve handling.

use std::cell::{Cell, RefCell};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use polter_brand::APP_NAME;
use polter_net::ts_access::{
    self, configure_with_cli, connect_with_grace, link_with_cli, peers_with_cli,
    resolve_executable, validate_status, LOCAL_URL, REMOTE_PORT,
};
use polter_net::{AccessError, Error, Node, TsAccess, RECONNECTING_MESSAGE};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "net-tests-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn script(&self, name: &str, body: &str) -> String {
        let p = self.path(name);
        fs::write(&p, body).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p.to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn resolve_executable_skips_stale_wrapper_and_broken_symlink() {
    let dir = TempDir::new("resolve");
    let missing_target = dir.path("missing/Tailscale").to_string_lossy().into_owned();
    let stale_wrapper = dir.script(
        "stale-tailscale",
        &format!("#!/bin/sh\n\"{missing_target}\" \"$@\"\n"),
    );
    let broken_symlink = dir.path("broken-link");
    std::os::unix::fs::symlink(&missing_target, &broken_symlink).unwrap();
    let broken_symlink = broken_symlink.to_string_lossy().into_owned();
    let exit126_wrapper = dir.script("denied-tailscale", "#!/bin/sh\nexit 126\n");
    let working_cli = dir.script("working-tailscale", "#!/bin/sh\necho '1.98.1'\nexit 0\n");

    let resolved = resolve_executable(&[
        &stale_wrapper,
        &broken_symlink,
        &exit126_wrapper,
        &working_cli,
    ])
    .unwrap();
    assert_eq!(resolved, working_cli);
}

#[test]
fn resolve_executable_fails_with_install_message_when_only_stale_wrapper_exists() {
    let dir = TempDir::new("stale");
    let missing_target = dir.path("missing/Tailscale").to_string_lossy().into_owned();
    let stale_wrapper = dir.script(
        "stale-tailscale",
        &format!("#!/bin/sh\n\"{missing_target}\" \"$@\"\n"),
    );
    let err = resolve_executable(&[&stale_wrapper]).unwrap_err();
    assert_eq!(err.message(), "Connect Tailscale to continue.");
}

#[test]
fn validate_status_offline_self_with_valid_ip_and_dns_is_reconnecting() {
    let json = r#"
    {
      "BackendState": "Running",
      "Self": {
        "ID": "self-1",
        "DNSName": "mac.tail12345.ts.net.",
        "OS": "macOS",
        "Online": false,
        "TailscaleIPs": ["100.64.0.1"]
      },
      "CertDomains": ["mac.tail12345.ts.net"]
    }
    "#;
    let err = validate_status(json.as_bytes()).unwrap_err();
    assert_eq!(err, Error::Access(AccessError::reconnecting()));
    assert!(err.is_transient());
    assert_eq!(err.message(), "Tailscale is reconnecting...");
    assert_eq!(err.message(), RECONNECTING_MESSAGE);
    assert!(!err
        .message()
        .contains("A Tailscale address and DNS name are required for HTTPS."));
}

#[test]
fn validate_status_missing_ip_or_dns_is_https_config_error() {
    let missing_ip = r#"
    {
      "BackendState": "Running",
      "Self": {
        "ID": "self-1",
        "DNSName": "mac.tail12345.ts.net.",
        "OS": "macOS",
        "Online": true,
        "TailscaleIPs": []
      },
      "CertDomains": ["mac.tail12345.ts.net"]
    }
    "#;
    let err = validate_status(missing_ip.as_bytes()).unwrap_err();
    assert_eq!(
        err.message(),
        "A Tailscale address and DNS name are required for HTTPS."
    );
    assert!(!ts_access::is_transient_error(&err));

    let missing_dns = r#"
    {
      "BackendState": "Running",
      "Self": {
        "ID": "self-1",
        "DNSName": "",
        "OS": "macOS",
        "Online": true,
        "TailscaleIPs": ["100.64.0.1"]
      },
      "CertDomains": ["mac.tail12345.ts.net"]
    }
    "#;
    let err = validate_status(missing_dns.as_bytes()).unwrap_err();
    assert_eq!(
        err.message(),
        "A Tailscale address and DNS name are required for HTTPS."
    );
    assert!(!ts_access::is_transient_error(&err));
}

#[test]
fn validate_status_starting_backend_is_transient_reconnecting() {
    let err = validate_status(br#"{"BackendState":"Starting"}"#).unwrap_err();
    assert_eq!(err, Error::Access(AccessError::reconnecting()));
    assert!(ts_access::is_transient_error(&err));

    let err = validate_status(br#"{"BackendState":"Stopped"}"#).unwrap_err();
    assert_eq!(err.message(), "Connect to Tailscale.");
    assert!(!ts_access::is_transient_error(&err));
}

fn expected_access() -> TsAccess {
    TsAccess {
        url: "https://mac.tail12345.ts.net:7443".to_owned(),
        addresses: vec!["100.64.0.1".to_owned()],
        peers: vec![],
    }
}

#[test]
fn connect_with_grace_recovers_silently_on_single_transient_failure_while_connected() {
    let expected = expected_access();
    let attempts = Cell::new(0);
    let sleeps = RefCell::new(Vec::new());
    let result = connect_with_grace(
        true,
        Duration::from_millis(5),
        || {
            attempts.set(attempts.get() + 1);
            if attempts.get() == 1 {
                return Err(AccessError::reconnecting().into());
            }
            Ok(expected.clone())
        },
        |d| sleeps.borrow_mut().push(d),
    )
    .unwrap();
    assert_eq!(attempts.get(), 2);
    assert_eq!(*sleeps.borrow(), [Duration::from_millis(5)]);
    assert_eq!(result.url, expected.url);
    assert_eq!(result.addresses, expected.addresses);
}

#[test]
fn connect_with_grace_surfaces_error_on_consecutive_transient_failures() {
    let attempts = Cell::new(0);
    let sleeps = RefCell::new(Vec::new());
    let err = connect_with_grace::<TsAccess>(
        true,
        Duration::from_millis(5),
        || {
            attempts.set(attempts.get() + 1);
            Err(AccessError::reconnecting().into())
        },
        |d| sleeps.borrow_mut().push(d),
    )
    .unwrap_err();
    assert_eq!(attempts.get(), 2);
    assert_eq!(*sleeps.borrow(), [Duration::from_millis(5)]);
    assert_eq!(err, Error::Access(AccessError::reconnecting()));
}

#[test]
fn connect_with_grace_does_not_retry_when_disconnected_or_non_transient() {
    let attempts = Cell::new(0);
    let sleeps = Cell::new(0);
    let err = connect_with_grace::<TsAccess>(
        false,
        Duration::from_millis(5),
        || {
            attempts.set(attempts.get() + 1);
            Err(AccessError::reconnecting().into())
        },
        |_| sleeps.set(sleeps.get() + 1),
    )
    .unwrap_err();
    assert_eq!(attempts.get(), 1);
    assert_eq!(sleeps.get(), 0);
    assert_eq!(err, Error::Access(AccessError::reconnecting()));

    let attempts = Cell::new(0);
    let sleeps = Cell::new(0);
    let err = connect_with_grace::<TsAccess>(
        true,
        Duration::from_millis(5),
        || {
            attempts.set(attempts.get() + 1);
            Err(AccessError::new("Connect to Tailscale.").into())
        },
        |_| sleeps.set(sleeps.get() + 1),
    )
    .unwrap_err();
    assert_eq!(attempts.get(), 1);
    assert_eq!(sleeps.get(), 0);
    assert_eq!(err.message(), "Connect to Tailscale.");
}

// Status parsing and Serve route handling with a scripted CLI.

const STATUS: &str = r#"{
  "BackendState": "Running",
  "Self": {"ID": "self-1", "DNSName": "mac.tail12345.ts.net.", "OS": "macOS", "Online": true,
           "TailscaleIPs": ["fd7a:115c:a1e0::1", "100.64.0.1"]},
  "Peer": {
    "key1": {"ID": "n1", "DNSName": "pc.tail12345.ts.net.", "OS": "windows", "Online": true,
             "TailscaleIPs": ["100.64.0.2", "fd7a:115c:a1e0::2"], "CurAddr": "192.168.1.5:41641", "Relay": "sfo"},
    "key2": {"ID": "n2", "DNSName": "phone.tail12345.ts.net.", "OS": "iOS", "Online": false,
             "TailscaleIPs": ["100.64.0.3"], "Relay": " fra ", "Active": true},
    "bad": {"ID": "n3", "DNSName": "x.", "OS": "linux", "Online": "yes"}
  },
  "CertDomains": ["mac.tail12345.ts.net"]
}"#;

/// Fake CLI: answers `status --json` and `serve status --json` from files, records other calls.
fn fake_cli(dir: &TempDir, serve_status: &str) -> (String, PathBuf) {
    fs::write(dir.path("status.json"), STATUS).unwrap();
    fs::write(dir.path("serve.json"), serve_status).unwrap();
    let log = dir.path("calls.log");
    let script = format!(
        "#!/bin/sh\n[ \"$TERM\" = dumb ] || {{ echo bad term >&2; exit 3; }}\n\
         if [ \"$1\" = status ]; then cat '{status}'; exit 0; fi\n\
         if [ \"$1\" = serve ] && [ \"$2\" = status ]; then cat '{serve}'; exit 0; fi\n\
         echo \"$@\" >> '{log}'\n",
        status = dir.path("status.json").display(),
        serve = dir.path("serve.json").display(),
        log = log.display()
    );
    (dir.script("tailscale", &script), log)
}

#[test]
fn configure_adds_serve_route_when_port_is_free() {
    let dir = TempDir::new("serve-free");
    let (cli, log) = fake_cli(&dir, "{}");
    let access = configure_with_cli(&cli).unwrap();
    assert_eq!(access.url, "https://mac.tail12345.ts.net:7443");
    assert_eq!(access.addresses, ["fd7a:115c:a1e0::1", "100.64.0.1"]);
    assert_eq!(access.peers.len(), 2);
    let calls = fs::read_to_string(log).unwrap();
    assert_eq!(
        calls,
        format!("serve --bg --https={REMOTE_PORT} {LOCAL_URL}\n")
    );
}

#[test]
fn configure_accepts_existing_private_route_to_local_listener() {
    let dir = TempDir::new("serve-ours");
    let serve = format!(
        r#"{{"TCP":{{"7443":{{"HTTPS":true}}}},"Web":{{"mac.tail12345.ts.net:7443":{{"Handlers":{{"/":{{"Proxy":"{LOCAL_URL}"}}}}}}}}}}"#
    );
    let (cli, log) = fake_cli(&dir, &serve);
    assert!(configure_with_cli(&cli).is_ok());
    assert!(!log.exists());
}

#[test]
fn configure_rejects_funnel_and_foreign_routes() {
    let dir = TempDir::new("serve-funnel");
    let (cli, _) = fake_cli(
        &dir,
        r#"{"AllowFunnel":{"mac.tail12345.ts.net:7443":true}}"#,
    );
    assert_eq!(
        configure_with_cli(&cli).unwrap_err().message(),
        format!("Tailscale port 7443 is public. {APP_NAME} requires a private Serve route.")
    );

    let dir = TempDir::new("serve-other");
    let (cli, _) = fake_cli(
        &dir,
        r#"{"TCP":{"7443":{"HTTPS":true}},"Web":{"mac.tail12345.ts.net:7443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:3000"}}}}}"#,
    );
    assert_eq!(
        configure_with_cli(&cli).unwrap_err().message(),
        "Tailscale port 7443 already serves a different application."
    );

    let dir = TempDir::new("serve-bad");
    let (cli, _) = fake_cli(&dir, "not json");
    let err = configure_with_cli(&cli).unwrap_err();
    assert_eq!(err.message(), "Invalid JSON object.");
    assert_eq!(err.status(), Some(400));
}

#[test]
fn cli_failure_is_transient_with_output_as_message() {
    let dir = TempDir::new("cli-fail");
    let cli = dir.script(
        "tailscale",
        "#!/bin/sh\necho 'warn' >&2\necho 'out'\nexit 4\n",
    );
    let err = peers_with_cli(&cli).unwrap_err();
    assert_eq!(err.message(), "warn\nout");
    assert!(err.is_transient());

    let cli = dir.script("silent", "#!/bin/sh\nexit 7\n");
    let err = peers_with_cli(&cli).unwrap_err();
    assert_eq!(err.message(), "Tailscale exited with code 7.");
    assert!(err.is_transient());
}

#[test]
fn link_orders_ipv4_first_and_rejects_own_address() {
    let dir = TempDir::new("link");
    let (cli, _) = fake_cli(&dir, "{}");
    let link = link_with_cli(&cli, Some("100.64.0.2")).unwrap();
    assert_eq!(link.host_ips, ["100.64.0.1", "fd7a:115c:a1e0::1"]);
    assert_eq!(link.viewer.id, "n1");

    let err = link_with_cli(&cli, Some("100.64.0.1")).unwrap_err();
    assert_eq!(err.status(), Some(409));
    assert_eq!(
        err.message(),
        format!("This is your own Mac. Choose another desktop from the {APP_NAME} menu.")
    );
    assert_eq!(link_with_cli(&cli, None).unwrap_err().status(), Some(409));
    assert_eq!(
        link_with_cli(&cli, Some("100.64.9.9"))
            .unwrap_err()
            .message(),
        "Could not identify the viewing device on Tailscale."
    );
}

#[test]
fn cached_link_uses_cached_peers() {
    let access = configure_with_cli(&fake_cli(&TempDir::new("cached"), "{}").0).unwrap();
    let link = access.cached_link(Some("100.64.0.2")).unwrap().unwrap();
    assert_eq!(link.host_ips, ["100.64.0.1", "fd7a:115c:a1e0::1"]);
    assert_eq!(access.cached_link(Some("100.64.9.9")).unwrap(), None);
    assert_eq!(
        access.cached_link(Some("100.64.0.1")).unwrap_err().status(),
        Some(409)
    );
    let empty = TsAccess {
        addresses: vec![],
        ..access
    };
    assert_eq!(empty.cached_link(Some("100.64.0.1")).unwrap(), None);
}

#[test]
fn node_urls_and_paths() {
    let o = polter_json::parse_object(STATUS.as_bytes()).unwrap();
    let peers = o.object("Peer").unwrap();
    let n1 = Node::from_object(peers.object("key1").unwrap()).unwrap();
    let n2 = Node::from_object(peers.object("key2").unwrap()).unwrap();
    assert!(Node::from_object(peers.object("bad").unwrap()).is_none());
    assert_eq!(
        n1.url().as_deref(),
        Some("https://pc.tail12345.ts.net:7443")
    );
    assert_eq!(n1.network_path().as_deref(), Some("direct"));
    assert_eq!(n1.active_network_path().as_deref(), Some("direct"));
    assert_eq!(n2.network_path().as_deref(), Some("relay:fra"));
    assert_eq!(n2.active_network_path().as_deref(), Some("relay:fra"));
    let idle = Node {
        active: None,
        ..n2.clone()
    };
    assert_eq!(idle.active_network_path(), None);
    let dotless = Node {
        dns_name: "...".to_owned(),
        ..n2
    };
    assert_eq!(dotless.url(), None);
}

#[test]
fn connection_path_caches_for_five_seconds() {
    let dir = TempDir::new("path");
    let (cli, _) = fake_cli(&dir, "{}");
    let calls = Cell::new(0);
    let fetch = || {
        calls.set(calls.get() + 1);
        peers_with_cli(&cli)
    };
    assert_eq!(
        ts_access::connection_path_with("n1", fetch).as_deref(),
        Some("direct")
    );
    let fetch = || -> Result<Vec<Node>, Error> {
        calls.set(calls.get() + 1);
        Ok(vec![])
    };
    assert_eq!(
        ts_access::connection_path_with("n2", fetch).as_deref(),
        Some("relay:fra")
    );
    assert_eq!(calls.get(), 1);
}
