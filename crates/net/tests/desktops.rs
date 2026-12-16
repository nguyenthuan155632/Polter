//! Peer list, probes and timestamp parsing, with a scripted HTTP transport.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use polter_net::desktops::{
    discover_with, ensure_not_viewed_by, epoch_seconds, is_being_viewed, ordered_peers,
};
use polter_net::http::{append_path_component, set_http_client, url_host};
use polter_net::wol::read_wake_cache;
use polter_net::{
    HttpClient, LoopbackReply, LoopbackRequest, Node, PeerHost, PeerIsViewing, SERVICE_ID,
};

/// Answers by URL; records every request.
struct FakeClient {
    routes: HashMap<String, (u16, String, u64)>,
    log: Mutex<Vec<(String, String)>>,
}

impl HttpClient for FakeClient {
    fn send(&self, request: &LoopbackRequest) -> Result<LoopbackReply, String> {
        self.log
            .lock()
            .unwrap()
            .push((request.method.clone(), request.url.clone()));
        match self.routes.get(&request.url) {
            Some((status, body, ms)) => Ok(LoopbackReply {
                status: *status,
                body: body.clone().into_bytes(),
                elapsed: Some(Duration::from_millis(*ms)),
            }),
            None => Err("Could not connect to the server.".to_owned()),
        }
    }
}

fn client() -> Arc<FakeClient> {
    static CLIENT: OnceLock<Arc<FakeClient>> = OnceLock::new();
    let device = |name: &str, viewing: bool, lan: &str| {
        format!(
            r#"{{"service":"{SERVICE_ID}","name":"{name}","viewing":{viewing},"deviceType":"laptop","lan":{lan}}}"#
        )
    };
    CLIENT.get_or_init(|| {
        let mut routes = HashMap::new();
        routes.insert(
            "https://a.ts.net:7443/api/device".to_owned(),
            (
                200,
                device(
                    "Zeta",
                    false,
                    r#"[{"mac":"aa:bb:cc:dd:ee:01","ip":"192.168.1.5","broadcast":"192.168.1.255","subnet":"192.168.1.0/24"}]"#,
                ),
                40,
            ),
        );
        routes.insert(
            "https://b.ts.net:7443/api/device".to_owned(),
            (200, device("alpha", true, "[]"), 150),
        );
        routes.insert(
            "https://c.ts.net:7443/api/device".to_owned(),
            (200, r#"{"service":"other","name":"x"}"#.to_owned(), 5),
        );
        routes.insert(
            "https://b.ts.net:7443/api/control-state".to_owned(),
            (200, r#"{"viewing":true}"#.to_owned(), 5),
        );
        let c = Arc::new(FakeClient {
            routes,
            log: Mutex::new(Vec::new()),
        });
        set_http_client(c.clone());
        c
    })
    .clone()
}

fn node(id: &str, host: &str, os: &str, online: bool) -> Node {
    Node {
        id: id.to_owned(),
        node_fqdn: format!("{host}."),
        os: os.to_owned(),
        online,
        active: Some(true),
        ips: Some(vec![]),
        endpoint_now: None,
        relay: Some("sfo".to_owned()),
        seen_at: Some("2024-05-01T10:00:00Z".to_owned()),
    }
}

#[test]
fn rfc3339_parsing() {
    assert_eq!(
        epoch_seconds(Some("2024-05-01T10:00:00Z")),
        Some(1714557600)
    );
    assert_eq!(
        epoch_seconds(Some("2024-05-01t10:00:00.123456789z")),
        Some(1714557600)
    );
    assert_eq!(
        epoch_seconds(Some("2024-05-01 12:30:00+02:30")),
        Some(1714557600)
    );
    assert_eq!(
        epoch_seconds(Some("2024-05-01T05:00:00-05:00")),
        Some(1714557600)
    );
    assert_eq!(
        epoch_seconds(Some("2024-02-31T00:00:00Z")),
        Some(1709337600)
    ); // rolls to March 2
    assert_eq!(
        epoch_seconds(Some("2016-12-31T23:59:60Z")),
        Some(1483228800)
    );
    assert_eq!(epoch_seconds(Some("1999-12-31T23:59:59Z")), None);
    assert_eq!(epoch_seconds(Some("2024-13-01T00:00:00Z")), None);
    assert_eq!(epoch_seconds(Some("2024-05-01T10:00:00")), None);
    assert_eq!(epoch_seconds(Some("2024-05-01T10:00:00+0200")), None);
    assert_eq!(epoch_seconds(Some("2024-05-01T10:00:00Zx")), None);
    assert_eq!(epoch_seconds(Some("0001-01-01T00:00:00Z")), None);
    assert_eq!(epoch_seconds(Some("")), None);
    assert_eq!(epoch_seconds(None), None);
}

#[test]
fn peers_sort_available_first_then_by_name() {
    let p = |name: &str, available: bool| PeerHost {
        name: name.to_owned(),
        available,
        ..PeerHost::default()
    };
    let sorted = ordered_peers(&[
        p("b", false),
        p("Mac 10", true),
        p("mac 9", true),
        p("A", false),
        p("Mac 9", true),
    ]);
    let names: Vec<&str> = sorted.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["mac 9", "Mac 9", "Mac 10", "A", "b"]);
}

#[test]
fn url_helpers() {
    assert_eq!(
        append_path_component("https://h:7443", "api/device"),
        "https://h:7443/api/device"
    );
    assert_eq!(
        append_path_component("https://h:7443/", "api/device"),
        "https://h:7443/api/device"
    );
    assert_eq!(
        url_host("https://mac-mini.tailnet.ts.net:7443").as_deref(),
        Some("mac-mini.tailnet.ts.net")
    );
    assert_eq!(
        url_host("http://[fe80::1]:80/x").as_deref(),
        Some("fe80::1")
    );
    assert_eq!(url_host("nope"), None);
}

#[test]
fn probes_and_control_direction() {
    client();
    assert_eq!(is_being_viewed("https://a.ts.net:7443"), Some(false));
    assert_eq!(is_being_viewed("https://b.ts.net:7443"), Some(true));
    assert_eq!(is_being_viewed("https://c.ts.net:7443"), None);
    assert_eq!(is_being_viewed("https://down.ts.net:7443"), None);

    let viewer = node("n2", "b.ts.net", "macOS", true);
    assert_eq!(ensure_not_viewed_by(&viewer, false), Err(PeerIsViewing));
    assert_eq!(ensure_not_viewed_by(&viewer, true), Ok(()));
    let phone = node("n9", "b.ts.net", "iOS", true);
    assert_eq!(ensure_not_viewed_by(&phone, false), Ok(()));
    let log = client().log.lock().unwrap().clone();
    assert!(log.contains(&(
        "POST".to_owned(),
        "https://b.ts.net:7443/api/control-state".to_owned()
    )));
}

#[test]
fn discover_builds_sorted_list_and_caches_lans() {
    let c = client();
    let dir = std::env::temp_dir().join(format!("net-tests-discover-{}", std::process::id()));
    let path = dir.join("settings.json");
    let nodes = vec![
        node("n1", "a.ts.net", "macOS", true),
        node("n2", "b.ts.net", "windows", true),
        node("n3", "c.ts.net", "linux", true),
        node("n4", "d.ts.net", "linux", false),
        node("n5", "e.ts.net", "iOS", true),
    ];
    let mut recent = HashMap::new();
    recent.insert("n4".to_owned(), "Old box".to_owned());

    let fresh = |id: &str, cur: Option<&str>| Node {
        endpoint_now: cur.map(str::to_owned),
        ..node(id, "x.ts.net", "macOS", true)
    };
    let latest = vec![fresh("n1", Some("1.2.3.4:41641")), fresh("n2", None)];
    let peers = discover_with(&recent, Some(nodes), &path, None, || Ok(latest.clone())).unwrap();

    type Row<'a> = (&'a str, &'a str, bool, Option<i64>, Option<&'a str>);
    let summary: Vec<Row> = peers
        .iter()
        .map(|p| {
            (
                p.id.as_str(),
                p.name.as_str(),
                p.available,
                p.probe_ms,
                p.route.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("n2", "alpha", true, Some(150), Some("relay:sfo")),
            ("n1", "Zeta", true, Some(40), Some("direct")),
            ("n4", "Old box", false, None, None),
        ]
    );
    assert!(peers[0].viewing);
    assert_eq!(peers[2].seen_at, Some(1714557600));
    assert_eq!(peers[2].url.as_deref(), Some("https://d.ts.net:7443"));

    // The slow first probe of a background refresh is measured once more.
    let device_b = c
        .log
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, u)| u == "https://b.ts.net:7443/api/device")
        .count();
    assert!(device_b >= 2);

    let cached = read_wake_cache(&path);
    assert_eq!(cached.len(), 1);
    assert_eq!(cached["n1"].mac, "AA:BB:CC:DD:EE:01");
    assert_eq!(cached["n1"].dns, "a.ts.net");

    // With a partial callback, each available answer reports the sorted list so far.
    let partials = Mutex::new(Vec::new());
    let on_update = |list: Vec<PeerHost>| partials.lock().unwrap().push(list.len());
    let nodes = vec![
        node("n1", "a.ts.net", "macOS", true),
        node("n2", "b.ts.net", "windows", true),
    ];
    discover_with(&recent, Some(nodes), &path, Some(&on_update), || Ok(vec![])).unwrap();
    let mut seen = partials.lock().unwrap().clone();
    seen.sort();
    assert_eq!(seen, [1, 2]);

    // Offline peer with cached LAN data keeps the cached name and interfaces.
    let offline = vec![Node {
        online: false,
        ..node("n1", "a.ts.net", "macOS", false)
    }];
    let peers = discover_with(&HashMap::new(), Some(offline), &path, None, || Ok(vec![])).unwrap();
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].name, "Zeta");
    assert!(!peers[0].available);
    assert_eq!(peers[0].lan.len(), 1);
    let _ = std::fs::remove_dir_all(dir);
}
