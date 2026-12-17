//! Direct (LAN / VPN) mode: configuration, interface addresses and share URLs.

#[cfg(unix)]
use std::io::Read;

use polter_json::{Object, Value};

use crate::ffi::{self, IfEntry, IfSockAddr};
use crate::support::stable_sorted;
use crate::wol::is_primary_interface_name;

/// Settings of direct mode, stored under `directNetwork` in the settings file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanAccess {
    /// Direct listener enabled.
    pub enabled: bool,
    /// TCP port of the direct listener.
    pub port: u16,
    /// Access token required by direct clients.
    pub token: String,
}

impl Default for LanAccess {
    fn default() -> Self {
        LanAccess {
            enabled: false,
            port: LanAccess::STANDARD_PORT,
            token: String::new(),
        }
    }
}

impl LanAccess {
    /// Default direct listener port.
    pub const STANDARD_PORT: u16 = 7444;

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
        Some(LanAccess {
            enabled,
            port: port as u16,
            token: token.to_owned(),
        })
    }

    /// 32 lowercase hex characters from 16 random bytes. Fails when the system's random source
    /// cannot be read: a predictable token would let anyone on the network in.
    pub fn fresh_token() -> std::io::Result<String> {
        let mut bytes = [0u8; 16];
        read_random(&mut bytes)?;
        token_text(&bytes)
    }

    /// Byte comparison whose time does not depend on where the inputs differ; empty never matches.
    pub fn tokens_match(a: &str, b: &str) -> bool {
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

#[cfg(unix)]
fn read_random(bytes: &mut [u8]) -> std::io::Result<()> {
    std::fs::File::open("/dev/urandom")?.read_exact(bytes)
}

#[cfg(target_os = "windows")]
fn read_random(bytes: &mut [u8]) -> std::io::Result<()> {
    if polter_win_system::random::fill_random(bytes) {
        Ok(())
    } else {
        Err(std::io::Error::other("The system's random source failed."))
    }
}

/// Lowercase hex of random bytes; refuses all zeros, which only a broken source gives.
fn token_text(bytes: &[u8]) -> std::io::Result<String> {
    if bytes.iter().all(|b| *b == 0) {
        return Err(std::io::Error::other(
            "The system's random source returned no randomness.",
        ));
    }
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

impl From<&LanAccess> for Value {
    fn from(c: &LanAccess) -> Self {
        Value::Object(c.to_object())
    }
}

/// An IPv4 address the direct listener can be reached on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanEndpoint {
    /// Interface name, e.g. `en0`.
    pub name: String,
    /// IPv4 address.
    pub address: String,
    /// Display label, e.g. `LAN · 192.168.1.2`.
    pub label: String,
}

/// Up, running, non-loopback IPv4 addresses, best first (wired/Wi-Fi LAN, LAN, VPN, private, other).
pub fn interfaces() -> Vec<LanEndpoint> {
    interfaces_from(&ffi::interface_entries())
}

/// [`interfaces`] over a given list of interface entries.
pub fn interfaces_from(entries: &[IfEntry]) -> Vec<LanEndpoint> {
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
        let ip = crate::wol::dotted_quad(addr);
        if ipv4_is_unroutable(&ip) || seen.contains(&ip) {
            continue;
        }
        seen.push(ip.clone());
        let kind = classify(&ip, &e.name);
        results.push(LanEndpoint {
            name: e.name.clone(),
            label: format!("{kind} \u{b7} {ip}"),
            address: ip,
        });
    }
    stable_sorted(&results, |lhs, rhs| {
        let left_order = interface_order(lhs);
        let right_order = interface_order(rhs);
        if left_order != right_order {
            return left_order < right_order;
        }
        if lhs.name != rhs.name {
            return lhs.name < rhs.name;
        }
        lhs.address < rhs.address
    })
}

/// Host address to advertise to a direct client: the Host header's IP if local, else
/// the interface sharing the caller's /24, then /16, then the best interface.
pub fn advertised_ip(authority: Option<&str>, caller: Option<&str>) -> Option<String> {
    advertised_ip_among(&interfaces(), authority, caller)
}

/// [`advertised_ip`] over a given interface list.
pub fn advertised_ip_among(
    active: &[LanEndpoint],
    authority: Option<&str>,
    caller: Option<&str>,
) -> Option<String> {
    let named = authority.map(without_port);
    let by_name = named
        .as_deref()
        .and_then(|host| active.iter().find(|i| i.address == host));
    let octets: Vec<&str> = caller
        .map(|ip| ip.split('.').filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    let by_subnet = || {
        if octets.len() != 4 {
            return None;
        }
        [3, 2].into_iter().find_map(|kept| {
            let prefix = octets[..kept].join(".") + ".";
            active.iter().find(|i| i.address.starts_with(&prefix))
        })
    };
    by_name
        .or_else(by_subnet)
        .or_else(|| active.first())
        .map(|i| i.address.clone())
}

/// `http://<ip>:<port>/?token=<token>`.
pub fn invite_url(ip: &str, port: u16, token: &str) -> String {
    format!("http://{ip}:{port}/?token={token}")
}

/// `http://<ip>:<port>`.
pub fn origin_url(ip: &str, port: u16) -> String {
    format!("http://{ip}:{port}")
}

/// Loopback, link-local and the 198.18.0.0/15 benchmark range are never offered.
pub fn ipv4_is_unroutable(ip: &str) -> bool {
    ip.starts_with("127.")
        || ip.starts_with("169.254.")
        || ip.starts_with("198.18.")
        || ip.starts_with("198.19.")
}

/// Host part of an authority: inside `[...]` for IPv6, else before the last `:`.
pub fn without_port(authority: &str) -> String {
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
        if ["utun", "wg", "zt", "tailscale", "tun"]
            .iter()
            .any(|p| interface_name.starts_with(p))
        {
            return "VPN".to_owned();
        }
        if parts[0] == 192 && parts[1] == 168 {
            return "LAN".to_owned();
        }
        if parts[0] == 10 || (parts[0] == 172 && (16..=31).contains(&parts[1])) {
            return if is_primary_interface_name(interface_name) {
                "LAN"
            } else {
                "Private"
            }
            .to_owned();
        }
    }
    interface_name.to_owned()
}

fn interface_order(item: &LanEndpoint) -> i32 {
    if item.label.starts_with("LAN") && is_primary_interface_name(&item.name) {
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

#[cfg(test)]
mod tests {
    use super::token_text;

    #[test]
    fn all_zero_bytes_never_become_a_token() {
        assert!(token_text(&[0u8; 16]).is_err());
        assert_eq!(token_text(&[0xab, 0x01]).ok().as_deref(), Some("ab01"));
    }
}
