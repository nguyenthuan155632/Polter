//! Desktop peers on the tailnet: probing, reverse-control checks and the peer list.

use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use polter_json::Object;

use crate::error::Error;
use crate::http::{self, HttpRequest, HttpResponse};
use crate::support::insertion_sorted;
use crate::ts_access::{self, Node};
use crate::wake_on_lan::{self, CachedPeerWol, LanInterface};

/// Value of `service` in a host's `/api/device` answer.
pub const SERVICE_ID: &str = polter_brand::CLI_NAME;

const DESKTOP_OSES: [&str; 3] = ["macOS", "windows", "linux"];

/// A desktop host in the peer list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DesktopPeer {
    /// Node ID.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Answered the device probe.
    pub available: bool,
    /// Probe round-trip in milliseconds.
    pub latency_ms: Option<i64>,
    /// `direct` or `relay:<region>`.
    pub network_path: Option<String>,
    /// Someone is viewing that host.
    pub viewing: bool,
    /// Device type reported by the host.
    pub device_type: Option<String>,
    /// HTTPS URL of the host.
    pub url: Option<String>,
    /// LAN interfaces reported or cached.
    pub lan: Vec<LanInterface>,
    /// Last-seen time, seconds since 1970.
    pub last_seen: Option<i64>,
}

impl DesktopPeer {
    /// First LAN interface.
    pub fn primary_lan(&self) -> Option<&LanInterface> {
        self.lan.first()
    }

    /// True if any LAN interface is known.
    pub fn can_wake(&self) -> bool {
        !self.lan.is_empty()
    }
}

/// The peer is currently viewing this host, so this host must not view it back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReverseControlActive;

impl std::fmt::Display for ReverseControlActive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReverseControlActive")
    }
}

impl std::error::Error for ReverseControlActive {}

fn decoded_ok(response: &HttpResponse) -> Option<Object> {
    if response.status != 200 {
        return None;
    }
    polter_json::parse_object(&response.body)
}

/// Asks the host at `url` whether it is being viewed; `None` if it is not a host or does not answer.
pub fn probe_viewing(url: &str) -> Option<bool> {
    let request = HttpRequest::get(
        http::append_path_component(url, "api/device"),
        Duration::from_millis(1500),
    );
    let response = http::send(&request).ok()?;
    let dict = decoded_ok(&response)?;
    if dict.str("service") != Some(SERVICE_ID) {
        return None;
    }
    Some(dict.bool("viewing").unwrap_or(false))
}

/// Fails with [`ReverseControlActive`] if the desktop `viewer` is viewing its host; with
/// `switch_direction`, asks it (POST) to stop instead. Unreachable viewers pass.
pub fn check_control_direction(
    viewer: &Node,
    switch_direction: bool,
) -> Result<(), ReverseControlActive> {
    if !DESKTOP_OSES.contains(&viewer.os.as_str()) {
        return Ok(());
    }
    let Some(url) = viewer.url() else {
        return Ok(());
    };
    let mut request = HttpRequest::get(
        http::append_path_component(&url, "api/control-state"),
        Duration::from_secs(3),
    );
    if switch_direction {
        request.method = "POST".to_owned();
        request.headers.push(("Origin".to_owned(), url.clone()));
    }
    let Ok(response) = http::send(&request) else {
        return Ok(());
    };
    let Some(viewing) = decoded_ok(&response).and_then(|d| d.bool("viewing")) else {
        return Ok(());
    };
    if viewing && !switch_direction {
        return Err(ReverseControlActive);
    }
    Ok(())
}

/// Available first, then by name in Finder order.
pub fn sorted_peers(peers: &[DesktopPeer]) -> Vec<DesktopPeer> {
    insertion_sorted(peers, |a, b| {
        if a.available != b.available {
            return a.available;
        }
        polter_json::compare_keys(&a.name, &b.name) == std::cmp::Ordering::Less
    })
}

fn parse_online_peer(
    response: &HttpResponse,
    node: &Node,
    url: &str,
    cached: Option<&CachedPeerWol>,
    latency_ms: i64,
) -> Option<DesktopPeer> {
    let dict = decoded_ok(response)?;
    if dict.str("service") != Some(SERVICE_ID) {
        return None;
    }
    let name = dict.str("name")?;
    let lan = LanInterface::list_from_value(dict.get("lan"));
    Some(DesktopPeer {
        id: node.id.clone(),
        name: name.to_owned(),
        available: true,
        latency_ms: Some(latency_ms),
        network_path: node.active_network_path(),
        viewing: dict.bool("viewing").unwrap_or(false),
        device_type: dict.str("deviceType").map(str::to_owned),
        url: Some(url.to_owned()),
        lan: if lan.is_empty() {
            cached.map(|c| c.lan.clone()).unwrap_or_default()
        } else {
            lan
        },
        last_seen: None,
    })
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Parses `YYYY-MM-DDTHH:MM:SS[.fff](Z|±HH:MM)` (year 2000 or later) to whole seconds since 1970.
pub fn parse_rfc3339(raw: Option<&str>) -> Option<i64> {
    let raw = raw?;
    if raw.is_empty() {
        return None;
    }
    let b = raw.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !(b[10] == b'T' || b[10] == b't' || b[10] == b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let num = |i: usize, len: usize| -> Option<i64> {
        if i + len > b.len() {
            return None;
        }
        let mut v = 0i64;
        for &c in &b[i..i + len] {
            if !c.is_ascii_digit() {
                return None;
            }
            v = v * 10 + (c - b'0') as i64;
        }
        Some(v)
    };
    let year = num(0, 4).filter(|&y| y >= 2000)?;
    let mon = num(5, 2).filter(|m| (1..=12).contains(m))?;
    let day = num(8, 2).filter(|d| (1..=31).contains(d))?;
    let hour = num(11, 2).filter(|h| (0..=23).contains(h))?;
    let min = num(14, 2).filter(|m| (0..=59).contains(m))?;
    let sec = num(17, 2).filter(|s| (0..=60).contains(s))?;
    let mut idx = 19;
    if idx < b.len() && b[idx] == b'.' {
        idx += 1;
        while idx < b.len() && b[idx].is_ascii_digit() {
            idx += 1;
        }
    }
    if idx >= b.len() {
        return None;
    }
    let mut tz_offset = 0i64;
    if b[idx] == b'Z' || b[idx] == b'z' {
        idx += 1;
    } else if b[idx] == b'+' || b[idx] == b'-' {
        let sign = if b[idx] == b'+' { 1 } else { -1 };
        if idx + 6 > b.len() || b[idx + 3] != b':' {
            return None;
        }
        let tzh = num(idx + 1, 2)?;
        let tzm = num(idx + 4, 2)?;
        tz_offset = sign * (tzh * 3600 + tzm * 60);
        idx += 6;
    } else {
        return None;
    }
    if idx != b.len() {
        return None;
    }
    // timegm: fields are combined linearly, so out-of-range days roll into the next month.
    let epoch =
        days_from_civil(year, mon, 1) * 86400 + (day - 1) * 86400 + hour * 3600 + min * 60 + sec;
    if epoch <= 0 {
        return None;
    }
    Some(epoch - tz_offset)
}

fn offline_peer(
    node: &Node,
    cached: Option<&CachedPeerWol>,
    recent: &HashMap<String, String>,
) -> Option<DesktopPeer> {
    let last_seen = parse_rfc3339(node.last_seen.as_deref());
    if let Some(cached) = cached {
        return Some(DesktopPeer {
            id: node.id.clone(),
            name: recent
                .get(&node.id)
                .cloned()
                .unwrap_or_else(|| cached.name.clone()),
            available: false,
            device_type: cached.device_type.clone(),
            url: node.url(),
            lan: cached.lan.clone(),
            last_seen,
            ..DesktopPeer::default()
        });
    }
    recent.get(&node.id).map(|name| DesktopPeer {
        id: node.id.clone(),
        name: name.clone(),
        available: false,
        url: node.url(),
        last_seen,
        ..DesktopPeer::default()
    })
}

/// Refreshes paths and URLs of available peers from `latest_nodes`, sorts, and caches their LANs.
pub fn finalize_discovered_peers(
    probed: &[DesktopPeer],
    latest_nodes: &[Node],
    wol_cache_path: &Path,
) -> Vec<DesktopPeer> {
    let mut latest_by_id: HashMap<&str, &Node> = HashMap::new();
    for n in latest_nodes {
        latest_by_id.insert(&n.id, n);
    }
    let updated: Vec<DesktopPeer> = probed
        .iter()
        .map(|peer| {
            let node = match latest_by_id.get(peer.id.as_str()) {
                Some(n) if peer.available => n,
                _ => return peer.clone(),
            };
            DesktopPeer {
                id: peer.id.clone(),
                name: peer.name.clone(),
                available: true,
                latency_ms: peer.latency_ms,
                network_path: node
                    .active_network_path()
                    .or_else(|| peer.network_path.clone()),
                viewing: peer.viewing,
                device_type: peer.device_type.clone(),
                url: peer.url.clone().or_else(|| node.url()),
                lan: peer.lan.clone(),
                last_seen: None,
            }
        })
        .collect();
    let final_peers = sorted_peers(&updated);
    wake_on_lan::cache_online_peers(&final_peers, wol_cache_path);
    final_peers
}

fn latency_ms(elapsed: Duration) -> i64 {
    ((elapsed.as_secs_f64() * 1000.0).round() as i64).max(1)
}

fn probe_node(
    node: &Node,
    cached: Option<&CachedPeerWol>,
    recent: &HashMap<String, String>,
    background: bool,
) -> Option<DesktopPeer> {
    if node.online {
        if let Some(url) = node.url() {
            let request = HttpRequest::get(
                http::append_path_component(&url, "api/device"),
                Duration::from_secs(2),
            );
            let started = Instant::now();
            if let Ok(response) = http::send(&request) {
                let mut ms = latency_ms(response.elapsed.unwrap_or_else(|| started.elapsed()));
                if let Some(mut peer) = parse_online_peer(&response, node, &url, cached, ms) {
                    // On background refreshes, measure once more if the first probe paid connection setup.
                    if ms > 100 && background {
                        let warm_start = Instant::now();
                        if let Ok(warm) = http::send(&request) {
                            if warm.status == 200 {
                                ms = latency_ms(
                                    warm.elapsed.unwrap_or_else(|| warm_start.elapsed()),
                                );
                                peer.latency_ms = Some(ms);
                            }
                        }
                    }
                    return Some(peer);
                }
            }
        }
    }
    offline_peer(node, cached, recent)
}

/// Probes desktop peers in parallel and returns the sorted list. `recent` maps node IDs
/// to names of recently used hosts (kept as offline entries). `on_partial`, if given,
/// receives the sorted list each time another available peer answers.
pub fn discover(
    recent: &HashMap<String, String>,
    nodes: Option<Vec<Node>>,
    wol_cache_path: &Path,
    on_partial: Option<&dyn Fn(Vec<DesktopPeer>)>,
) -> Result<Vec<DesktopPeer>, Error> {
    discover_with(recent, nodes, wol_cache_path, on_partial, ts_access::peers)
}

/// [`discover`] with an explicit source of fresh Tailscale peers.
pub fn discover_with(
    recent: &HashMap<String, String>,
    nodes: Option<Vec<Node>>,
    wol_cache_path: &Path,
    on_partial: Option<&dyn Fn(Vec<DesktopPeer>)>,
    fetch_peers: impl Fn() -> Result<Vec<Node>, Error>,
) -> Result<Vec<DesktopPeer>, Error> {
    let nodes = match nodes {
        Some(n) => n,
        None => fetch_peers()?,
    };
    let desktop_nodes: Vec<&Node> = nodes
        .iter()
        .filter(|n| DESKTOP_OSES.contains(&n.os.as_str()))
        .collect();
    let cached_wol = wake_on_lan::load_cached_peers(wol_cache_path);
    let background = on_partial.is_none();
    let mut probed: Vec<DesktopPeer> = Vec::new();
    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel::<Option<DesktopPeer>>();
        for node in &desktop_nodes {
            let tx = tx.clone();
            let cached = cached_wol.get(&node.id);
            scope.spawn(move || {
                let _ = tx.send(probe_node(node, cached, recent, background));
            });
        }
        drop(tx);
        for peer in rx.into_iter().flatten() {
            let available = peer.available;
            probed.push(peer);
            if available {
                if let Some(cb) = on_partial {
                    cb(sorted_peers(&probed));
                }
            }
        }
    });
    // Re-read Tailscale status once after probing so Active/CurAddr/Relay reflect the fresh traffic.
    let latest_nodes = if probed.iter().any(|p| p.available) {
        fetch_peers().unwrap_or(nodes)
    } else {
        nodes
    };
    Ok(finalize_discovered_peers(
        &probed,
        &latest_nodes,
        wol_cache_path,
    ))
}
