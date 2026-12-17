//! Direct network settings and direct-mode helper checks.

use polter_json::object;
use polter_net::direct::{
    advertised_ip_among, interfaces_from, invite_url, ipv4_is_unroutable, origin_url, without_port,
};
use polter_net::ffi::{IfEntry, IfSockAddr, IFF_LOOPBACK, IFF_RUNNING, IFF_UP};
use polter_net::{settings, LanAccess, LanEndpoint};

#[test]
fn excluded_ipv4_filters_benchmark_proxy_range() {
    for ip in [
        "127.0.0.1",
        "169.254.10.20",
        "198.18.0.1",
        "198.18.0.2",
        "198.19.0.1",
        "198.19.255.254",
    ] {
        assert!(ipv4_is_unroutable(ip), "expected {ip} to be excluded");
    }
    for ip in [
        "198.17.255.254",
        "198.20.0.1",
        "198.180.1.1",
        "192.168.1.42",
        "10.0.0.5",
        "172.16.0.5",
        "100.64.0.1",
    ] {
        assert!(!ipv4_is_unroutable(ip), "expected {ip} to be allowed");
    }
}

fn inet(name: &str, flags: u32, a: [u8; 4]) -> IfEntry {
    IfEntry {
        name: name.to_owned(),
        flags,
        addr: Some(IfSockAddr::Inet(u32::from_be_bytes(a))),
        netmask: Some(IfSockAddr::Inet(0xFFFF_FF00)),
    }
}

#[test]
fn interfaces_are_classified_deduplicated_and_ranked() {
    let up = IFF_UP | IFF_RUNNING;
    let entries = vec![
        inet("lo0", up | IFF_LOOPBACK, [127, 0, 0, 1]),
        inet("utun3", up, [100, 70, 1, 2]),
        inet("bridge100", up, [10, 0, 0, 1]),
        inet("en1", up, [192, 168, 1, 9]),
        inet("en0", up, [10, 1, 2, 3]),
        inet("en5", IFF_UP, [192, 168, 5, 5]),
        inet("en7", up, [169, 254, 3, 3]),
        inet("en8", up, [192, 168, 1, 9]),
        inet("vmnet1", up, [192, 168, 99, 1]),
        inet("zz0", up, [8, 8, 8, 8]),
    ];
    let got = interfaces_from(&entries);
    let labels: Vec<(&str, &str)> = got
        .iter()
        .map(|i| (i.name.as_str(), i.label.as_str()))
        .collect();
    assert_eq!(
        labels,
        [
            ("en0", "LAN \u{b7} 10.1.2.3"),
            ("en1", "LAN \u{b7} 192.168.1.9"),
            ("vmnet1", "LAN \u{b7} 192.168.99.1"),
            ("utun3", "VPN \u{b7} 100.70.1.2"),
            ("bridge100", "Private \u{b7} 10.0.0.1"),
            ("zz0", "zz0 \u{b7} 8.8.8.8"),
        ]
    );
}

fn iface(name: &str, address: &str) -> LanEndpoint {
    LanEndpoint {
        name: name.to_owned(),
        address: address.to_owned(),
        label: String::new(),
    }
}

#[test]
fn host_ip_resolution() {
    let active = [iface("en0", "192.168.1.10"), iface("en1", "10.0.5.7")];
    assert_eq!(advertised_ip_among(&[], Some("192.168.1.10"), None), None);
    assert_eq!(
        advertised_ip_among(&active, Some("10.0.5.7:7444"), None).as_deref(),
        Some("10.0.5.7")
    );
    assert_eq!(
        advertised_ip_among(&active, Some("host:7444"), Some("10.0.5.99")).as_deref(),
        Some("10.0.5.7")
    );
    assert_eq!(
        advertised_ip_among(&active, None, Some("10.0.9.9")).as_deref(),
        Some("10.0.5.7")
    );
    assert_eq!(
        advertised_ip_among(&active, None, Some("172.16.0.1")).as_deref(),
        Some("192.168.1.10")
    );
    assert_eq!(
        advertised_ip_among(&active, None, Some("fe80::1")).as_deref(),
        Some("192.168.1.10")
    );
}

#[test]
fn authority_and_urls() {
    assert_eq!(without_port("192.168.1.2:7444"), "192.168.1.2");
    assert_eq!(without_port("[fe80::1]:7444"), "fe80::1");
    assert_eq!(without_port("[fe80::1"), "[fe80::1");
    assert_eq!(without_port("host"), "host");
    assert_eq!(
        invite_url("10.0.0.2", 7444, "abc"),
        "http://10.0.0.2:7444/?token=abc"
    );
    assert_eq!(origin_url("10.0.0.2", 7444), "http://10.0.0.2:7444");
}

#[test]
fn config_json_and_tokens() {
    let c = LanAccess {
        enabled: true,
        port: 8000,
        token: "t".to_owned(),
    };
    assert_eq!(LanAccess::from_object(&c.to_object()), Some(c));
    assert_eq!(
        LanAccess::from_object(&object! { "enabled" => true, "port" => 70000, "token" => "" }),
        None
    );
    assert_eq!(
        LanAccess::from_object(&object! { "enabled" => 1, "port" => 1, "token" => "" }),
        None
    );
    assert_eq!(
        LanAccess::from_object(&object! { "enabled" => false, "port" => 7444.0, "token" => "x" })
            .map(|c| c.port),
        Some(7444)
    );
    let token = LanAccess::fresh_token().expect("random source");
    assert_ne!(token, "0".repeat(32));
    assert_ne!(LanAccess::fresh_token().expect("random source"), token);
    assert_eq!(token.len(), 32);
    assert!(token
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    assert!(LanAccess::tokens_match("abc", "abc"));
    assert!(!LanAccess::tokens_match("abc", "abd"));
    assert!(!LanAccess::tokens_match("abc", "ab"));
    assert!(!LanAccess::tokens_match("", ""));
}

#[test]
fn settings_round_trip_and_port_zero_default() {
    let dir = std::env::temp_dir().join(format!("net-tests-settings-{}", std::process::id()));
    let path = dir.join("sub/settings.json");
    assert_eq!(settings::read_direct(&path), LanAccess::default());
    let c = LanAccess {
        enabled: true,
        port: 0,
        token: "a/b".to_owned(),
    };
    settings::write_direct(&c, &path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        text,
        "{\n  \"directNetwork\" : {\n    \"enabled\" : true,\n    \"port\" : 0,\n    \"token\" : \"a\\/b\"\n  }\n}"
    );
    let loaded = settings::read_direct(&path);
    assert_eq!(loaded.port, LanAccess::STANDARD_PORT);
    assert_eq!(loaded.token, "a/b");
    std::fs::write(&path, "[1]").unwrap();
    assert!(settings::read_object(&path).is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn settings_path_override_variable_uses_cli_name() {
    assert_eq!(
        settings::settings_path_env_var(),
        format!(
            "{}_SETTINGS_PATH",
            polter_brand::CLI_NAME.to_ascii_uppercase()
        )
    );
}

#[cfg(unix)]
#[test]
fn settings_store_is_owner_only_and_keeps_portal_token() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("net-tests-store-{}", std::process::id()));
    let path = dir.join("new/settings.json");
    let store = settings::SettingsStore::new(&path);
    assert_eq!(store.portal_restore_token(), None);
    store.write_direct(&LanAccess::default()).unwrap();
    store
        .set_portal_restore_token(Some("secret-restore-token"))
        .unwrap();
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    assert_eq!(
        store.portal_restore_token().as_deref(),
        Some("secret-restore-token")
    );
    assert_eq!(store.read_direct(), LanAccess::default());
    // A file left with loose permissions is replaced by an owner-only one at the next write.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    store
        .update(|root| {
            root.insert("x", 1);
        })
        .unwrap();
    assert_eq!(mode(&path), 0o600);
    let public = settings::without_secrets(&store.read_object());
    assert!(public.get(settings::PORTAL_RESTORE_TOKEN_KEY).is_none());
    assert!(public.get("directNetwork").is_some());
    assert!(!format!("{store:?}").contains("secret"));
    store.set_portal_restore_token(None).unwrap();
    assert_eq!(store.portal_restore_token(), None);
    assert!(!std::fs::read_to_string(&path).unwrap().contains("secret"));
    // No temporary file is left; the lock file shared with other processes stays.
    let mut leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    leftovers.sort();
    assert_eq!(leftovers, ["settings.json", "settings.json.lock"]);
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(target_os = "windows")]
#[test]
fn settings_store_is_user_only_on_windows() {
    let dir = std::env::temp_dir().join(format!("net-tests-store-win-{}", std::process::id()));
    let path = dir.join("new").join("settings.json");
    let store = settings::SettingsStore::new(&path);
    store.write_direct(&LanAccess::default()).unwrap();
    store
        .set_portal_restore_token(Some("secret-restore-token"))
        .unwrap();
    assert!(polter_win_system::settings::is_user_only(&path));
    assert!(polter_win_system::settings::is_user_only(
        path.parent().unwrap()
    ));
    assert_eq!(
        store.portal_restore_token().as_deref(),
        Some("secret-restore-token")
    );
    store.set_portal_restore_token(None).unwrap();
    assert!(!std::fs::read_to_string(&path).unwrap().contains("secret"));
    let _ = std::fs::remove_dir_all(dir);
}
