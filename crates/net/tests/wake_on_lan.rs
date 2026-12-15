//! Wake-on-LAN and LAN discovery checks.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use polter_net::ffi::{IfEntry, IfSockAddr, IFF_POINTOPOINT, IFF_RUNNING, IFF_UP};
use polter_net::wake_on_lan::*;
use polter_net::{settings, DesktopPeer, Error};

fn temp_settings(tag: &str) -> (PathBuf, PathBuf) {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "net-tests-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let path = dir.join("settings.json");
    (dir, path)
}

fn lan(name: &str, mac: &str, ip: &str, broadcast: &str, subnet: &str) -> LanInterface {
    LanInterface {
        name: name.to_owned(),
        ..LanInterface::new(mac, ip, broadcast, subnet)
    }
}

#[test]
fn magic_packet_exact_102_byte_format() {
    let packet = magic_packet("aa:bb:cc:11:22:33").unwrap();
    assert_eq!(packet.len(), 102);
    assert_eq!(packet[0..6], [0xFF; 6]);
    let expected = [0xAA, 0xBB, 0xCC, 0x11, 0x22, 0x33];
    for rep in 0..16 {
        let start = 6 + rep * 6;
        assert_eq!(packet[start..start + 6], expected, "repetition {rep}");
    }
}

#[test]
fn mac_parsing_and_strict_validation() {
    assert_eq!(
        normalize_mac("00:11:22:aa:bb:cc").as_deref(),
        Some("00:11:22:AA:BB:CC")
    );
    assert_eq!(
        parse_mac("DE:AD:BE:EF:01:23"),
        Some([0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x23])
    );
    for bad in [
        "AA-BB-CC-DD-EE-FF",
        "AABBCCDDEEFF",
        "AA:BB:CC:DD:EE",
        "AA:BB:CC:DD:EE:FF:00",
        "GG:11:22:33:44:55",
        "00:00:00:00:00:00",
        "FF:FF:FF:FF:FF:FF",
        "ff:ff:ff:ff:ff:ff",
        " AA:BB:CC:DD:EE:FF",
    ] {
        assert_eq!(parse_mac(bad), None, "{bad}");
    }
    assert_eq!(magic_packet("invalid"), None);
}

#[test]
fn subnet_computation_and_matching() {
    let ip = parse_ipv4("192.168.1.42").unwrap();
    let mask24 = parse_ipv4("255.255.255.0").unwrap();
    let sub24 = compute_subnet(ip, mask24).unwrap();
    assert_eq!(sub24.cidr, "192.168.1.0/24");
    assert_eq!(format_ipv4(sub24.broadcast), "192.168.1.255");

    let ip25 = parse_ipv4("10.0.4.130").unwrap();
    let mask25 = parse_ipv4("255.255.255.128").unwrap();
    let sub25 = compute_subnet(ip25, mask25).unwrap();
    assert_eq!(sub25.cidr, "10.0.4.128/25");
    assert_eq!(format_ipv4(sub25.broadcast), "10.0.4.255");

    // Invalid masks: /32, /31, /0, non-contiguous.
    assert_eq!(compute_subnet(ip, 0xFFFF_FFFF), None);
    assert_eq!(compute_subnet(ip, 0xFFFF_FFFE), None);
    assert_eq!(compute_subnet(ip, 0x0000_0000), None);
    assert_eq!(compute_subnet(ip, 0xFF00_FF00), None);

    assert!(ip_in_subnet("192.168.1.99", "192.168.1.0/24"));
    assert!(!ip_in_subnet("192.168.2.99", "192.168.1.0/24"));
    assert!(subnets_match("192.168.1.0/24", "192.168.1.50/24"));
    assert!(!subnets_match("192.168.1.0/24", "192.168.1.0/16"));

    assert!(is_valid_broadcast_ipv4("192.168.1.255"));
    assert!(is_valid_broadcast_ipv4("255.255.255.255"));
    assert!(!is_valid_broadcast_ipv4("127.0.0.1"));
    assert!(!is_valid_broadcast_ipv4("0.0.0.0"));
    assert!(!is_valid_broadcast_ipv4("not-an-ip"));
}

#[test]
fn peer_caching_and_lookup_round_trip() {
    let (dir, path) = temp_settings("wol");
    let peer = DesktopPeer {
        id: "node-studio".to_owned(),
        name: "Mac Studio".to_owned(),
        available: true,
        device_type: Some("desktop".to_owned()),
        url: Some("https://mac-studio.tailnet.ts.net:7443".to_owned()),
        lan: vec![lan(
            "en0",
            "10:20:30:40:50:60",
            "192.168.50.10",
            "192.168.50.255",
            "192.168.50.0/24",
        )],
        ..DesktopPeer::default()
    };
    cache_online_peers(&[peer], &path);

    let loaded = load_cached_peers(&path);
    let entry = &loaded["node-studio"];
    assert_eq!(entry.mac, "10:20:30:40:50:60");
    assert_eq!(entry.broadcast, "192.168.50.255");
    assert_eq!(entry.subnet, "192.168.50.0/24");
    assert_eq!(entry.dns, "mac-studio.tailnet.ts.net");

    let find = |q: &str| find_cached_peer(q, &path).map(|p| p.id);
    assert_eq!(find("Mac Studio").as_deref(), Some("node-studio"));
    assert_eq!(find("mac-studio").as_deref(), Some("node-studio"));
    assert_eq!(find("10:20:30:40:50:60").as_deref(), Some("node-studio"));
    assert_eq!(find("nonexistent"), None);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn wake_routing_local_vs_relay() {
    let home_lan = lan(
        "en0",
        "AA:11:22:33:44:55",
        "192.168.1.10",
        "192.168.1.255",
        "192.168.1.0/24",
    );
    let remote_lan = lan(
        "en0",
        "BB:11:22:33:44:55",
        "10.99.0.5",
        "10.99.0.255",
        "10.99.0.0/24",
    );
    let relay_peer = DesktopPeer {
        id: "node-mini".to_owned(),
        name: "Mac mini".to_owned(),
        available: true,
        url: Some("https://mac-mini.tailnet.ts.net:7443".to_owned()),
        lan: vec![lan(
            "en0",
            "CC:11:22:33:44:55",
            "192.168.1.20",
            "192.168.1.255",
            "192.168.1.0/24",
        )],
        ..DesktopPeer::default()
    };
    let peers = [relay_peer];

    // 1. Same subnet: sends locally, does not relay.
    let sent_local: RefCell<Option<(String, Option<String>)>> = RefCell::new(None);
    let relayed = Cell::new(false);
    let local_sender = |mac: &str, b: Option<&str>| -> Result<(), Error> {
        *sent_local.borrow_mut() = Some((mac.to_owned(), b.map(str::to_owned)));
        Ok(())
    };
    let relay_sender = |_: &str, _: &str, _: Option<&str>| -> Result<String, Error> {
        relayed.set(true);
        Ok("Mac mini".to_owned())
    };
    let home = [home_lan];
    let ctx = WakeContext {
        online_peers: &peers,
        local_device_name: "MacBook Pro",
        local_lans: Some(&home),
        local_sender: Some(&local_sender),
        relay_sender: Some(&relay_sender),
    };
    let res = wake(
        "12:34:56:78:9a:bc",
        Some("192.168.1.255"),
        Some("192.168.1.0/24"),
        None,
        &ctx,
    )
    .unwrap();
    assert_eq!(
        res,
        WakeResult {
            mac: "12:34:56:78:9A:BC".to_owned(),
            via: "MacBook Pro".to_owned(),
            relayed: false
        }
    );
    assert_eq!(
        *sent_local.borrow(),
        Some((
            "12:34:56:78:9A:BC".to_owned(),
            Some("192.168.1.255".to_owned())
        ))
    );
    assert!(!relayed.get());

    // 2. Different subnet: relays to the online peer on the target LAN.
    *sent_local.borrow_mut() = None;
    let relay_target: RefCell<Option<String>> = RefCell::new(None);
    let relay_sender2 = |url: &str, mac: &str, b: Option<&str>| -> Result<String, Error> {
        *relay_target.borrow_mut() = Some(url.to_owned());
        assert_eq!(mac, "12:34:56:78:9A:BC");
        assert_eq!(b, Some("192.168.1.255"));
        Ok("Mac mini".to_owned())
    };
    let remote = [remote_lan];
    let ctx2 = WakeContext {
        local_lans: Some(&remote),
        relay_sender: Some(&relay_sender2),
        ..ctx
    };
    let res = wake(
        "12:34:56:78:9a:bc",
        Some("192.168.1.255"),
        Some("192.168.1.0/24"),
        None,
        &ctx2,
    )
    .unwrap();
    assert!(sent_local.borrow().is_none());
    assert_eq!(
        relay_target.borrow().as_deref(),
        Some("https://mac-mini.tailnet.ts.net:7443")
    );
    assert_eq!(
        res,
        WakeResult {
            mac: "12:34:56:78:9A:BC".to_owned(),
            via: "Mac mini".to_owned(),
            relayed: true
        }
    );

    // 3. Different subnet with no relay peer: 409.
    let never_local =
        |_: &str, _: Option<&str>| -> Result<(), Error> { panic!("should not send locally") };
    let never_relay =
        |_: &str, _: &str, _: Option<&str>| -> Result<String, Error> { panic!("should not relay") };
    let ctx3 = WakeContext {
        online_peers: &[],
        local_device_name: "MacBook Pro",
        local_lans: Some(&remote),
        local_sender: Some(&never_local),
        relay_sender: Some(&never_relay),
    };
    let err = wake(
        "12:34:56:78:9a:bc",
        Some("192.168.1.255"),
        Some("192.168.1.0/24"),
        None,
        &ctx3,
    )
    .unwrap_err();
    assert_eq!(err.status(), Some(409));
    assert_eq!(
        err.message(),
        format!(
            "Not on 192.168.1.0/24 and no online {} peer on that LAN is available to relay Wake-on-LAN.",
            polter_brand::APP_NAME
        )
    );
}

#[test]
fn wake_endpoint_input_validation() {
    // Input validation of the wake endpoint: 400 for a bad MAC or broadcast address.
    let local = [lan(
        "en0",
        "AA:11:22:33:44:55",
        "192.168.1.10",
        "192.168.1.255",
        "192.168.1.0/24",
    )];
    let bad_mac = send_magic_packet("AA-BB-CC-DD-EE-01", None, Some(&local)).unwrap_err();
    assert_eq!(bad_mac.status(), Some(400));
    assert_eq!(
        bad_mac.message(),
        "Invalid MAC address. Expected XX:XX:XX:XX:XX:XX."
    );
    for bcast in ["127.0.0.1", "8.8.8.8"] {
        let err = send_magic_packet("AA:BB:CC:DD:EE:01", Some(bcast), Some(&local)).unwrap_err();
        assert_eq!(err.status(), Some(400), "{bcast}");
    }
    let ctx = WakeContext {
        local_lans: Some(&local),
        ..WakeContext::new(&[], "x")
    };
    assert_eq!(
        wake("bad", None, None, None, &ctx).unwrap_err().status(),
        Some(400)
    );
    assert_eq!(
        wake_interfaces(&[], None, &ctx).unwrap_err().status(),
        Some(404)
    );
    let iface = LanInterface::new("AA:BB:CC:DD:EE:01", "", "", "");
    let err = wake_interfaces(&[iface], Some("127.0.0.1"), &ctx).unwrap_err();
    assert_eq!(err.message(), "Invalid broadcast IPv4 address.");
}

#[test]
fn allowed_local_broadcast_rejects_unicast_and_foreign_broadcasts() {
    let local = [lan(
        "en0",
        "AA:11:22:33:44:55",
        "192.168.1.10",
        "192.168.1.255",
        "192.168.1.0/24",
    )];
    assert!(is_allowed_local_broadcast("192.168.1.255", &local));
    assert!(is_allowed_local_broadcast("255.255.255.255", &local));
    assert!(!is_allowed_local_broadcast("8.8.8.8", &local));
    assert!(!is_allowed_local_broadcast("192.168.1.42", &local));
    assert!(!is_allowed_local_broadcast("10.0.0.255", &local));
}

#[test]
fn multi_homed_secondary_mac_and_interface_selection() {
    let primary = lan(
        "en0",
        "11:22:33:44:55:01",
        "10.0.0.10",
        "10.0.0.255",
        "10.0.0.0/24",
    );
    let secondary = lan(
        "en1",
        "11:22:33:44:55:02",
        "192.168.2.10",
        "192.168.2.255",
        "192.168.2.0/24",
    );
    let cached = CachedPeerWol {
        id: "node-multi".to_owned(),
        name: "Workstation".to_owned(),
        dns: "workstation.tailnet.ts.net".to_owned(),
        device_type: Some("desktop".to_owned()),
        mac: primary.mac.clone(),
        ip: primary.ip.clone(),
        broadcast: primary.broadcast.clone(),
        subnet: primary.subnet.clone(),
        lan: vec![primary.clone(), secondary.clone()],
        updated_at: 0.0,
    };

    assert_eq!(
        resolve_interfaces("11:22:33:44:55:02", Some(&cached)),
        std::slice::from_ref(&secondary)
    );
    let by_name = resolve_interfaces("Workstation", Some(&cached));
    assert_eq!(by_name.len(), 2);

    let local = [lan(
        "en0",
        "AA:BB:CC:DD:EE:01",
        "192.168.2.50",
        "192.168.2.255",
        "192.168.2.0/24",
    )];
    let sent: RefCell<Option<(String, Option<String>)>> = RefCell::new(None);
    let local_sender = |mac: &str, b: Option<&str>| -> Result<(), Error> {
        *sent.borrow_mut() = Some((mac.to_owned(), b.map(str::to_owned)));
        Ok(())
    };
    let never_relay = |_: &str, _: &str, _: Option<&str>| -> Result<String, Error> {
        panic!("should wake locally")
    };
    let ctx = WakeContext {
        online_peers: &[],
        local_device_name: "Laptop",
        local_lans: Some(&local),
        local_sender: Some(&local_sender),
        relay_sender: Some(&never_relay),
    };
    let res = wake_interfaces(&by_name, None, &ctx).unwrap();
    assert_eq!(
        res,
        WakeResult {
            mac: secondary.mac.clone(),
            via: "Laptop".to_owned(),
            relayed: false
        }
    );
    assert_eq!(
        *sent.borrow(),
        Some((secondary.mac.clone(), Some(secondary.broadcast.clone())))
    );
}

#[test]
fn settings_store_serialized_updates_preserve_concurrent_keys() {
    let (dir, path) = temp_settings("rmw");
    let peer = DesktopPeer {
        id: "node-1".to_owned(),
        name: "Host1".to_owned(),
        available: true,
        lan: vec![lan(
            "en0",
            "10:20:30:40:50:60",
            "192.168.1.10",
            "192.168.1.255",
            "192.168.1.0/24",
        )],
        ..DesktopPeer::default()
    };
    std::thread::scope(|s| {
        for i in 0..20 {
            let (peer, path) = (&peer, &path);
            s.spawn(move || {
                if i % 2 == 0 {
                    cache_online_peers(std::slice::from_ref(peer), path);
                } else {
                    let _ = settings::update(path, |root| {
                        root.insert("skippedUpdateVersion", "1.2.3");
                    });
                }
            });
        }
    });
    assert_eq!(
        settings::read_dictionary(&path).str("skippedUpdateVersion"),
        Some("1.2.3")
    );
    assert_eq!(load_cached_peers(&path)["node-1"].mac, "10:20:30:40:50:60");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn cached_peer_json_forms() {
    let o = polter_json::parse_object(
        br#"{"name":"N","mac":"aa:bb:cc:dd:ee:ff","ip":"10.0.0.2","broadcast":"10.0.0.255","subnet":"","lan":[1],"updatedAt":5}"#,
    )
    .unwrap();
    let c = CachedPeerWol::from_object("id", &o).unwrap();
    assert_eq!(c.mac, "AA:BB:CC:DD:EE:FF");
    assert_eq!(
        c.lan,
        [LanInterface::new(
            "AA:BB:CC:DD:EE:FF",
            "10.0.0.2",
            "10.0.0.255",
            ""
        )]
    );
    assert_eq!(c.updated_at, 5.0);
    assert!(CachedPeerWol::from_object(
        "id",
        &polter_json::object! { "name" => "", "mac" => "aa:bb:cc:dd:ee:ff" }
    )
    .is_none());
    // One non-object element empties the whole list.
    let mixed = polter_json::parse(
        br#"[{"mac":"aa:bb:cc:dd:ee:01","ip":"10.0.0.2","broadcast":"10.0.0.255"},2]"#,
    )
    .unwrap();
    assert!(LanInterface::list_from_value(Some(&mixed)).is_empty());
}

fn link(name: &str, mac: [u8; 6]) -> IfEntry {
    let mut data = [0u8; 12];
    data[..name.len()].copy_from_slice(name.as_bytes());
    let n = name.len();
    if n + 6 <= 12 {
        data[n..n + 6].copy_from_slice(&mac);
    }
    IfEntry {
        name: name.to_owned(),
        flags: 0,
        addr: Some(IfSockAddr::Link {
            nlen: n as u8,
            alen: 6,
            data,
        }),
        netmask: None,
    }
}

fn inet(name: &str, flags: u32, ip: [u8; 4], mask: [u8; 4]) -> IfEntry {
    IfEntry {
        name: name.to_owned(),
        flags,
        addr: Some(IfSockAddr::Inet(u32::from_be_bytes(ip))),
        netmask: Some(IfSockAddr::Inet(u32::from_be_bytes(mask))),
    }
}

#[test]
fn active_lan_interfaces_from_entries() {
    let up = IFF_UP | IFF_RUNNING;
    let m24 = [255, 255, 255, 0];
    let entries = vec![
        link("en0", [0x10, 0x20, 0x30, 0x40, 0x50, 0x60]),
        link("en1", [0x11, 0x20, 0x30, 0x40, 0x50, 0x60]), // multicast bit
        link("en2", [0x12, 0x20, 0x30, 0x40, 0x50, 0x61]),
        link("bridge0", [0x12, 0x20, 0x30, 0x40, 0x50, 0x62]),
        link("vmenet7", [0x12, 0x20, 0x30, 0x40, 0x50, 0x63]),
        link("thunder9", [0x12, 0x20, 0x30, 0x40, 0x50, 0x64]), // name too long for sdl_data
        inet("en0", up, [192, 168, 1, 10], m24),
        inet("en0", up, [192, 168, 1, 10], m24),
        inet("en0", up, [8, 8, 4, 4], m24),
        inet("en1", up, [192, 168, 2, 10], m24),
        inet("en2", up, [10, 0, 0, 2], m24),
        inet("en2", up | IFF_POINTOPOINT, [10, 0, 1, 2], m24),
        inet("en2", up, [100, 64, 0, 2], m24),
        inet("en2", up, [10, 0, 2, 2], [255, 255, 255, 255]),
        inet("bridge0", up, [10, 0, 3, 3], m24),
        inet("thunder9", up, [10, 0, 4, 4], m24),
    ];
    let got = active_lan_interfaces_from(&entries);
    let summary: Vec<(&str, &str, &str, &str)> = got
        .iter()
        .map(|l| {
            (
                l.name.as_str(),
                l.mac.as_str(),
                l.ip.as_str(),
                l.subnet.as_str(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("en0", "10:20:30:40:50:60", "192.168.1.10", "192.168.1.0/24"),
            ("en2", "12:20:30:40:50:61", "10.0.0.2", "10.0.0.0/24"),
            ("en0", "10:20:30:40:50:60", "8.8.4.4", "8.8.4.0/24"),
        ]
    );
    assert_eq!(got[0].broadcast, "192.168.1.255");
}
