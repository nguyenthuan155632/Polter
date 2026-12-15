//! Wake-on-LAN: MAC and subnet helpers, LAN discovery, magic packets, relay through peers
//! and the cache of peers' LAN interfaces in the settings file.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, UdpSocket};
use std::path::Path;
use std::time::Duration;

use polter_brand::APP_NAME;
use polter_json::{Object, Value};

use crate::error::{os_error_text, Error, PlatformError};
use crate::ffi::{self, IfEntry, IfSockAddr};
use crate::http::{self, HttpRequest};
use crate::peer_discovery::DesktopPeer;
use crate::support::insertion_sorted;

/// Length of a magic packet: 6 bytes of 0xFF and 16 copies of the MAC.
pub const MAGIC_PACKET_LENGTH: usize = 102;
/// UDP port magic packets are sent to.
pub const WOL_PORT: u16 = 9;

const INVALID_MAC: &str = "Invalid MAC address. Expected XX:XX:XX:XX:XX:XX.";

/// A LAN interface of a host: MAC, IPv4, broadcast and CIDR subnet.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LanInterface {
    /// Interface name (not part of the JSON form).
    pub name: String,
    /// MAC, `XX:XX:XX:XX:XX:XX` uppercase.
    pub mac: String,
    /// IPv4 address.
    pub ip: String,
    /// Broadcast address.
    pub broadcast: String,
    /// Subnet in CIDR form, or empty.
    pub subnet: String,
}

impl LanInterface {
    /// Interface with an empty name.
    pub fn new(mac: &str, ip: &str, broadcast: &str, subnet: &str) -> Self {
        LanInterface {
            name: String::new(),
            mac: mac.to_owned(),
            ip: ip.to_owned(),
            broadcast: broadcast.to_owned(),
            subnet: subnet.to_owned(),
        }
    }

    /// JSON form: `mac`, `ip`, `broadcast`, `subnet`.
    pub fn to_object(&self) -> Object {
        polter_json::object! {
            "mac" => self.mac.as_str(),
            "ip" => self.ip.as_str(),
            "broadcast" => self.broadcast.as_str(),
            "subnet" => self.subnet.as_str(),
        }
    }

    /// Parses and validates the JSON form (MAC normalized; IP, broadcast and subnet checked).
    pub fn from_object(dict: &Object) -> Option<Self> {
        let mac = normalize_mac(dict.str("mac")?)?;
        let ip = dict.str("ip")?;
        parse_ipv4(ip)?;
        let broadcast = dict.str("broadcast")?;
        if !is_valid_broadcast_ipv4(broadcast) {
            return None;
        }
        let subnet = dict.str("subnet").unwrap_or("");
        if !subnet.is_empty() && parse_cidr(subnet).is_none() {
            return None;
        }
        Some(LanInterface {
            name: dict.str("name").unwrap_or("").to_owned(),
            mac,
            ip: ip.to_owned(),
            broadcast: broadcast.to_owned(),
            subnet: subnet.to_owned(),
        })
    }

    /// Parses a JSON array of interfaces: if any element is not an
    /// object the whole list is empty; invalid objects are skipped.
    pub fn list_from_value(value: Option<&Value>) -> Vec<LanInterface> {
        value
            .and_then(Value::as_object_array)
            .unwrap_or_default()
            .into_iter()
            .filter_map(LanInterface::from_object)
            .collect()
    }
}

/// Cached Wake-on-LAN data of a peer (`wolPeers.<id>` in the settings file).
#[derive(Debug, Clone, PartialEq)]
pub struct CachedPeerWol {
    /// Node ID.
    pub id: String,
    /// Display name.
    pub name: String,
    /// DNS name.
    pub dns: String,
    /// Device type, if known.
    pub device_type: Option<String>,
    /// Primary MAC.
    pub mac: String,
    /// Primary IPv4.
    pub ip: String,
    /// Primary broadcast.
    pub broadcast: String,
    /// Primary subnet.
    pub subnet: String,
    /// All LAN interfaces.
    pub lan: Vec<LanInterface>,
    /// Seconds since 1970 of the last update.
    pub updated_at: f64,
}

impl CachedPeerWol {
    /// JSON form (`deviceType` only when non-empty).
    pub fn to_object(&self) -> Object {
        let mut dict = polter_json::object! {
            "name" => self.name.as_str(),
            "dns" => self.dns.as_str(),
            "mac" => self.mac.as_str(),
            "ip" => self.ip.as_str(),
            "broadcast" => self.broadcast.as_str(),
            "subnet" => self.subnet.as_str(),
            "lan" => Value::Array(self.lan.iter().map(|l| Value::Object(l.to_object())).collect()),
            "updatedAt" => self.updated_at,
        };
        if let Some(dt) = &self.device_type {
            if !dt.is_empty() {
                dict.insert("deviceType", dt.as_str());
            }
        }
        dict
    }

    /// Parses the JSON form; requires a non-empty name and a valid MAC. Without a valid
    /// `lan` list, the primary fields form the only interface when they are valid.
    pub fn from_object(id: &str, dict: &Object) -> Option<Self> {
        let name = dict.str("name").filter(|n| !n.is_empty())?;
        let mac = normalize_mac(dict.str("mac")?)?;
        let ip = dict.str("ip").unwrap_or("");
        let broadcast = dict.str("broadcast").unwrap_or("");
        let subnet = dict.str("subnet").unwrap_or("");
        let mut lan = LanInterface::list_from_value(dict.get("lan"));
        if lan.is_empty() && parse_ipv4(ip).is_some() && is_valid_broadcast_ipv4(broadcast) {
            lan = vec![LanInterface::new(&mac, ip, broadcast, subnet)];
        }
        Some(CachedPeerWol {
            id: id.to_owned(),
            name: name.to_owned(),
            dns: dict.str("dns").unwrap_or("").to_owned(),
            device_type: dict.str("deviceType").map(str::to_owned),
            mac,
            ip: ip.to_owned(),
            broadcast: broadcast.to_owned(),
            subnet: subnet.to_owned(),
            lan,
            updated_at: dict.double("updatedAt").unwrap_or(0.0),
        })
    }
}

/// Outcome of a wake: the MAC woken and who sent the packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeResult {
    /// Normalized MAC.
    pub mac: String,
    /// Device that sent the packet.
    pub via: String,
    /// True if a peer sent it.
    pub relayed: bool,
}

// MAC parsing and magic packet

/// Parses `XX:XX:XX:XX:XX:XX` (hex, either case); rejects all-zero and broadcast MACs.
pub fn parse_mac(raw: &str) -> Option<[u8; 6]> {
    let bytes = raw.as_bytes();
    if bytes.len() != 17 {
        return None;
    }
    let mut mac = [0u8; 6];
    for (i, slot) in mac.iter_mut().enumerate() {
        if i > 0 && bytes[i * 3 - 1] != b':' {
            return None;
        }
        let hi = hex_nibble(bytes[i * 3])?;
        let lo = hex_nibble(bytes[i * 3 + 1])?;
        *slot = (hi << 4) | lo;
    }
    if mac.iter().all(|&b| b == 0x00) || mac.iter().all(|&b| b == 0xFF) {
        return None;
    }
    Some(mac)
}

/// Uppercase canonical form of a valid MAC.
pub fn normalize_mac(raw: &str) -> Option<String> {
    parse_mac(raw).map(|m| format_mac(&m))
}

/// `XX:XX:XX:XX:XX:XX`, uppercase hex.
pub fn format_mac(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// Magic packet for 6 MAC bytes; `None` for any other length.
pub fn magic_packet_from_bytes(mac_bytes: &[u8]) -> Option<Vec<u8>> {
    if mac_bytes.len() != 6 {
        return None;
    }
    let mut bytes = vec![0xFFu8; 6];
    bytes.reserve(MAGIC_PACKET_LENGTH - 6);
    for _ in 0..16 {
        bytes.extend_from_slice(mac_bytes);
    }
    Some(bytes)
}

/// Magic packet for a MAC string.
pub fn magic_packet(mac: &str) -> Option<Vec<u8>> {
    parse_mac(mac).and_then(|m| magic_packet_from_bytes(&m))
}

fn hex_nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

// IPv4 and subnet helpers

/// Parses a canonical dotted-quad IPv4 address into host order.
pub fn parse_ipv4(ip: &str) -> Option<u32> {
    let addr: Ipv4Addr = ip.parse().ok()?;
    let val = u32::from(addr);
    (format_ipv4(val) == ip).then_some(val)
}

/// Dotted-quad text of a host-order address.
pub fn format_ipv4(addr: u32) -> String {
    format!(
        "{}.{}.{}.{}",
        (addr >> 24) & 0xFF,
        (addr >> 16) & 0xFF,
        (addr >> 8) & 0xFF,
        addr & 0xFF
    )
}

/// Valid IPv4, not 0.0.0.0 and not in 127.0.0.0/8.
pub fn is_valid_broadcast_ipv4(ip: &str) -> bool {
    match parse_ipv4(ip) {
        Some(addr) => addr != 0 && (addr >> 24) != 127,
        None => false,
    }
}

/// Valid broadcast that is 255.255.255.255 or the broadcast of one of `local_lans`.
pub fn is_allowed_local_broadcast(ip: &str, local_lans: &[LanInterface]) -> bool {
    is_valid_broadcast_ipv4(ip)
        && (ip == "255.255.255.255" || local_lans.iter().any(|l| l.broadcast == ip))
}

/// A subnet computed from an address and mask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subnet {
    /// Network address.
    pub network: u32,
    /// Broadcast address.
    pub broadcast: u32,
    /// Prefix length, 1..=30.
    pub prefix_length: u32,
    /// `a.b.c.d/n`.
    pub cidr: String,
}

/// Subnet of `ip` under a contiguous `mask` with a prefix of 1..=30 bits.
pub fn compute_subnet(ip: u32, mask: u32) -> Option<Subnet> {
    let prefix = mask.count_ones();
    if !(1..=30).contains(&prefix) || mask != (!0u32 << (32 - prefix)) {
        return None;
    }
    let network = ip & mask;
    Some(Subnet {
        network,
        broadcast: network | !mask,
        prefix_length: prefix,
        cidr: format!("{}/{}", format_ipv4(network), prefix),
    })
}

/// A parsed CIDR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    /// Network address (host bits cleared).
    pub network: u32,
    /// Mask.
    pub mask: u32,
    /// Prefix length, 1..=30.
    pub prefix_length: u32,
}

/// Parses `a.b.c.d/n` with n in 1..=30.
pub fn parse_cidr(cidr: &str) -> Option<Cidr> {
    let parts: Vec<&str> = cidr.split('/').collect();
    if parts.len() != 2 {
        return None;
    }
    let ip = parse_ipv4(parts[0])?;
    let prefix: i64 = parts[1].parse().ok()?;
    if !(1..=30).contains(&prefix) {
        return None;
    }
    let mask = !0u32 << (32 - prefix as u32);
    Some(Cidr {
        network: ip & mask,
        mask,
        prefix_length: prefix as u32,
    })
}

/// True if `ip` lies in `cidr`.
pub fn ip_in_subnet(ip: &str, cidr: &str) -> bool {
    match (parse_ipv4(ip), parse_cidr(cidr)) {
        (Some(addr), Some(p)) => (addr & p.mask) == p.network,
        _ => false,
    }
}

/// True if both CIDRs name the same network and prefix.
pub fn subnets_match(lhs: &str, rhs: &str) -> bool {
    match (parse_cidr(lhs), parse_cidr(rhs)) {
        (Some(a), Some(b)) => a.network == b.network && a.prefix_length == b.prefix_length,
        _ => false,
    }
}

/// True if any interface is on `subnet` or contains `ip`.
pub fn matches_subnet(interfaces: &[LanInterface], subnet: Option<&str>, ip: Option<&str>) -> bool {
    interfaces.iter().any(|iface| {
        let by_subnet = subnet.is_some_and(|s| {
            !s.is_empty()
                && ((!iface.subnet.is_empty() && subnets_match(&iface.subnet, s))
                    || ip_in_subnet(&iface.ip, s))
        });
        let by_ip = ip.is_some_and(|i| {
            !i.is_empty() && !iface.subnet.is_empty() && ip_in_subnet(i, &iface.subnet)
        });
        by_subnet || by_ip
    })
}

// Active LAN interface discovery

const EXCLUDED_PREFIXES: [&str; 17] = [
    "lo", "utun", "awdl", "llw", "anpi", "bridge", "wg", "zt", "tun", "tap", "gif", "stf", "ipsec",
    "ppp", "feth", "vmenet", "ap",
];

/// Physical-looking IPv4 LAN interfaces with a MAC, best first (`en*` and private ranges first).
pub fn active_lan_interfaces() -> Vec<LanInterface> {
    active_lan_interfaces_from(&ffi::interface_entries())
}

/// [`active_lan_interfaces`] over a given list of interface entries.
pub fn active_lan_interfaces_from(entries: &[IfEntry]) -> Vec<LanInterface> {
    let is_excluded_name = |n: &str| EXCLUDED_PREFIXES.iter().any(|p| n.starts_with(p));

    let mut mac_by_name: Vec<(String, String)> = Vec::new();
    for e in entries {
        let Some(IfSockAddr::Link { nlen, alen, data }) = &e.addr else {
            continue;
        };
        if is_excluded_name(&e.name) || *alen != 6 {
            continue;
        }
        let nlen = *nlen as usize;
        if nlen + 6 > data.len() {
            continue;
        }
        let raw = &data[nlen..nlen + 6];
        if raw.iter().all(|&b| b == 0) || raw.iter().all(|&b| b == 0xFF) || raw[0] & 0x01 != 0 {
            continue;
        }
        let mac = format_mac(raw);
        match mac_by_name.iter_mut().find(|(n, _)| *n == e.name) {
            Some(slot) => slot.1 = mac,
            None => mac_by_name.push((e.name.clone(), mac)),
        }
    }

    let mut seen: Vec<String> = Vec::new();
    let mut ranked: Vec<(LanInterface, u32)> = Vec::new();
    let up_running = ffi::IFF_UP | ffi::IFF_RUNNING;
    for e in entries {
        if e.flags & up_running != up_running
            || e.flags & (ffi::IFF_LOOPBACK | ffi::IFF_POINTOPOINT) != 0
        {
            continue;
        }
        let (Some(IfSockAddr::Inet(ip_val)), Some(IfSockAddr::Inet(mask_val))) =
            (&e.addr, &e.netmask)
        else {
            continue;
        };
        if is_excluded_name(&e.name) {
            continue;
        }
        let Some(mac) = mac_by_name
            .iter()
            .find(|(n, _)| *n == e.name)
            .map(|(_, m)| m.clone())
        else {
            continue;
        };
        let a = (ip_val >> 24) & 0xFF;
        let b = (ip_val >> 16) & 0xFF;
        let excluded = a == 0
            || a == 127
            || (a == 169 && b == 254)
            || (a == 100 && (64..=127).contains(&b))
            || (a == 198 && (b == 18 || b == 19));
        if excluded {
            continue;
        }
        let Some(sub) = compute_subnet(*ip_val, *mask_val) else {
            continue;
        };
        let ip_str = format_ipv4(*ip_val);
        let key = format!("{mac}|{ip_str}");
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let is_priv = a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168);
        let rank = (if e.name.starts_with("en") { 0 } else { 2 }) + u32::from(!is_priv);
        ranked.push((
            LanInterface {
                name: e.name.clone(),
                mac,
                ip: ip_str,
                broadcast: format_ipv4(sub.broadcast),
                subnet: sub.cidr,
            },
            rank,
        ));
    }
    insertion_sorted(&ranked, |l, r| {
        (l.1, &l.0.name, &l.0.ip) < (r.1, &r.0.name, &r.0.ip)
    })
    .into_iter()
    .map(|(i, _)| i)
    .collect()
}

// UDP magic packet transmission

/// Sends the magic packet for `mac` to `broadcast` (must be a local LAN broadcast or
/// 255.255.255.255) or to every local LAN broadcast, and always to 255.255.255.255.
pub fn send_magic_packet(
    mac: &str,
    broadcast: Option<&str>,
    local_lans: Option<&[LanInterface]>,
) -> Result<(), Error> {
    let Some(packet) = magic_packet(mac) else {
        return Err(PlatformError::new(INVALID_MAC, 400).into());
    };
    let discovered;
    let active_lans: &[LanInterface] = match local_lans {
        Some(l) => l,
        None => {
            discovered = active_lan_interfaces();
            &discovered
        }
    };
    let mut targets: Vec<String> = Vec::new();
    let mut push = |t: &str| {
        if !targets.iter().any(|x| x == t) {
            targets.push(t.to_owned());
        }
    };
    match broadcast {
        Some(b) if !b.is_empty() => {
            if !is_allowed_local_broadcast(b, active_lans) {
                return Err(PlatformError::new(
                    "Broadcast address must match a local LAN broadcast address or 255.255.255.255.",
                    400,
                )
                .into());
            }
            push(b);
        }
        _ => active_lans.iter().for_each(|l| push(&l.broadcast)),
    }
    push("255.255.255.255");

    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|e| {
        Error::from(PlatformError::new(
            format!("Could not create UDP socket: {}", os_error_text(&e)),
            500,
        ))
    })?;
    socket.set_broadcast(true).map_err(|e| {
        Error::from(PlatformError::new(
            format!("Could not enable UDP broadcast: {}", os_error_text(&e)),
            500,
        ))
    })?;
    let mut sent_count = 0;
    let mut last_error: Option<std::io::Error> = None;
    for target in &targets {
        let Ok(addr) = target.parse::<Ipv4Addr>() else {
            continue;
        };
        match socket.send_to(&packet, (addr, WOL_PORT)) {
            Ok(n) if n == packet.len() => sent_count += 1,
            Ok(_) => {}
            Err(e) => last_error = Some(e),
        }
    }
    if sent_count == 0 {
        let detail = match &last_error {
            Some(e) => os_error_text(e),
            None => "UDP send failed".to_owned(),
        };
        return Err(PlatformError::new(
            format!("Could not send Wake-on-LAN packet: {detail}"),
            500,
        )
        .into());
    }
    Ok(())
}

// Local vs relay routing

/// Asks the peer at `peer_url` to send the packet (`POST /api/wake`); returns who sent it.
pub fn relay_wake(peer_url: &str, mac: &str, broadcast: Option<&str>) -> Result<String, Error> {
    let mut payload = polter_json::object! { "mac" => mac };
    if let Some(b) = broadcast {
        if !b.is_empty() {
            payload.insert("broadcast", b);
        }
    }
    let body =
        polter_json::to_vec(&Value::Object(payload)).map_err(|e| Error::Io(e.to_string()))?;
    let request = HttpRequest {
        method: "POST".to_owned(),
        url: http::append_path_component(peer_url, "api/wake"),
        headers: vec![
            ("Origin".to_owned(), peer_url.to_owned()),
            ("Content-Type".to_owned(), "application/json".to_owned()),
        ],
        body: Some(body),
        timeout: Duration::from_secs(5),
    };
    let response = http::send(&request).map_err(Error::Io)?;
    let dict = polter_json::parse_object(&response.body);
    if response.status != 200 {
        let message = dict
            .as_ref()
            .and_then(|d| d.str("error"))
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Relay host returned HTTP {}.", response.status));
        return Err(PlatformError::new(message, 502).into());
    }
    if let Some(via) = dict.as_ref().and_then(|d| d.str("via")) {
        if !via.is_empty() {
            return Ok(via.to_owned());
        }
    }
    Ok(http::url_host(peer_url).unwrap_or_else(|| "peer".to_owned()))
}

/// Sends a packet locally: `(mac, broadcast)`.
pub type LocalSender<'a> = &'a dyn Fn(&str, Option<&str>) -> Result<(), Error>;
/// Relays through a peer: `(peer url, mac, broadcast)`, returns who sent it.
pub type RelaySender<'a> = &'a dyn Fn(&str, &str, Option<&str>) -> Result<String, Error>;

/// Who can wake and how: peers for relaying, this device's name and LANs, injectable senders.
#[derive(Clone, Copy)]
pub struct WakeContext<'a> {
    /// Known peers; available ones on the target LAN can relay.
    pub online_peers: &'a [DesktopPeer],
    /// Name reported when this device sends the packet.
    pub local_device_name: &'a str,
    /// This device's LANs; discovered when `None`.
    pub local_lans: Option<&'a [LanInterface]>,
    /// Local sender; [`send_magic_packet`] when `None`.
    pub local_sender: Option<LocalSender<'a>>,
    /// Relay sender; [`relay_wake`] when `None`.
    pub relay_sender: Option<RelaySender<'a>>,
}

impl<'a> WakeContext<'a> {
    /// Context with default senders and discovered LANs.
    pub fn new(online_peers: &'a [DesktopPeer], local_device_name: &'a str) -> Self {
        WakeContext {
            online_peers,
            local_device_name,
            local_lans: None,
            local_sender: None,
            relay_sender: None,
        }
    }
}

/// Wakes `mac` on the given broadcast/subnet/IP, locally if this device is on that LAN, else through a peer.
pub fn wake(
    mac: &str,
    broadcast: Option<&str>,
    subnet: Option<&str>,
    target_ip: Option<&str>,
    ctx: &WakeContext<'_>,
) -> Result<WakeResult, Error> {
    let Some(normalized) = normalize_mac(mac) else {
        return Err(PlatformError::new(INVALID_MAC, 400).into());
    };
    let iface = LanInterface::new(
        &normalized,
        target_ip.unwrap_or(""),
        broadcast.unwrap_or(""),
        subnet.unwrap_or(""),
    );
    wake_interfaces(&[iface], broadcast, ctx)
}

fn effective_broadcast<'a>(override_: Option<&'a str>, iface: &'a LanInterface) -> Option<&'a str> {
    if let Some(o) = override_ {
        if !o.is_empty() {
            return Some(o);
        }
    }
    if iface.broadcast.is_empty() {
        None
    } else {
        Some(&iface.broadcast)
    }
}

fn try_local_wake(
    interfaces: &[LanInterface],
    broadcast_override: Option<&str>,
    ctx: &WakeContext<'_>,
) -> Result<Option<WakeResult>, Error> {
    if interfaces.is_empty() {
        return Err(
            PlatformError::new("No cached LAN interfaces available for Wake-on-LAN.", 404).into(),
        );
    }
    if let Some(o) = broadcast_override {
        if !o.is_empty() && !is_valid_broadcast_ipv4(o) {
            return Err(PlatformError::new("Invalid broadcast IPv4 address.", 400).into());
        }
    }
    let discovered;
    let current_lans: &[LanInterface] = match ctx.local_lans {
        Some(l) => l,
        None => {
            discovered = active_lan_interfaces();
            &discovered
        }
    };
    for iface in interfaces {
        if (iface.subnet.is_empty() && iface.ip.is_empty())
            || matches_subnet(current_lans, Some(&iface.subnet), Some(&iface.ip))
        {
            let bcast = effective_broadcast(broadcast_override, iface);
            match ctx.local_sender {
                Some(sender) => sender(&iface.mac, bcast)?,
                None => send_magic_packet(&iface.mac, bcast, None)?,
            }
            return Ok(Some(WakeResult {
                mac: iface.mac.clone(),
                via: ctx.local_device_name.to_owned(),
                relayed: false,
            }));
        }
    }
    Ok(None)
}

/// Wakes the first reachable interface: locally when on its LAN, else through an online peer on it.
pub fn wake_interfaces(
    interfaces: &[LanInterface],
    broadcast_override: Option<&str>,
    ctx: &WakeContext<'_>,
) -> Result<WakeResult, Error> {
    if let Some(local) = try_local_wake(interfaces, broadcast_override, ctx)? {
        return Ok(local);
    }
    let mut last_relay_error: Option<Error> = None;
    for iface in interfaces {
        let bcast = effective_broadcast(broadcast_override, iface);
        for peer in ctx.online_peers {
            if !(peer.available && matches_subnet(&peer.lan, Some(&iface.subnet), Some(&iface.ip)))
            {
                continue;
            }
            let Some(url) = &peer.url else { continue };
            let result = match ctx.relay_sender {
                Some(sender) => sender(url, &iface.mac, bcast),
                None => relay_wake(url, &iface.mac, bcast),
            };
            match result {
                Ok(via) => {
                    return Ok(WakeResult {
                        mac: iface.mac.clone(),
                        via: if via.is_empty() {
                            peer.name.clone()
                        } else {
                            via
                        },
                        relayed: true,
                    })
                }
                Err(e) => last_relay_error = Some(e),
            }
        }
    }
    if let Some(e) = last_relay_error {
        return Err(e);
    }
    let subnets = interfaces
        .iter()
        .map(|i| {
            if i.subnet.is_empty() {
                i.ip.as_str()
            } else {
                i.subnet.as_str()
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    Err(PlatformError::new(
        format!("Not on {subnets} and no online {APP_NAME} peer on that LAN is available to relay Wake-on-LAN."),
        409,
    )
    .into())
}

/// Interfaces to wake for a query: the cached interface with that MAC, or all cached ones.
pub fn resolve_interfaces(query: &str, cached: Option<&CachedPeerWol>) -> Vec<LanInterface> {
    let trimmed = query.trim();
    if let Some(mac) = normalize_mac(trimmed) {
        return cached
            .and_then(|c| c.lan.iter().find(|l| l.mac == mac))
            .map(|l| vec![l.clone()])
            .unwrap_or_default();
    }
    cached.map(|c| c.lan.clone()).unwrap_or_default()
}

// Persistent peer cache

/// Cached peers from `wolPeers` in the settings file, by node ID; invalid entries are skipped.
pub fn load_cached_peers(path: &Path) -> BTreeMap<String, CachedPeerWol> {
    let root = crate::settings::read_dictionary(path);
    let Some(raw) = root.object("wolPeers") else {
        return BTreeMap::new();
    };
    raw.iter()
        .filter_map(|(k, v)| Some((k.clone(), CachedPeerWol::from_object(k, v.as_object()?)?)))
        .collect()
}

/// Stores the LAN interfaces of available peers that reported any.
pub fn cache_online_peers(peers: &[DesktopPeer], path: &Path) {
    let updates: Vec<&DesktopPeer> = peers
        .iter()
        .filter(|p| p.available && !p.lan.is_empty())
        .collect();
    if updates.is_empty() {
        return;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let _ = crate::settings::update(path, |root| {
        let mut map = root.object("wolPeers").cloned().unwrap_or_default();
        for peer in &updates {
            let Some(pri) = peer.lan.first() else {
                continue;
            };
            let entry = CachedPeerWol {
                id: peer.id.clone(),
                name: peer.name.clone(),
                dns: peer
                    .url
                    .as_deref()
                    .and_then(http::url_host)
                    .unwrap_or_default(),
                device_type: peer.device_type.clone(),
                mac: pri.mac.clone(),
                ip: pri.ip.clone(),
                broadcast: pri.broadcast.clone(),
                subnet: pri.subnet.clone(),
                lan: peer.lan.clone(),
                updated_at: now,
            };
            map.insert(peer.id.clone(), entry.to_object());
        }
        root.insert("wolPeers", map);
    });
}

/// Finds a cached peer by MAC, then ID, name, DNS name, DNS label, then name/DNS substring (case-insensitive).
pub fn find_cached_peer(query: &str, path: &Path) -> Option<CachedPeerWol> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    let peers: Vec<CachedPeerWol> = load_cached_peers(path).into_values().collect();
    let lower = trimmed.to_lowercase();
    if let Some(mac) = normalize_mac(trimmed) {
        return peers
            .into_iter()
            .find(|p| p.mac == mac || p.lan.iter().any(|l| l.mac == mac));
    }
    let first_label = |dns: &str| {
        dns.split('.')
            .find(|s| !s.is_empty())
            .map(str::to_lowercase)
    };
    let found = peers
        .iter()
        .find(|p| p.id.to_lowercase() == lower)
        .or_else(|| peers.iter().find(|p| p.name.to_lowercase() == lower))
        .or_else(|| peers.iter().find(|p| p.dns.to_lowercase() == lower))
        .or_else(|| {
            peers
                .iter()
                .find(|p| first_label(&p.dns).as_deref() == Some(lower.as_str()))
        })
        .or_else(|| {
            peers.iter().find(|p| {
                p.name.to_lowercase().contains(&lower) || p.dns.to_lowercase().contains(&lower)
            })
        });
    found.cloned()
}
