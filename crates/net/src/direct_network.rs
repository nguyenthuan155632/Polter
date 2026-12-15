//! Direct (LAN / VPN) mode: configuration, interface addresses and share URLs.

use std::io::Read;

use polter_json::{Object, Value};

use crate::ffi::{self, IfEntry, IfSockAddr};
use crate::support::insertion_sorted;

/// Settings of direct mode, stored under `directNetwork` in the settings file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectNetworkConfig {
    /// Direct listener enabled.
    pub enabled: bool,
    /// TCP port of the direct listener.
    pub port: u16,
    /// Access token required by direct clients.
    pub token: String,
}

impl Default for DirectNetworkConfig {
    fn default() -> Self {
        DirectNetworkConfig {
            enabled: false,
            port: DirectNetworkConfig::DEFAULT_PORT,
            token: String::new(),
        }
    }
}

impl DirectNetworkConfig {
    /// Default direct listener port.
    pub const DEFAULT_PORT: u16 = 7444;

    /// JSON form: `enabled`, `port`, `token`.
    pub fn to_object(&self) -> Object {
        polter_json::object! {
            "enabled" => self.enabled,
            "port" => self.port,
            "token" => self.token.as_str(),
        }
    }

    /// Parses the JSON form; `None` if a field is missing, mistyped or the port is out of range.
    pub fn from_object(dict: &Object) -> Option<Self> {
        let enabled = dict.bool("enabled")?;
        let port = dict.int("port").filter(|p| (0..=65535).contains(p))?;
        let token = dict.str("token")?;
        Some(DirectNetworkConfig {
            enabled,
            port: port as u16,
            token: token.to_owned(),
        })
    }

    /// 32 lowercase hex characters from 16 random bytes (zeros if the random source fails).
    pub fn generate_token() -> String {
        let mut bytes = [0u8; 16];
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            if f.read_exact(&mut bytes).is_err() {
                bytes = [0u8; 16];
            }
        }
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Byte comparison whose time does not depend on where the inputs differ; empty never matches.
    pub fn constant_time_equal(a: &str, b: &str) -> bool {
        let lhs = a.as_bytes();
        let rhs = b.as_bytes();
        if lhs.is_empty() || lhs.len() != rhs.len() {
            return false;
        }
        let mut diff = 0u8;
        for i in 0..lhs.len() {
            diff |= lhs[i] ^ rhs[i];
        }
        diff == 0
    }
}

impl From<&DirectNetworkConfig> for Value {
    fn from(c: &DirectNetworkConfig) -> Self {
        Value::Object(c.to_object())
    }
}

/// An IPv4 address the direct listener can be reached on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectNetworkInterface {
    /// Interface name, e.g. `en0`.
    pub name: String,
    /// IPv4 address.
    pub address: String,
    /// Display label, e.g. `LAN · 192.168.1.2`.
    pub label: String,
}

/// Up, running, non-loopback IPv4 addresses, best first (wired/Wi-Fi LAN, LAN, VPN, private, other).
pub fn interfaces() -> Vec<DirectNetworkInterface> {
    interfaces_from(&ffi::interface_entries())
}

/// [`interfaces`] over a given list of interface entries.
pub fn interfaces_from(entries: &[IfEntry]) -> Vec<DirectNetworkInterface> {
    let mut seen: Vec<String> = Vec::new();
    let mut results = Vec::new();
    for e in entries {
        let flags = e.flags;
        if flags & ffi::IFF_UP == 0
            || flags & ffi::IFF_RUNNING == 0
            || flags & ffi::IFF_LOOPBACK != 0
        {
            continue;
        }
        let Some(IfSockAddr::Inet(addr)) = e.addr else {
            continue;
        };
        let ip = crate::wake_on_lan::format_ipv4(addr);
        if is_excluded_ipv4(&ip) || seen.contains(&ip) {
            continue;
        }
        seen.push(ip.clone());
        let kind = classify(&ip, &e.name);
        results.push(DirectNetworkInterface {
            name: e.name.clone(),
            label: format!("{kind} \u{b7} {ip}"),
            address: ip,
        });
    }
    insertion_sorted(&results, |lhs, rhs| {
        let l_rank = sort_rank(lhs);
        let r_rank = sort_rank(rhs);
        if l_rank != r_rank {
            return l_rank < r_rank;
        }
        if lhs.name != rhs.name {
            return lhs.name < rhs.name;
        }
        lhs.address < rhs.address
    })
}

/// Host address to advertise to a direct client: the Host header's IP if local, else
/// the interface sharing the client's /24, then /16, then the best interface.
pub fn resolve_host_ip(host_header: Option<&str>, client_ip: Option<&str>) -> Option<String> {
    resolve_host_ip_from(&interfaces(), host_header, client_ip)
}

/// [`resolve_host_ip`] over a given interface list.
pub fn resolve_host_ip_from(
    active: &[DirectNetworkInterface],
    host_header: Option<&str>,
    client_ip: Option<&str>,
) -> Option<String> {
    if active.is_empty() {
        return None;
    }
    if let Some(raw_host) = host_header {
        let host = strip_port(raw_host);
        if let Some(m) = active.iter().find(|i| i.address == host) {
            return Some(m.address.clone());
        }
    }
    if let Some(client_ip) = client_ip {
        let parts: Vec<&str> = client_ip.split('.').filter(|s| !s.is_empty()).collect();
        if parts.len() == 4 {
            let prefix24 = parts[..3].join(".") + ".";
            if let Some(m) = active.iter().find(|i| i.address.starts_with(&prefix24)) {
                return Some(m.address.clone());
            }
            let prefix16 = parts[..2].join(".") + ".";
            if let Some(m) = active.iter().find(|i| i.address.starts_with(&prefix16)) {
                return Some(m.address.clone());
            }
        }
    }
    active.first().map(|i| i.address.clone())
}

/// `http://<ip>:<port>/?token=<token>`.
pub fn share_url(ip: &str, port: u16, token: &str) -> String {
    format!("http://{ip}:{port}/?token={token}")
}

/// `http://<ip>:<port>`.
pub fn base_url(ip: &str, port: u16) -> String {
    format!("http://{ip}:{port}")
}

/// Loopback, link-local and the 198.18.0.0/15 benchmark range are never offered.
pub fn is_excluded_ipv4(ip: &str) -> bool {
    ip.starts_with("127.")
        || ip.starts_with("169.254.")
        || ip.starts_with("198.18.")
        || ip.starts_with("198.19.")
}

/// Host part of an authority: inside `[...]` for IPv6, else before the last `:`.
pub fn strip_port(authority: &str) -> String {
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return rest[..end].to_owned();
        }
        return authority.to_owned();
    }
    if let Some(colon) = authority.rfind(':') {
        return authority[..colon].to_owned();
    }
    authority.to_owned()
}

fn classify(ip: &str, interface_name: &str) -> String {
    let parts: Vec<i64> = ip
        .split('.')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect();
    if parts.len() == 4 {
        if parts[0] == 100 && (64..=127).contains(&parts[1]) {
            return "VPN".to_owned();
        }
        if interface_name.starts_with("utun")
            || interface_name.starts_with("wg")
            || interface_name.starts_with("zt")
        {
            return "VPN".to_owned();
        }
        if parts[0] == 192 && parts[1] == 168 {
            return "LAN".to_owned();
        }
        if parts[0] == 10 || (parts[0] == 172 && (16..=31).contains(&parts[1])) {
            return if interface_name.starts_with("en") {
                "LAN"
            } else {
                "Private"
            }
            .to_owned();
        }
    }
    interface_name.to_owned()
}

fn sort_rank(item: &DirectNetworkInterface) -> i32 {
    if item.label.starts_with("LAN") && item.name.starts_with("en") {
        return 0;
    }
    if item.label.starts_with("LAN") {
        return 1;
    }
    if item.label.starts_with("VPN") {
        return 2;
    }
    if item.label.starts_with("Private") {
        return 3;
    }
    4
}
