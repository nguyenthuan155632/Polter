//! Tailscale access: CLI discovery, status parsing, Serve route setup and viewer checks.
//!
//! Signaling arrives over HTTPS through a private Tailscale Serve route on the remote
//! port that proxies to the local listener; media uses the host's tailnet address.

use std::collections::BTreeMap;
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use polter_brand::APP_NAME;
use polter_json::Object;

use crate::error::{decode_object, Error, PlatformError, TailnetFault};

/// Port of the local HTTP listener that Tailscale Serve proxies to.
pub const LOOPBACK_PORT: u16 = 17581;
/// `127.0.0.1:<LOOPBACK_PORT>`.
pub const LOOPBACK_AUTHORITY: &str = "127.0.0.1:17581";
/// `http://127.0.0.1:<LOOPBACK_PORT>`, the Serve proxy target.
pub const LOOPBACK_URL: &str = "http://127.0.0.1:17581";
/// HTTPS port served on the tailnet.
pub const TAILNET_PORT: u16 = polter_brand::DEFAULT_PORT;
/// Delay before the single retry of [`connect_retrying`].
pub const RETRY_PAUSE: Duration = Duration::from_secs(2);

/// Where the Tailscale CLI is looked for, in order.
#[cfg(target_os = "macos")]
pub const CLI_LOCATIONS: [&str; 3] = [
    "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    "/opt/homebrew/bin/tailscale",
    "/usr/local/bin/tailscale",
];

/// Where the Tailscale CLI is looked for after the `PATH` (distribution packages, the static
/// tarball, snap and NixOS).
#[cfg(target_os = "linux")]
pub const CLI_LOCATIONS: [&str; 5] = [
    "/usr/bin/tailscale",
    "/usr/local/bin/tailscale",
    "/usr/sbin/tailscale",
    "/snap/bin/tailscale",
    "/run/current-system/sw/bin/tailscale",
];

/// Where the Tailscale CLI is looked for on Windows: nothing fixed; [`cli_candidates`] asks
/// `polter-win-system` (the override variable, Program Files, then `PATH`).
#[cfg(target_os = "windows")]
pub const CLI_LOCATIONS: [&str; 0] = [];

/// What this device is called in messages.
#[cfg(target_os = "macos")]
const THIS_DEVICE: &str = "This Mac";
#[cfg(not(target_os = "macos"))]
const THIS_DEVICE: &str = "This computer";

/// CLI candidates in search order: [`CLI_LOCATIONS`]; on Linux the `tailscale` in each absolute
/// `PATH` folder comes first, because a service or shell may have it elsewhere.
pub fn cli_candidates() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    #[cfg(target_os = "windows")]
    out.extend(
        polter_win_system::tailscale::candidates()
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned()),
    );
    #[cfg(target_os = "linux")]
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            if dir.is_absolute() {
                out.push(dir.join("tailscale").to_string_lossy().into_owned());
            }
        }
    }
    for c in CLI_LOCATIONS {
        out.push(c.to_owned());
    }
    let mut seen: Vec<String> = Vec::new();
    out.retain(|c| {
        let fresh = !seen.contains(c);
        seen.push(c.clone());
        fresh
    });
    out
}

/// A connected tailnet host: its HTTPS URL, tailnet addresses and peers.
#[derive(Debug, Clone, PartialEq)]
pub struct TailnetAccess {
    /// `https://<dns-name>:<TAILNET_PORT>`.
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
    pub node_fqdn: String,
    /// Operating system (`OS`): `macOS`, `windows`, `linux`, ...
    pub os: String,
    /// Online flag (`Online`).
    pub online: bool,
    /// Recent traffic flag (`Active`).
    pub active: Option<bool>,
    /// Tailnet addresses (`TailscaleIPs`).
    pub ips: Option<Vec<String>>,
    /// Direct endpoint in use (`CurAddr`).
    pub endpoint_now: Option<String>,
    /// DERP relay region (`Relay`).
    pub relay: Option<String>,
    /// RFC 3339 last-seen time (`LastSeen`).
    pub seen_at: Option<String>,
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
            node_fqdn: dict.str("DNSName")?.to_owned(),
            os: dict.str("OS")?.to_owned(),
            online: dict.bool("Online")?,
            active: dict.bool("Active"),
            ips: dict.string_array("TailscaleIPs"),
            endpoint_now: dict.str("CurAddr").map(str::to_owned),
            relay: dict.str("Relay").map(str::to_owned),
            seen_at: dict.str("LastSeen").map(str::to_owned),
        })
    }

    /// `https://<dns name without dots at either end>:<TAILNET_PORT>`, or `None` if empty.
    pub fn url(&self) -> Option<String> {
        let host = self.node_fqdn.trim_matches('.');
        if !is_valid_url_host(host) {
            return None;
        }
        Some(format!("https://{host}:{TAILNET_PORT}"))
    }

    /// `direct` when a direct endpoint is in use, else `relay:<region>`, else `None`.
    pub fn route(&self) -> Option<String> {
        if let Some(cur) = &self.endpoint_now {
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

    /// Path shown in the peer list: like [`Node::route`] but relays only when `Active`.
    pub fn route_in_use(&self) -> Option<String> {
        if let Some(cur) = &self.endpoint_now {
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

/// Result of [`check_status`].
#[derive(Debug, Clone, PartialEq)]
pub struct CheckedStatus {
    /// HTTPS URL of this host.
    pub url: String,
    /// Host part of `url`.
    pub host: String,
    /// Tailnet addresses of this host.
    pub addresses: Vec<String>,
    /// Domains Tailscale can issue certificates for.
    pub tls_names: Vec<String>,
    /// Peers.
    pub peers: Vec<Node>,
}

/// Parsed `tailscale status --json`.
struct State {
    daemon_state: String,
    self_node: Option<Node>,
    peer: Option<Vec<(String, Node)>>,
    tls_names: Option<Vec<String>>,
}

impl State {
    fn parse(data: &[u8]) -> Result<State, Error> {
        let dict = decode_object(data)?;
        let Some(daemon_state) = dict.str("BackendState") else {
            return Err(TailnetFault::new("Could not read the Tailscale status.").into());
        };
        let peer = dict.object("Peer").map(|raw| {
            raw.iter()
                .filter_map(|(k, v)| Some((k.clone(), Node::from_object(v.as_object()?)?)))
                .collect()
        });
        Ok(State {
            daemon_state: daemon_state.to_owned(),
            self_node: dict.object("Self").and_then(Node::from_object),
            peer,
            tls_names: dict.string_array("CertDomains"),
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
pub fn looks_temporary(error: &Error) -> bool {
    error.is_temporary()
}

/// Resolves the CLI, validates status and makes sure the private Serve route exists.
pub fn connect() -> Result<TailnetAccess, Error> {
    configure_with_cli(&executable()?)
}

/// Runs `connect`; when already connected and it fails transiently, sleeps `patience` and tries once more.
pub fn connect_retrying<T>(
    had_link: bool,
    patience: Duration,
    mut connect: impl FnMut() -> Result<T, Error>,
    mut sleep: impl FnMut(Duration),
) -> Result<T, Error> {
    match connect() {
        Ok(v) => Ok(v),
        Err(error) => {
            if !had_link || !looks_temporary(&error) {
                return Err(error);
            }
            sleep(patience);
            connect()
        }
    }
}

/// First candidate that is executable and answers `--version`.
pub fn locate_cli(candidates: &[&str]) -> Result<String, Error> {
    for path in candidates {
        if crate::ffi::can_execute(path) && run(path, &["--version"]).is_ok() {
            return Ok((*path).to_owned());
        }
    }
    Err(TailnetFault::new("Set up Tailscale to continue.").into())
}

fn executable() -> Result<String, Error> {
    let candidates = cli_candidates();
    let refs: Vec<&str> = candidates.iter().map(String::as_str).collect();
    locate_cli(&refs)
}

fn status(cli: &str) -> Result<State, Error> {
    let state = State::parse(&run(cli, &["status", "--json"])?)?;
    if state.daemon_state == "Starting" {
        return Err(TailnetFault::reconnecting().into());
    }
    if state.daemon_state != "Running" {
        return Err(TailnetFault::new("Tailscale is not connected.").into());
    }
    Ok(state)
}

/// Host addresses (IPv4 first) and the peer that is viewing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// Host tailnet addresses, IPv4 before IPv6.
    pub own_ips: Vec<String>,
    /// The viewing peer.
    pub viewer: Node,
}

/// Message of the error for a viewer that is this device itself.
#[cfg(target_os = "macos")]
pub fn own_device_message() -> String {
    format!("This is your own Mac. Choose another desktop from the {APP_NAME} menu.")
}

/// Message of the error for a viewer that is this device itself.
#[cfg(not(target_os = "macos"))]
pub fn own_device_message() -> String {
    "This is your own computer. Open the viewer from another device.".to_owned()
}

fn own_mac_error() -> Error {
    PlatformError::new(own_device_message(), 409).into()
}

fn ipv4_first(ips: &[String]) -> Vec<String> {
    ips.iter()
        .filter(|a| !a.contains(':'))
        .chain(ips.iter().filter(|a| a.contains(':')))
        .cloned()
        .collect()
}

impl TailnetAccess {
    /// Viewer link from the cached peer list; `Ok(None)` when it cannot be decided offline.
    pub fn link_from_cache(&self, client_ip: Option<&str>) -> Result<Option<Link>, Error> {
        if self.addresses.is_empty() {
            return Ok(None);
        }
        let Some(client_ip) = client_ip.filter(|ip| !self.addresses.iter().any(|a| a == ip)) else {
            return Err(own_mac_error());
        };
        let Some(viewer) = self.peers.iter().find(|p| {
            p.ips
                .as_ref()
                .is_some_and(|ips| ips.iter().any(|i| i == client_ip))
        }) else {
            return Ok(None);
        };
        Ok(Some(Link {
            own_ips: ipv4_first(&self.addresses),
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
    let ips = match own.and_then(|n| n.ips.as_ref()) {
        Some(ips) if !ips.is_empty() => ips.clone(),
        _ => {
            return Err(
                TailnetFault::new(format!("{THIS_DEVICE} has no Tailscale address yet.")).into(),
            )
        }
    };
    let Some(client_ip) = client_ip.filter(|ip| !ips.iter().any(|a| a == ip)) else {
        return Err(own_mac_error());
    };
    let viewer = state.peer.as_ref().and_then(|peers| {
        peers.iter().map(|(_, n)| n).find(|n| {
            n.ips
                .as_ref()
                .is_some_and(|ips| ips.iter().any(|i| i == client_ip))
        })
    });
    let Some(viewer) = viewer else {
        return Err(TailnetFault::new("The viewing device was not found on the tailnet.").into());
    };
    Ok(Link {
        own_ips: ipv4_first(&ips),
        viewer: viewer.clone(),
    })
}

struct CliPathMemo {
    read_at: Option<Instant>,
    paths: BTreeMap<String, String>,
}

static CLI_PATH_MEMO: Mutex<CliPathMemo> = Mutex::new(CliPathMemo {
    read_at: None,
    paths: BTreeMap::new(),
});

/// Network path (`direct` / `relay:<region>`) of a viewer, from a status snapshot at most 5 s old.
pub fn route_to(viewer_key: &str) -> Option<String> {
    route_to_with(viewer_key, peers)
}

/// [`route_to`] with an explicit peer source.
pub fn route_to_with(
    viewer_key: &str,
    fetch: impl FnOnce() -> Result<Vec<Node>, Error>,
) -> Option<String> {
    let stale = {
        let cache = CLI_PATH_MEMO.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .read_at
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
    };
    if stale {
        if let Ok(nodes) = fetch() {
            let mut next = BTreeMap::new();
            for node in nodes {
                if let Some(path) = node.route() {
                    next.insert(node.id.clone(), path);
                }
            }
            let mut cache = CLI_PATH_MEMO.lock().unwrap_or_else(|e| e.into_inner());
            cache.paths = next;
            cache.read_at = Some(Instant::now());
        }
    }
    let cache = CLI_PATH_MEMO.lock().unwrap_or_else(|e| e.into_inner());
    cache.paths.get(viewer_key).cloned()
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
pub fn check_status(data: &[u8]) -> Result<CheckedStatus, Error> {
    let state = State::parse(data)?;
    if state.daemon_state == "Starting" {
        return Err(TailnetFault::reconnecting().into());
    }
    if state.daemon_state != "Running" {
        return Err(TailnetFault::new("Tailscale is not connected.").into());
    }
    let https_error = || -> Error {
        TailnetFault::new("HTTPS needs both a Tailscale address and a DNS name.").into()
    };
    let node = state.self_node.as_ref().ok_or_else(https_error)?;
    let addresses = match &node.ips {
        Some(a) if !a.is_empty() => a.clone(),
        _ => return Err(https_error()),
    };
    let url = node.url().ok_or_else(https_error)?;
    let host = crate::http::url_host(&url).ok_or_else(https_error)?;
    if !node.online {
        return Err(TailnetFault::reconnecting().into());
    }
    let tls_names = match &state.tls_names {
        Some(c) if !c.is_empty() => c.clone(),
        _ => {
            return Err(TailnetFault::new(
                "Turn on MagicDNS and HTTPS Certificates in the Tailscale admin console: https://login.tailscale.com/admin/dns",
            )
            .into())
        }
    };
    Ok(CheckedStatus {
        url,
        host,
        addresses,
        tls_names,
        peers: state.peer_nodes(),
    })
}

/// [`connect`] with an explicit CLI path: validates status and sets up the private Serve route.
pub fn configure_with_cli(cli: &str) -> Result<TailnetAccess, Error> {
    let validated = check_status(&run(cli, &["status", "--json"])?)?;
    let authority = format!("{}:{TAILNET_PORT}", validated.host);
    let config = decode_object(&run(cli, &["serve", "status", "--json"])?)?;
    if config
        .object("AllowFunnel")
        .and_then(|f| f.bool(&authority))
        == Some(true)
    {
        return Err(TailnetFault::new(format!(
            "Tailscale port {TAILNET_PORT} is public. {APP_NAME} requires a private Serve route."
        ))
        .into());
    }
    let port_key = TAILNET_PORT.to_string();
    if let Some(tcp) = config.object("TCP").and_then(|t| t.object(&port_key)) {
        let proxy = config
            .object("Web")
            .and_then(|w| w.object(&authority))
            .and_then(|e| e.object("Handlers"))
            .and_then(|h| h.object("/"))
            .and_then(|r| r.str("Proxy"));
        if tcp.bool("HTTPS") != Some(true) || proxy != Some(LOOPBACK_URL) {
            return Err(TailnetFault::new(format!(
                "Tailscale port {TAILNET_PORT} already serves a different application."
            ))
            .into());
        }
    } else {
        let https = format!("--https={TAILNET_PORT}");
        run(cli, &["serve", "--bg", &https, LOOPBACK_URL])?;
    }
    Ok(TailnetAccess {
        url: validated.url,
        addresses: validated.addresses,
        peers: validated.peers,
    })
}

/// Runs the CLI without a console window, returning stdout; a non-zero exit is a transient
/// error. A run that takes longer than [`WINDOWS_CLI_TIMEOUT`] is stopped.
#[cfg(target_os = "windows")]
fn run(executable: &str, arguments: &[&str]) -> Result<Vec<u8>, Error> {
    let output = polter_win_system::tailscale::run_hidden(
        std::path::Path::new(executable),
        arguments,
        WINDOWS_CLI_TIMEOUT,
    )
    .map_err(|e| Error::Io(crate::error::os_error_text(&e)))?;
    match output.code {
        Some(0) => Ok(output.stdout),
        code => {
            let mut detail = output.stderr;
            detail.extend_from_slice(&output.stdout);
            let message = String::from_utf8_lossy(&detail).trim().to_owned();
            let message = match (message.is_empty(), code) {
                (false, _) => message,
                (true, Some(code)) => format!("Tailscale exited with code {code}."),
                (true, None) => "Tailscale did not answer in time.".to_owned(),
            };
            Err(TailnetFault::with_transient(message, true).into())
        }
    }
}

/// Longest wait for one Tailscale CLI run on Windows (`serve --bg` can take a few seconds).
#[cfg(target_os = "windows")]
pub const WINDOWS_CLI_TIMEOUT: Duration = Duration::from_secs(60);

/// Runs the CLI with `TERM=dumb`, returning stdout; a non-zero exit is a transient error.
#[cfg(unix)]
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
        let code = exit_status(&output.status);
        let mut detail = output.stderr;
        detail.extend_from_slice(&output.stdout);
        let message = String::from_utf8_lossy(&detail).trim().to_owned();
        #[cfg(target_os = "linux")]
        if is_operator_denial(&message) {
            return Err(TailnetFault::new(operator_message(&message)).into());
        }
        let message = if message.is_empty() {
            format!("Tailscale exited with code {code}.")
        } else {
            message
        };
        return Err(TailnetFault::with_transient(message, true).into());
    }
    Ok(output.stdout)
}

/// True when tailscaled refused a request because the calling user is neither root nor the
/// operator (`tailscale serve` prints "Access denied: serve config denied").
#[cfg(target_os = "linux")]
pub fn is_operator_denial(cli_output: &str) -> bool {
    let lower = cli_output.to_ascii_lowercase();
    lower.contains("access denied") || lower.contains("--operator")
}

/// What to do about an operator denial; not transient, since retrying cannot help.
#[cfg(target_os = "linux")]
pub fn operator_message(cli_output: &str) -> String {
    let user = std::env::var("USER")
        .ok()
        .filter(|u| {
            !u.is_empty()
                && u.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        })
        .unwrap_or_else(|| "$USER".to_owned());
    let first = cli_output.lines().next().unwrap_or("").trim();
    format!(
        "Tailscale refused to set up {APP_NAME}'s HTTPS route ({first}). Allow this user to manage Tailscale once with: sudo tailscale set --operator={user} then start {APP_NAME} again."
    )
}

/// `Process.terminationStatus`: the exit code, or the signal number when killed by a signal.
#[cfg(unix)]
fn exit_status(status: &std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status.code().or_else(|| status.signal()).unwrap_or(-1)
}
