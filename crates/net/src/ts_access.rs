//! Tailscale access: CLI discovery, status parsing, Serve route setup and viewer checks.
//!
//! Signaling arrives over HTTPS through a private Tailscale Serve route on the remote
//! port that proxies to the local listener; media uses the host's tailnet address.

use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use polter_brand::APP_NAME;
use polter_json::Object;

use crate::error::{decode_object, AccessError, Error, PlatformError};

/// Port of the local HTTP listener that Tailscale Serve proxies to.
pub const LOCAL_PORT: u16 = 17581;
/// `127.0.0.1:<LOCAL_PORT>`.
pub const LOCAL_AUTHORITY: &str = "127.0.0.1:17581";
/// `http://127.0.0.1:<LOCAL_PORT>`, the Serve proxy target.
pub const LOCAL_URL: &str = "http://127.0.0.1:17581";
/// HTTPS port served on the tailnet.
pub const REMOTE_PORT: u16 = polter_brand::DEFAULT_PORT;
/// Delay before the single retry of [`connect_with_grace`].
pub const RECONNECT_GRACE_DELAY: Duration = Duration::from_secs(2);

/// Where the Tailscale CLI is looked for, in order.
pub const DEFAULT_CANDIDATE_PATHS: [&str; 3] = [
    "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    "/opt/homebrew/bin/tailscale",
    "/usr/local/bin/tailscale",
];

/// A connected tailnet host: its HTTPS URL, tailnet addresses and peers.
#[derive(Debug, Clone, PartialEq)]
pub struct TsAccess {
    /// `https://<dns-name>:<REMOTE_PORT>`.
    pub url: String,
    /// Tailnet IP addresses of this host.
    pub addresses: Vec<String>,
    /// Peers at connect time.
    pub peers: Vec<Node>,
}

/// A tailnet node from `tailscale status --json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// Stable node ID (`ID`).
    pub id: String,
    /// MagicDNS name, usually with a trailing dot (`DNSName`).
    pub dns_name: String,
    /// Operating system (`OS`): `macOS`, `windows`, `linux`, ...
    pub os: String,
    /// Online flag (`Online`).
    pub online: bool,
    /// Recent traffic flag (`Active`).
    pub active: Option<bool>,
    /// Tailnet addresses (`TailscaleIPs`).
    pub tailscale_ips: Option<Vec<String>>,
    /// Direct endpoint in use (`CurAddr`).
    pub cur_addr: Option<String>,
    /// DERP relay region (`Relay`).
    pub relay: Option<String>,
    /// RFC 3339 last-seen time (`LastSeen`).
    pub last_seen: Option<String>,
}

/// Characters that cannot appear in a URL host.
fn is_valid_url_host(host: &str) -> bool {
    !host.is_empty()
        && !host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "/?#@[]\\<>\"{}|^`%".contains(c))
}

impl Node {
    /// Parses a node object; `None` without `ID`, `DNSName`, `OS` or a boolean `Online`.
    pub fn from_object(dict: &Object) -> Option<Node> {
        Some(Node {
            id: dict.str("ID")?.to_owned(),
            dns_name: dict.str("DNSName")?.to_owned(),
            os: dict.str("OS")?.to_owned(),
            online: dict.bool("Online")?,
            active: dict.bool("Active"),
            tailscale_ips: dict.string_array("TailscaleIPs"),
            cur_addr: dict.str("CurAddr").map(str::to_owned),
            relay: dict.str("Relay").map(str::to_owned),
            last_seen: dict.str("LastSeen").map(str::to_owned),
        })
    }

    /// `https://<dns name without dots at either end>:<REMOTE_PORT>`, or `None` if empty.
    pub fn url(&self) -> Option<String> {
        let host = self.dns_name.trim_matches('.');
        if !is_valid_url_host(host) {
            return None;
        }
        Some(format!("https://{host}:{REMOTE_PORT}"))
    }

    /// `direct` when a direct endpoint is in use, else `relay:<region>`, else `None`.
    pub fn network_path(&self) -> Option<String> {
        if let Some(cur) = &self.cur_addr {
            if !cur.trim().is_empty() {
                return Some("direct".to_owned());
            }
        }
        if let Some(relay) = &self.relay {
            let relay = relay.trim();
            if !relay.is_empty() {
                return Some(format!("relay:{relay}"));
            }
        }
        None
    }

    /// Path shown in the peer list: like [`Node::network_path`] but relays only when `Active`.
    pub fn active_network_path(&self) -> Option<String> {
        if let Some(cur) = &self.cur_addr {
            if !cur.trim().is_empty() {
                return Some("direct".to_owned());
            }
        }
        if self.active == Some(true) {
            if let Some(relay) = &self.relay {
                let relay = relay.trim();
                if !relay.is_empty() {
                    return Some(format!("relay:{relay}"));
                }
            }
        }
        None
    }
}

/// Result of [`validate_status`].
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedStatus {
    /// HTTPS URL of this host.
    pub url: String,
    /// Host part of `url`.
    pub host: String,
    /// Tailnet addresses of this host.
    pub addresses: Vec<String>,
    /// Domains Tailscale can issue certificates for.
    pub cert_domains: Vec<String>,
    /// Peers.
    pub peers: Vec<Node>,
}

/// Parsed `tailscale status --json`.
struct State {
    backend_state: String,
    self_node: Option<Node>,
    peer: Option<Vec<(String, Node)>>,
    cert_domains: Option<Vec<String>>,
}

impl State {
    fn parse(data: &[u8]) -> Result<State, Error> {
        let dict = decode_object(data)?;
        let Some(backend_state) = dict.str("BackendState") else {
            return Err(AccessError::new("Unexpected Tailscale status output.").into());
        };
        let peer = dict.object("Peer").map(|raw| {
            raw.iter()
                .filter_map(|(k, v)| Some((k.clone(), Node::from_object(v.as_object()?)?)))
                .collect()
        });
        Ok(State {
            backend_state: backend_state.to_owned(),
            self_node: dict.object("Self").and_then(Node::from_object),
            peer,
            cert_domains: dict.string_array("CertDomains"),
        })
    }

    fn peer_nodes(&self) -> Vec<Node> {
        self.peer
            .as_ref()
            .map(|p| p.iter().map(|(_, n)| n.clone()).collect())
            .unwrap_or_default()
    }
}

/// True for transient access errors.
pub fn is_transient_error(error: &Error) -> bool {
    error.is_transient()
}

/// Resolves the CLI, validates status and makes sure the private Serve route exists.
pub fn connect() -> Result<TsAccess, Error> {
    configure_with_cli(&resolve_executable(&DEFAULT_CANDIDATE_PATHS)?)
}

/// Runs `connect`; when already connected and it fails transiently, sleeps `grace_delay` and tries once more.
pub fn connect_with_grace<T>(
    was_connected: bool,
    grace_delay: Duration,
    mut connect: impl FnMut() -> Result<T, Error>,
    mut sleep: impl FnMut(Duration),
) -> Result<T, Error> {
    match connect() {
        Ok(v) => Ok(v),
        Err(error) => {
            if !was_connected || !is_transient_error(&error) {
                return Err(error);
            }
            sleep(grace_delay);
            connect()
        }
    }
}

/// First candidate that is executable and answers `--version`.
pub fn resolve_executable(candidates: &[&str]) -> Result<String, Error> {
    for path in candidates {
        if crate::ffi::is_executable_file(path) && run(path, &["--version"]).is_ok() {
            return Ok((*path).to_owned());
        }
    }
    Err(AccessError::new("Connect Tailscale to continue.").into())
}

fn executable() -> Result<String, Error> {
    resolve_executable(&DEFAULT_CANDIDATE_PATHS)
}

fn status(cli: &str) -> Result<State, Error> {
    let state = State::parse(&run(cli, &["status", "--json"])?)?;
    if state.backend_state == "Starting" {
        return Err(AccessError::reconnecting().into());
    }
    if state.backend_state != "Running" {
        return Err(AccessError::new("Connect to Tailscale.").into());
    }
    Ok(state)
}

/// Host addresses (IPv4 first) and the peer that is viewing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// Host tailnet addresses, IPv4 before IPv6.
    pub host_ips: Vec<String>,
    /// The viewing peer.
    pub viewer: Node,
}

fn own_mac_error() -> Error {
    PlatformError::new(
        format!("This is your own Mac. Choose another desktop from the {APP_NAME} menu."),
        409,
    )
    .into()
}

fn ipv4_first(ips: &[String]) -> Vec<String> {
    ips.iter()
        .filter(|a| !a.contains(':'))
        .chain(ips.iter().filter(|a| a.contains(':')))
        .cloned()
        .collect()
}

impl TsAccess {
    /// Viewer link from the cached peer list; `Ok(None)` when it cannot be decided offline.
    pub fn cached_link(&self, client_ip: Option<&str>) -> Result<Option<Link>, Error> {
        if self.addresses.is_empty() {
            return Ok(None);
        }
        let Some(client_ip) = client_ip.filter(|ip| !self.addresses.iter().any(|a| a == ip)) else {
            return Err(own_mac_error());
        };
        let Some(viewer) = self.peers.iter().find(|p| {
            p.tailscale_ips
                .as_ref()
                .is_some_and(|ips| ips.iter().any(|i| i == client_ip))
        }) else {
            return Ok(None);
        };
        Ok(Some(Link {
            host_ips: ipv4_first(&self.addresses),
            viewer: viewer.clone(),
        }))
    }
}

/// Viewer link from fresh Tailscale status.
pub fn link(client_ip: Option<&str>) -> Result<Link, Error> {
    link_with_cli(&executable()?, client_ip)
}

/// [`link`] with an explicit CLI path.
pub fn link_with_cli(cli: &str, client_ip: Option<&str>) -> Result<Link, Error> {
    let state = status(cli)?;
    let own = state.self_node.as_ref();
    let ips = match own.and_then(|n| n.tailscale_ips.as_ref()) {
        Some(ips) if !ips.is_empty() => ips.clone(),
        _ => return Err(AccessError::new("Tailscale address unavailable.").into()),
    };
    let Some(client_ip) = client_ip.filter(|ip| !ips.iter().any(|a| a == ip)) else {
        return Err(own_mac_error());
    };
    let viewer = state.peer.as_ref().and_then(|peers| {
        peers.iter().map(|(_, n)| n).find(|n| {
            n.tailscale_ips
                .as_ref()
                .is_some_and(|ips| ips.iter().any(|i| i == client_ip))
        })
    });
    let Some(viewer) = viewer else {
        return Err(AccessError::new("Could not identify the viewing device on Tailscale.").into());
    };
    Ok(Link {
        host_ips: ipv4_first(&ips),
        viewer: viewer.clone(),
    })
}

struct PathCache {
    fetched_at: Option<Instant>,
    paths: BTreeMap<String, String>,
}

static PATH_CACHE: Mutex<PathCache> = Mutex::new(PathCache {
    fetched_at: None,
    paths: BTreeMap::new(),
});

/// Network path (`direct` / `relay:<region>`) of a viewer, from a status snapshot at most 5 s old.
pub fn connection_path(viewer_id: &str) -> Option<String> {
    connection_path_with(viewer_id, peers)
}

/// [`connection_path`] with an explicit peer source.
pub fn connection_path_with(
    viewer_id: &str,
    fetch: impl FnOnce() -> Result<Vec<Node>, Error>,
) -> Option<String> {
    let stale = {
        let cache = PATH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .fetched_at
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
    };
    if stale {
        if let Ok(nodes) = fetch() {
            let mut next = BTreeMap::new();
            for node in nodes {
                if let Some(path) = node.network_path() {
                    next.insert(node.id.clone(), path);
                }
            }
            let mut cache = PATH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            cache.paths = next;
            cache.fetched_at = Some(Instant::now());
        }
    }
    let cache = PATH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.paths.get(viewer_id).cloned()
}

/// Peers from fresh Tailscale status.
pub fn peers() -> Result<Vec<Node>, Error> {
    peers_with_cli(&executable()?)
}

/// [`peers`] with an explicit CLI path.
pub fn peers_with_cli(cli: &str) -> Result<Vec<Node>, Error> {
    Ok(status(cli)?.peer_nodes())
}

/// Checks `tailscale status --json` output for everything HTTPS signaling needs.
pub fn validate_status(data: &[u8]) -> Result<ValidatedStatus, Error> {
    let state = State::parse(data)?;
    if state.backend_state == "Starting" {
        return Err(AccessError::reconnecting().into());
    }
    if state.backend_state != "Running" {
        return Err(AccessError::new("Connect to Tailscale.").into());
    }
    let https_error = || -> Error {
        AccessError::new("A Tailscale address and DNS name are required for HTTPS.").into()
    };
    let node = state.self_node.as_ref().ok_or_else(https_error)?;
    let addresses = match &node.tailscale_ips {
        Some(a) if !a.is_empty() => a.clone(),
        _ => return Err(https_error()),
    };
    let url = node.url().ok_or_else(https_error)?;
    let host = crate::http::url_host(&url).ok_or_else(https_error)?;
    if !node.online {
        return Err(AccessError::reconnecting().into());
    }
    let cert_domains = match &state.cert_domains {
        Some(c) if !c.is_empty() => c.clone(),
        _ => {
            return Err(AccessError::new(
                "Enable MagicDNS and HTTPS Certificates in your Tailscale Admin Console (https://login.tailscale.com/admin/dns).",
            )
            .into())
        }
    };
    Ok(ValidatedStatus {
        url,
        host,
        addresses,
        cert_domains,
        peers: state.peer_nodes(),
    })
}

/// [`connect`] with an explicit CLI path: validates status and sets up the private Serve route.
pub fn configure_with_cli(cli: &str) -> Result<TsAccess, Error> {
    let validated = validate_status(&run(cli, &["status", "--json"])?)?;
    let authority = format!("{}:{REMOTE_PORT}", validated.host);
    let config = decode_object(&run(cli, &["serve", "status", "--json"])?)?;
    if config
        .object("AllowFunnel")
        .and_then(|f| f.bool(&authority))
        == Some(true)
    {
        return Err(AccessError::new(format!(
            "Tailscale port {REMOTE_PORT} is public. {APP_NAME} requires a private Serve route."
        ))
        .into());
    }
    let port_key = REMOTE_PORT.to_string();
    if let Some(tcp) = config.object("TCP").and_then(|t| t.object(&port_key)) {
        let proxy = config
            .object("Web")
            .and_then(|w| w.object(&authority))
            .and_then(|e| e.object("Handlers"))
            .and_then(|h| h.object("/"))
            .and_then(|r| r.str("Proxy"));
        if tcp.bool("HTTPS") != Some(true) || proxy != Some(LOCAL_URL) {
            return Err(AccessError::new(format!(
                "Tailscale port {REMOTE_PORT} already serves a different application."
            ))
            .into());
        }
    } else {
        let https = format!("--https={REMOTE_PORT}");
        run(cli, &["serve", "--bg", &https, LOCAL_URL])?;
    }
    Ok(TsAccess {
        url: validated.url,
        addresses: validated.addresses,
        peers: validated.peers,
    })
}

/// Runs the CLI with `TERM=dumb`, returning stdout; a non-zero exit is a transient error.
fn run(executable: &str, arguments: &[&str]) -> Result<Vec<u8>, Error> {
    // Tailscale.app uses TERM to select its CLI when started by a GUI app.
    let output = Command::new(executable)
        .args(arguments)
        .env("TERM", "dumb")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| Error::Io(crate::error::os_error_text(&e)))?;
    if !output.status.success() {
        let code = exit_code(&output.status);
        let mut detail = output.stderr;
        detail.extend_from_slice(&output.stdout);
        let message = String::from_utf8_lossy(&detail).trim().to_owned();
        let message = if message.is_empty() {
            format!("Tailscale exited with code {code}.")
        } else {
            message
        };
        return Err(AccessError::with_transient(message, true).into());
    }
    Ok(output.stdout)
}

/// `Process.terminationStatus`: the exit code, or the signal number when killed by a signal.
fn exit_code(status: &std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status.code().or_else(|| status.signal()).unwrap_or(-1)
}
