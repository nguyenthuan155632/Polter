//! Script- and agent-friendly command line, built into the app binary. Commands talk to the
//! running host over its loopback API (`http://127.0.0.1:17581`).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::{Command, ExitStatus};
use std::time::Duration;

use polter_brand::{APP_NAME, CLI_NAME};
use polter_json::{Object, Value};
use polter_net::wol::{self, WakeContext};
use polter_net::{desktops, direct, tailnet, LanAccess};

/// Runs one command with the arguments after its name; returns the exit code.
type Handler = fn(&mut Cli, &[String]) -> i32;

/// Every command the binary answers to, with its handler.
const COMMANDS: &[(&str, Handler)] = &[
    ("start", Cli::start_host),
    ("stop", Cli::stop_host),
    ("url", Cli::show_url),
    ("status", Cli::show_status),
    ("update", Cli::self_update),
    ("display", Cli::display_command),
    ("direct", Cli::gate_command),
    ("wake", Cli::wake_command),
    #[cfg(target_os = "linux")]
    ("open", Cli::open_command),
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    ("autostart", Cli::autostart_command),
];

/// Spellings that print the help text.
const HELP_WORDS: [&str; 3] = ["help", "--help", "-h"];

/// Usage and description of each help row; `{app}` stands for the product name.
const HELP_ROWS: &[(&str, &str)] = &[
    #[cfg(target_os = "macos")]
    ("", "Open the {app} desktop window"),
    #[cfg(target_os = "linux")]
    ("", "Run the {app} host in the foreground"),
    #[cfg(target_os = "windows")]
    ("", "Run the {app} host in this console"),
    (
        "start [--headless]",
        "Launch host in background and wait until ready",
    ),
    ("stop", "Stop the running {app} host"),
    #[cfg(not(target_os = "linux"))]
    (
        "status",
        "Show host status, URL, displays, and online peers",
    ),
    #[cfg(target_os = "linux")]
    (
        "status [--brief]",
        "Show host status, URL, displays, and online peers",
    ),
    #[cfg(not(target_os = "linux"))]
    ("url", "Print this device's HTTPS remote desktop URL"),
    #[cfg(target_os = "linux")]
    ("url [--qr]", "Print this device's HTTPS remote desktop URL"),
    ("update", "Check for updates and install if available"),
    (
        "display add --width W --height H [--hidpi]",
        "Create a virtual display",
    ),
    ("display remove", "Remove the virtual display"),
    (
        "direct on [--port N]",
        "Enable Direct Network (LAN / VPN) listener",
    ),
    ("direct off", "Disable Direct Network listener"),
    (
        "direct rotate-token",
        "Generate a new Direct Network access token",
    ),
    (
        "wake <peer|mac>",
        "Send Wake-on-LAN packet to an offline peer or MAC",
    ),
    #[cfg(target_os = "linux")]
    (
        "open <peer>",
        "Open another computer's remote desktop in the browser",
    ),
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    (
        "autostart on|off",
        "Start the {app} host when you sign in, or not",
    ),
    ("--help", "Show this help message"),
];

/// The help row that stands for both `display` rows where virtual displays are not offered.
#[cfg(target_os = "linux")]
const NO_VIRTUAL_ROW: (&str, &str) = (
    "display add|remove",
    "Not offered here: needs X11 (spare output or VNC), Sway, GNOME",
);

/// Column at which help descriptions start.
const HELP_COLUMN: usize = 37;

const SHORT_WAIT: Duration = Duration::from_secs(5);
const GATE_WAIT: Duration = Duration::from_secs(10);
const UPDATE_WAIT: Duration = Duration::from_secs(15);

fn handler_for(name: &str) -> Option<Handler> {
    COMMANDS
        .iter()
        .find(|(command, _)| *command == name)
        .map(|(_, handler)| *handler)
}

/// True when the arguments name a CLI command (not `--daemon`, `--headless` or `-psn_…`).
pub fn is_command(args: &[String]) -> bool {
    args.get(1)
        .is_some_and(|word| HELP_WORDS.contains(&word.as_str()) || handler_for(word).is_some())
}

/// The help text (without the trailing newline), with the `display` rows only where this
/// desktop offers virtual displays.
pub fn help_text() -> String {
    help_text_for(live_virtual_displays())
}

/// Whether virtual displays can be made here: as the running host says, else as the desktop
/// this command runs in offers. Always on macOS and Windows, whose help does not depend on it.
fn live_virtual_displays() -> bool {
    #[cfg(target_os = "linux")]
    {
        let reported = loopback_call(
            tailnet::LOOPBACK_PORT,
            "GET",
            "/api/status",
            None,
            SHORT_WAIT,
        )
        .object()
        .ok()
        .and_then(|status| status.bool("virtualDisplays"));
        reported.unwrap_or_else(desktop_offers_virtual)
    }
    #[cfg(not(target_os = "linux"))]
    true
}

/// Whether the desktop this command runs in offers virtual displays.
#[cfg(target_os = "linux")]
fn desktop_offers_virtual() -> bool {
    polter_desktop::virtual_offered(&polter_desktop::detect())
}

/// Why the desktop this command runs in shows no display, as the host prints it at start.
#[cfg(target_os = "linux")]
fn no_display_cause() -> String {
    match polter_desktop::outputs_of(&polter_desktop::detect()) {
        Err(why) => why,
        Ok(_) => "the desktop reports no monitor".to_string(),
    }
}

/// The help text for a desktop that does (or does not) offer virtual displays; on macOS and
/// Windows the `display` rows are always there.
pub fn help_text_for(virtual_displays: bool) -> String {
    let mut text = format!("{APP_NAME} - Remote desktop over Tailscale\n\nUsage:\n");
    let mut rows: Vec<(&str, &str)> = Vec::new();
    for row in HELP_ROWS {
        if virtual_displays || !cfg!(target_os = "linux") || !row.0.starts_with("display ") {
            rows.push(*row);
            continue;
        }
        #[cfg(target_os = "linux")]
        if !rows.contains(&NO_VIRTUAL_ROW) {
            rows.push(NO_VIRTUAL_ROW);
        }
    }
    for (usage, description) in &rows {
        let head = format!("  {CLI_NAME} {usage}");
        let head = head.trim_end();
        let width = head.chars().count();
        text.push_str(head);
        // A usage that reaches the description column pushes its description to the next line.
        let gap = if width < HELP_COLUMN {
            HELP_COLUMN - width
        } else {
            text.push('\n');
            HELP_COLUMN
        };
        text.push_str(&" ".repeat(gap));
        text.push_str(&description.replace("{app}", APP_NAME));
        text.push('\n');
    }
    if let Some(url) = crate::troubleshoot::GUIDE_URL {
        text.push_str(&format!("\nTroubleshooting & agent guide: {url}\n"));
    }
    text.pop();
    text
}

/// Result of a loopback API call.
#[derive(Debug, Clone, PartialEq)]
pub enum LocalResult {
    /// An HTTP response: status and body.
    Response(u16, Vec<u8>),
    /// Nothing listens on the port.
    NotRunning,
    /// Any other failure, with its description.
    TransportError(String),
}

/// Why a loopback call did not produce what the command wanted.
enum CallFailure {
    /// The host is not running.
    Stopped,
    /// The request never completed.
    Transport(String),
    /// The host answered with something else; carries its `error` text, if any.
    Refused(Option<String>),
}

impl CallFailure {
    /// The message to print: `stopped` when the host is not running, `fallback` when the host
    /// refused without saying why.
    fn text(self, stopped: &str, fallback: &str) -> String {
        match self {
            CallFailure::Stopped => stopped.to_string(),
            CallFailure::Transport(message) => message,
            CallFailure::Refused(reason) => reason.unwrap_or_else(|| fallback.to_string()),
        }
    }
}

impl LocalResult {
    /// The body of a 200 response.
    fn accepted(self) -> Result<Vec<u8>, CallFailure> {
        match self {
            LocalResult::Response(200, body) => Ok(body),
            LocalResult::Response(_, body) => Err(CallFailure::Refused(error_field(&body))),
            LocalResult::NotRunning => Err(CallFailure::Stopped),
            LocalResult::TransportError(message) => Err(CallFailure::Transport(message)),
        }
    }

    /// The JSON object of a 200 response.
    fn object(self) -> Result<Object, CallFailure> {
        let body = self.accepted()?;
        polter_json::parse_object(&body).ok_or_else(|| CallFailure::Refused(error_field(&body)))
    }
}

/// Performs a loopback API call: method, path, JSON body, timeout.
pub type LocalApi = Box<dyn Fn(&str, &str, Option<&Object>, Duration) -> LocalResult>;
/// Lines describing tailnet peers, or a discovery error.
pub type Roster = Box<dyn Fn() -> (Vec<String>, Option<String>)>;
/// The tailnet's computers that run the host, or why they are not known.
pub type PeerLinks = Box<dyn Fn() -> Result<Vec<PeerLink>, String>>;
/// Opens a link in the browser, or says why it could not.
pub type Opener = Box<dyn Fn(&str) -> Result<(), String>>;

/// What a command needs; replaced in tests.
pub struct Cli {
    /// Loopback API.
    pub api: LocalApi,
    /// Peer lines for `status`.
    pub roster: Roster,
    /// Settings file.
    pub settings_path: PathBuf,
    /// Standard output.
    pub out: Box<dyn Write>,
    /// Standard error.
    pub err: Box<dyn Write>,
    /// Standard output is a terminal (QR codes are drawn only there).
    pub tty: bool,
    /// The desktop this command runs in offers virtual displays.
    pub virtual_here: Box<dyn Fn() -> bool>,
    /// Why the desktop this command runs in shows no display.
    pub no_display_cause: Box<dyn Fn() -> String>,
    /// The tailnet's computers that run the host, for `open`.
    pub peers: PeerLinks,
    /// Opens a link in the browser, for `open`.
    pub opener: Opener,
}

/// A computer of the tailnet that `open` can show.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PeerLink {
    /// Tailscale node ID.
    pub id: String,
    /// Name shown for it.
    pub name: String,
    /// Its MagicDNS name.
    pub dns: String,
    /// Its viewer link.
    pub url: Option<String>,
    /// Answered just now.
    pub online: bool,
}

/// The peer `query` names: the same order of matches as `wake` uses for its cache (ID, name,
/// DNS name, first DNS label, then a part of the name or DNS name). Several partial matches
/// are an error naming them.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn find_peer<'a>(query: &str, peers: &'a [PeerLink]) -> Result<&'a PeerLink, String> {
    let lower = query.trim().to_lowercase();
    let dns = |p: &PeerLink| p.dns.trim_end_matches('.').to_lowercase();
    let first_label = |p: &PeerLink| dns(p).split('.').next().unwrap_or("").to_string();
    let exact = peers
        .iter()
        .find(|p| p.id.to_lowercase() == lower)
        .or_else(|| peers.iter().find(|p| p.name.to_lowercase() == lower))
        .or_else(|| peers.iter().find(|p| dns(p) == lower))
        .or_else(|| peers.iter().find(|p| first_label(p) == lower));
    if let Some(peer) = exact {
        return Ok(peer);
    }
    let partial: Vec<&PeerLink> = peers
        .iter()
        .filter(|p| p.name.to_lowercase().contains(&lower) || dns(p).contains(&lower))
        .collect();
    match partial.as_slice() {
        [one] => Ok(one),
        [] => Err(format!(
            "No computer named '{}' on your tailnet. `{CLI_NAME} status` lists them.",
            query.trim()
        )),
        many => Err(format!(
            "'{}' matches {}; give the whole name.",
            query.trim(),
            many.iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// The tailnet's computers that run the host, with their viewer links.
#[cfg(target_os = "linux")]
pub fn tailnet_links(settings_path: &Path) -> Result<Vec<PeerLink>, String> {
    let nodes = tailnet::peers().map_err(|e| e.message().to_string())?;
    let peers = desktops::discover(&HashMap::new(), None, settings_path, None)
        .map_err(|e| e.message().to_string())?;
    let node_index: HashMap<&str, &polter_net::Node> =
        nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    Ok(peers
        .iter()
        .map(|peer| {
            let node = node_index.get(peer.id.as_str()).copied();
            PeerLink {
                id: peer.id.clone(),
                name: peer.name.clone(),
                dns: node.map(|n| n.node_fqdn.clone()).unwrap_or_default(),
                url: node
                    .and_then(|n| n.url())
                    .or_else(|| peer.url.clone())
                    .filter(|url| !url.is_empty()),
                online: peer.available,
            }
        })
        .collect())
}

/// Opens `url` in the browser with `xdg-open`.
#[cfg(target_os = "linux")]
fn open_in_browser(url: &str) -> Result<(), String> {
    match std::process::Command::new("xdg-open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .status()
    {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!(
            "xdg-open failed ({status}); open {url} in a browser."
        )),
        Err(e) => Err(format!(
            "xdg-open could not be run ({e}); open {url} in a browser."
        )),
    }
}

/// A parsed HTTP/1.1 response head.
struct ResponseHead {
    status: u16,
    fields: HashMap<String, String>,
}

impl ResponseHead {
    fn parse(head: &str) -> Option<ResponseHead> {
        let mut lines = head.split("\r\n");
        let status = lines.next()?.split(' ').nth(1)?.parse().ok()?;
        let fields = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
            .collect();
        Some(ResponseHead { status, fields })
    }

    fn is_chunked(&self) -> bool {
        self.fields
            .get("transfer-encoding")
            .is_some_and(|coding| coding.eq_ignore_ascii_case("chunked"))
    }

    fn declared_length(&self) -> Option<usize> {
        self.fields.get("content-length")?.parse().ok()
    }
}

/// Reads one HTTP/1.1 response from a `Connection: close` stream.
fn read_response(stream: &mut TcpStream) -> std::io::Result<(u16, Vec<u8>)> {
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    };
    let head = ResponseHead::parse(&String::from_utf8_lossy(&raw[..split]))
        .ok_or(std::io::ErrorKind::InvalidData)?;
    let payload = &raw[split + 4..];
    let body = if head.is_chunked() {
        join_chunks(payload).ok_or(std::io::ErrorKind::InvalidData)?
    } else {
        let length = head.declared_length().unwrap_or(payload.len());
        payload[..length.min(payload.len())].to_vec()
    };
    Ok((head.status, body))
}

/// Decodes a chunked body up to its terminating zero-size chunk.
fn join_chunks(mut rest: &[u8]) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let eol = rest.windows(2).position(|w| w == b"\r\n")?;
        let size_text = std::str::from_utf8(&rest[..eol]).ok()?;
        let size = usize::from_str_radix(size_text.split(';').next()?.trim(), 16).ok()?;
        rest = &rest[eol + 2..];
        if size == 0 {
            return Some(body);
        }
        body.extend_from_slice(rest.get(..size)?);
        rest = rest.get(size + 2..)?;
    }
}

fn transport_text(e: &std::io::Error) -> String {
    use std::io::ErrorKind::{
        BrokenPipe, ConnectionAborted, ConnectionReset, TimedOut, UnexpectedEof, WouldBlock,
    };
    match e.kind() {
        TimedOut | WouldBlock => "The request timed out.".to_string(),
        ConnectionReset | ConnectionAborted | UnexpectedEof | BrokenPipe => {
            "The network connection was lost.".to_string()
        }
        _ => format!("Could not reach local {APP_NAME} host."),
    }
}

/// The bytes of one request to `authority`, with its JSON body if any.
fn request_bytes(authority: &str, method: &str, path: &str, body: Option<&Object>) -> Vec<u8> {
    let reads_only = matches!(method, "GET" | "HEAD");
    let payload = body.and_then(|b| polter_json::to_vec(&Value::Object(b.clone())).ok());
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {authority}\r\nAccept: */*\r\nConnection: close\r\n"
    );
    if !reads_only {
        head.push_str(&format!("Origin: http://{authority}\r\n"));
    }
    match &payload {
        Some(json) => head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            json.len()
        )),
        None if !reads_only => head.push_str("Content-Length: 0\r\n"),
        None => {}
    }
    head.push_str("\r\n");
    let mut bytes = head.into_bytes();
    bytes.extend(payload.unwrap_or_default());
    bytes
}

/// Calls the host's loopback API at `127.0.0.1:<port>`.
pub fn loopback_call(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&Object>,
    timeout: Duration,
) -> LocalResult {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = match TcpStream::connect_timeout(&addr, timeout) {
        Ok(stream) => stream,
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
            return LocalResult::NotRunning
        }
        Err(e) => return LocalResult::TransportError(transport_text(&e)),
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let request = request_bytes(&format!("127.0.0.1:{port}"), method, path, body);
    let exchange = stream
        .write_all(&request)
        .and_then(|()| read_response(&mut stream));
    match exchange {
        Ok((status, body)) => LocalResult::Response(status, body),
        Err(e) => LocalResult::TransportError(transport_text(&e)),
    }
}

/// The roster line of one discovered peer, with its tailnet node when known.
fn roster_line(peer: &polter_net::PeerHost, node: Option<&polter_net::Node>) -> String {
    let mut traits: Vec<String> = Vec::new();
    if let Some(os) = node.map(|n| n.os.as_str()).filter(|os| !os.is_empty()) {
        traits.push(os.to_string());
    }
    if peer.available {
        traits.push("online".to_string());
        let route: Vec<String> = [
            peer.route.clone(),
            peer.probe_ms.map(|ms| format!("{ms}ms")),
        ]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect();
        if !route.is_empty() {
            traits.push(route.join(" "));
        }
    } else {
        traits.push("offline".to_string());
    }
    let summary = format!("{} ({})", peer.name, traits.join(", "));
    match node.and_then(|n| n.url()).filter(|url| !url.is_empty()) {
        Some(url) => format!("{summary}: {url}"),
        None => summary,
    }
}

/// Peer lines from Tailscale and peer discovery.
pub fn tailnet_roster(settings_path: &Path) -> (Vec<String>, Option<String>) {
    let found = tailnet::peers().and_then(|nodes| {
        desktops::discover(&HashMap::new(), None, settings_path, None).map(|peers| (nodes, peers))
    });
    match found {
        Ok((nodes, peers)) => {
            let node_index: HashMap<&str, &polter_net::Node> =
                nodes.iter().map(|n| (n.id.as_str(), n)).collect();
            let lines = peers
                .iter()
                .map(|peer| roster_line(peer, node_index.get(peer.id.as_str()).copied()))
                .collect();
            (lines, None)
        }
        Err(e) => (Vec::new(), Some(e.message().to_string())),
    }
}

/// Typed reads of the loosely typed objects the host reports.
trait Fields {
    /// A string field, trimmed; `None` when missing or blank.
    fn text(&self, key: &str) -> Option<String>;
    /// A numeric field rounded half away from zero; 0 when missing.
    fn rounded(&self, key: &str) -> i64;
    /// A numeric field that holds an integer.
    fn whole(&self, key: &str) -> Option<i64>;
    /// True when the field is the boolean `true`.
    fn flag(&self, key: &str) -> bool;
    /// The objects of an array field.
    fn rows(&self, key: &str) -> Vec<Object>;
}

impl Fields for Object {
    fn text(&self, key: &str) -> Option<String> {
        let trimmed = self.str(key)?.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    fn rounded(&self, key: &str) -> i64 {
        match self.get(key) {
            Some(Value::Number(n)) => n
                .as_i64_exact()
                .unwrap_or_else(|| n.as_f64().round() as i64),
            _ => 0,
        }
    }

    fn whole(&self, key: &str) -> Option<i64> {
        match self.get(key) {
            Some(Value::Number(n)) => n.as_i64_exact(),
            _ => None,
        }
    }

    fn flag(&self, key: &str) -> bool {
        self.bool(key) == Some(true)
    }

    fn rows(&self, key: &str) -> Vec<Object> {
        self.get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_object().cloned())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// `name (a, b, c)`, or just `name` when there is nothing to add.
fn with_details(name: String, details: &[String]) -> String {
    if details.is_empty() {
        name
    } else {
        format!("{name} ({})", details.join(", "))
    }
}

/// One line of the `Displays:` section.
pub fn display_summary(display: &Object) -> String {
    let name = display
        .text("name")
        .or_else(|| display.text("id"))
        .unwrap_or_else(|| "Display".to_string());
    let points = (display.rounded("width"), display.rounded("height"));
    let pixels = (
        display.rounded("pixelWidth"),
        display.rounded("pixelHeight"),
    );
    let hz = display.rounded("refreshRate");
    let mut details: Vec<String> = Vec::new();
    if points.0 > 0 && points.1 > 0 {
        details.push(format!("{}x{}", points.0, points.1));
    }
    if pixels.0 > 0 && pixels.1 > 0 && pixels != points {
        details.push(format!("{}x{} px", pixels.0, pixels.1));
    }
    if hz > 0 {
        details.push(format!("{hz}Hz"));
    }
    for (key, tag) in [
        ("primary", "primary"),
        ("isVirtual", "virtual"),
        ("hdr", "HDR"),
    ] {
        if display.flag(key) {
            details.push(tag.to_string());
        }
    }
    details.extend(display.text("gpu"));
    with_details(name, &details)
}

/// One line of the `Sessions:` section.
pub fn session_summary(session: &Object) -> String {
    let (width, height) = (session.rounded("width"), session.rounded("height"));
    let fps = session.rounded("fps");
    let mut details: Vec<String> = Vec::new();
    if width > 0 && height > 0 {
        details.push(format!("{width}x{height}"));
    }
    if fps > 0 {
        details.push(format!("{fps}fps"));
    }
    details.extend(session.text("encoder").or_else(|| session.text("codec")));
    match session.text("networkPath") {
        Some(route) => details.push(route),
        None if session.flag("direct") => details.push("direct".to_string()),
        None => {}
    }
    details.extend(session.text("connectionState"));
    if let Some(ice) = session.text("iceState").filter(|ice| ice != "connected") {
        details.push(format!("ice={ice}"));
    }
    if matches!(
        session.get("framesEncoded"),
        Some(Value::Number(_) | Value::Bool(_))
    ) {
        details.push(format!("frames={}", session.rounded("framesEncoded")));
    }
    if details.is_empty() {
        session.text("id").unwrap_or_else(|| "active".to_string())
    } else {
        details.join(", ")
    }
}

fn error_field(body: &[u8]) -> Option<String> {
    polter_json::parse_object(body).and_then(|o| o.str("error").map(str::to_string))
}

/// What `/api/status` says about the gate (the Direct Network listener).
struct GateStatus {
    enabled: bool,
    port: i64,
    links: Vec<String>,
    /// Up, with at least one link and no error.
    usable: bool,
    problem: Option<String>,
}

impl GateStatus {
    fn read(status: &Object) -> GateStatus {
        let gate = status.object("direct");
        let enabled = gate.is_some_and(|g| g.flag("enabled"));
        let links = gate
            .and_then(|g| g.string_array("urls"))
            .unwrap_or_default();
        let error = gate.and_then(|g| g.get("error"));
        GateStatus {
            enabled,
            port: gate
                .and_then(|g| g.whole("port"))
                .unwrap_or(i64::from(LanAccess::STANDARD_PORT)),
            usable: enabled
                && gate.is_some_and(|g| g.flag("listening"))
                && !links.is_empty()
                && error.is_none(),
            problem: error.and_then(Value::as_str).map(str::to_string),
            links,
        }
    }
}

/// What the user still has to do before the host can be reached, most pressing first;
/// `no_display` is the advice when there is no display.
fn pending_actions(status: &Object, gate: &GateStatus, no_display: Option<String>) -> Vec<String> {
    let mut actions: Vec<String> = Vec::new();
    #[cfg(not(target_os = "linux"))]
    {
        if !status.flag("screenRecording") {
            actions.push(format!("Enable Screen Recording for {APP_NAME} in System Settings -> Privacy & Security -> Screen Recording."));
        }
        if !status.flag("accessibility") {
            actions.push(format!("Enable Accessibility for {APP_NAME} in System Settings -> Privacy & Security -> Accessibility."));
        }
    }
    #[cfg(target_os = "linux")]
    if !(status.flag("screenRecording") && status.flag("accessibility")) {
        actions.push(sharing_action(status));
    }
    let tailnet_problem = status.str("networkError");
    let tailnet_usable =
        status.str("url").is_some_and(|url| !url.is_empty()) && tailnet_problem.is_none();
    if !tailnet_usable && !gate.usable {
        actions.push(
            gate.problem
                .clone()
                .or_else(|| tailnet_problem.map(str::to_string))
                .unwrap_or_else(|| format!("Connect Tailscale and enable HTTPS on your tailnet, or enable Direct Network (`{CLI_NAME} direct on`).")),
        );
    }
    actions.extend(no_display);
    actions
}

/// The advice when no display is found and virtual displays can be made.
fn add_display_advice() -> String {
    format!("No display detected. Run `{CLI_NAME} display add --width 1920 --height 1080 --hidpi` to create a virtual display.")
}

/// What to do about a screen that may not be shared or controlled yet: on GNOME and KDE the
/// person at the computer approves it in the desktop's own dialog.
#[cfg(target_os = "linux")]
fn sharing_action(status: &Object) -> String {
    const APPROVE: &str =
        "someone at this computer must accept the screen sharing request (choose the screens and allow remote control)";
    let Some(sharing) = status.object("screenSharing") else {
        let why = status
            .text("displayError")
            .unwrap_or_else(|| "this desktop is not supported".to_string());
        return format!("The screen cannot be shared or controlled: {why}");
    };
    match sharing.str("state") {
        Some("waiting") => {
            format!("Screen sharing is waiting for approval: {APPROVE} shown on its screen now.")
        }
        Some("failed") => format!(
            "Screen sharing was not approved ({}): {APPROVE}; the next connection asks again.",
            sharing
                .text("message")
                .unwrap_or_else(|| "failed".to_string())
        ),
        _ => {
            format!("Screen sharing is not approved yet: {APPROVE} when the first viewer connects.")
        }
    }
}

/// The advice printed when a session runs through a DERP relay.
fn relay_hint(sessions: &[Object]) -> Option<String> {
    let mut regions: Vec<&str> = sessions
        .iter()
        .filter_map(|session| session.str("networkPath")?.strip_prefix("relay:"))
        .map(str::trim)
        .collect();
    if regions.is_empty() {
        return None;
    }
    regions.sort_unstable();
    regions.dedup();
    regions.retain(|region| !region.is_empty());
    let derp = if regions.is_empty() {
        "DERP".to_string()
    } else {
        format!("DERP ({})", regions.join(", "))
    };
    Some(format!("Active session is relayed via {derp}. Run `tailscale netcheck` and check proxy bypass (Tailscale app, 100.64.0.0/10, fd7a:115c:a1e0::/48), IPv6, or router UPnP/NAT-PMP."))
}

/// The `Version:` line, when the host reports its version.
fn version_line(status: &Object) -> Option<String> {
    let update = status.object("update")?;
    let current = update
        .str("current")
        .or_else(|| update.str("currentVersion"))
        .filter(|version| !version.is_empty())?;
    Some(
        match update
            .str("available")
            .filter(|newer| !newer.is_empty() && *newer != current)
        {
            Some(newer) => {
                format!("Version:  {current} ({newer} available; run `{CLI_NAME} update`)")
            }
            None => format!("Version:  {current}"),
        },
    )
}

/// Arguments of `wake`.
struct WakeRequest {
    target: Option<String>,
    broadcast: Option<String>,
}

/// How parsing the `wake` arguments ended early.
enum WakeStop {
    /// `--help` was given.
    Usage,
    /// An argument was wrong; carries the message.
    Invalid(String),
}

impl WakeRequest {
    fn parse(args: &[String]) -> Result<WakeRequest, WakeStop> {
        let mut request = WakeRequest {
            target: None,
            broadcast: None,
        };
        let mut words = args.iter();
        while let Some(word) = words.next() {
            match word.as_str() {
                "--broadcast" => match words.next() {
                    Some(address) => request.broadcast = Some(address.clone()),
                    None => {
                        return Err(WakeStop::Invalid(
                            "--broadcast needs an IPv4 address.".to_string(),
                        ))
                    }
                },
                "--help" | "-h" => return Err(WakeStop::Usage),
                flag if flag.starts_with('-') => {
                    return Err(WakeStop::Invalid(format!("Unknown flag: {flag}")))
                }
                name if request.target.is_none() => request.target = Some(name.to_string()),
                extra => return Err(WakeStop::Invalid(format!("Unexpected argument: {extra}"))),
            }
        }
        Ok(request)
    }
}

/// Runs `open <flags> <app bundle> <app_args>` and waits for `open` to exit.
#[cfg(target_os = "macos")]
fn open_bundle(flags: &[&str], app_args: &[&str]) -> std::io::Result<ExitStatus> {
    Command::new("/usr/bin/open")
        .args(flags)
        .arg(crate::system::resolve_app_bundle_path())
        .args(app_args)
        .status()
}

impl Cli {
    /// The live CLI: the host on its loopback port, the real settings file, stdout and stderr.
    pub fn live() -> Cli {
        let settings_path = polter_net::settings::default_path();
        let roster_settings = settings_path.clone();
        Cli {
            api: Box::new(|method, path, body, timeout| {
                loopback_call(tailnet::LOOPBACK_PORT, method, path, body, timeout)
            }),
            roster: Box::new(move || tailnet_roster(&roster_settings)),
            #[cfg(target_os = "linux")]
            peers: {
                let settings = settings_path.clone();
                Box::new(move || tailnet_links(&settings))
            },
            #[cfg(not(target_os = "linux"))]
            peers: Box::new(|| Ok(Vec::new())),
            settings_path,
            out: Box::new(std::io::stdout()),
            err: Box::new(std::io::stderr()),
            tty: std::io::IsTerminal::is_terminal(&std::io::stdout()),
            #[cfg(target_os = "linux")]
            virtual_here: Box::new(desktop_offers_virtual),
            #[cfg(not(target_os = "linux"))]
            virtual_here: Box::new(|| true),
            #[cfg(target_os = "linux")]
            no_display_cause: Box::new(no_display_cause),
            #[cfg(not(target_os = "linux"))]
            no_display_cause: Box::new(String::new),
            #[cfg(target_os = "linux")]
            opener: Box::new(open_in_browser),
            #[cfg(not(target_os = "linux"))]
            opener: Box::new(|_| Err("Not offered here.".to_string())),
        }
    }

    fn say(&mut self, line: &str) {
        let _ = writeln!(self.out, "{line}");
    }

    fn fail(&mut self, message: &str) -> i32 {
        let _ = writeln!(self.err, "Error: {message}");
        1
    }

    /// Prints a header line followed by a bulleted list.
    fn list(stream: &mut dyn Write, header: &str, items: &[String]) {
        let _ = writeln!(stream, "{header}");
        for item in items {
            let _ = writeln!(stream, "  - {item}");
        }
    }

    /// Prints the `Peers:` section to stdout, or to stderr when `to_err` is set.
    fn print_roster(&mut self, to_err: bool) {
        let (lines, problem) = (self.roster)();
        let stream: &mut dyn Write = if to_err {
            &mut *self.err
        } else {
            &mut *self.out
        };
        match problem.filter(|p| !p.is_empty()) {
            Some(problem) => {
                let _ = writeln!(stream, "Peers:    unavailable ({problem})");
            }
            None if lines.is_empty() => {
                let _ = writeln!(stream, "Peers:    (none)");
            }
            None => Self::list(stream, "Peers:", &lines),
        }
    }

    fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&Object>,
        timeout: Duration,
    ) -> LocalResult {
        (self.api)(method, path, body, timeout)
    }

    fn host_status(&self) -> Option<Object> {
        self.call("GET", "/api/status", None, SHORT_WAIT)
            .object()
            .ok()
    }

    /// Runs `args[1]` with the rest as its arguments; returns the exit code.
    pub fn run(&mut self, args: &[String]) -> i32 {
        let name = args.get(1).map(String::as_str).unwrap_or("");
        let code = match handler_for(name) {
            Some(handler) => handler(self, args.get(2..).unwrap_or(&[])),
            None => {
                let help = help_text_for(self.virtual_displays());
                self.say(&help);
                if HELP_WORDS.contains(&name) {
                    0
                } else {
                    2
                }
            }
        };
        let _ = self.out.flush();
        let _ = self.err.flush();
        code
    }

    /// Whether virtual displays can be made: as the running host reports, else as the
    /// desktop here offers. Always on macOS and Windows.
    fn virtual_displays(&self) -> bool {
        if !cfg!(target_os = "linux") {
            return true;
        }
        self.host_status()
            .and_then(|status| status.bool("virtualDisplays"))
            .unwrap_or_else(|| (self.virtual_here)())
    }

    /// The advice when the host finds no display: make a virtual one where that is offered,
    /// else what the desktop says and what it would take.
    fn no_display_advice(&self, status: &Object) -> String {
        let offered = !cfg!(target_os = "linux")
            || status
                .bool("virtualDisplays")
                .unwrap_or_else(|| (self.virtual_here)());
        if offered {
            return add_display_advice();
        }
        format!(
            "Displays: none ({}). This desktop offers no virtual displays (they need X11 with a spare output or VNC, Sway, or GNOME): connect or turn on a monitor.",
            (self.no_display_cause)().trim_end_matches('.')
        )
    }

    /// Prints `url` as a QR code, indented as the host prints it.
    #[cfg(target_os = "linux")]
    fn print_qr(&mut self, url: &str) {
        for line in crate::linux::qr_lines(url).unwrap_or_default() {
            self.say(&format!("  {line}"));
        }
    }

    fn stopped_message() -> String {
        format!("{APP_NAME} is not running. Run `{CLI_NAME} start` first.")
    }

    fn start_host(&mut self, _args: &[String]) -> i32 {
        if let Some(status) = self.host_status().filter(|s| s.str("url").is_some()) {
            return self.print_report(&status, false);
        }
        // Start headless and in the background so agents and scripts never steal window focus.
        #[cfg(target_os = "macos")]
        if let Err(e) = open_bundle(&["-g", "-a"], &["--args", "--headless"]) {
            return self.fail(&format!(
                "Could not launch {APP_NAME}: {}",
                crate::main_thread::io_text(&e)
            ));
        }
        #[cfg(not(target_os = "macos"))]
        match crate::linux::launch_in_background() {
            Ok(how) => self.say(&how),
            Err(e) => return self.fail(&format!("Could not launch {APP_NAME}: {e}")),
        }
        let mut latest: Option<Object> = None;
        for _ in 0..60 {
            if let Some(status) = self.host_status() {
                let settled = ["url", "networkError"]
                    .iter()
                    .any(|key| status.str(key).is_some_and(|text| !text.is_empty()));
                if settled {
                    return self.print_report(&status, false);
                }
                latest = Some(status);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        match latest {
            Some(status) => self.print_report(&status, false),
            None => self.fail(&format!(
                "Timed out waiting for {APP_NAME} host on 127.0.0.1:{}.",
                tailnet::LOOPBACK_PORT
            )),
        }
    }

    fn stop_host(&mut self, _args: &[String]) -> i32 {
        #[cfg(target_os = "macos")]
        let stopped = crate::system::other_running_copies()
            .iter()
            .filter(|copy| copy.terminate())
            .count();
        #[cfg(not(target_os = "macos"))]
        let stopped = match crate::linux::stop_running() {
            Ok(count) => count,
            Err(e) => return self.fail(&e),
        };
        if stopped > 0 {
            self.say(&format!("Stopped {APP_NAME}."));
        } else {
            self.say(&format!("{APP_NAME} is not running."));
        }
        0
    }

    fn show_url(&mut self, args: &[String]) -> i32 {
        let Some(status) = self.host_status() else {
            return self.fail(&Self::stopped_message());
        };
        match status.str("url").filter(|url| !url.is_empty()) {
            Some(url) => {
                self.say(url);
                // A QR code in a terminal, or when asked for; never into a pipe unasked.
                #[cfg(target_os = "linux")]
                if self.tty || args.iter().any(|a| a == "--qr") {
                    self.print_qr(url);
                }
                #[cfg(not(target_os = "linux"))]
                let _ = args;
                0
            }
            None => self.fail(
                status
                    .str("networkError")
                    .unwrap_or("The Tailscale HTTPS address is not ready yet."),
            ),
        }
    }

    fn show_status(&mut self, args: &[String]) -> i32 {
        #[cfg(target_os = "linux")]
        if args.iter().any(|a| a == "--brief") {
            return self.print_brief();
        }
        #[cfg(not(target_os = "linux"))]
        let _ = args;
        if let Some(status) = self.host_status() {
            let qr = cfg!(target_os = "linux") && self.tty;
            return self.report(&status, true, qr);
        }
        let _ = writeln!(self.err, "Status:   Not running");
        self.print_roster(true);
        let _ = write!(
            self.err,
            "\nNeeds attention:\n  - {APP_NAME} is not running. Run `{CLI_NAME} start`.\n"
        );
        1
    }

    /// `status --brief`: the troubleshooting brief the macOS menu copies, printed so it can be
    /// piped or copied. Prints it even when the host is not running.
    #[cfg(target_os = "linux")]
    fn print_brief(&mut self) -> i32 {
        let (error, summary) = match self.host_status() {
            Some(status) => {
                let gate = GateStatus::read(&status);
                let actions = self.actions_for(&status, &gate);
                let error = if actions.is_empty() {
                    "none".to_string()
                } else {
                    actions.join(" | ")
                };
                (error, brief_status(&status, &gate))
            }
            None => (
                format!("{APP_NAME} is not running."),
                "running=false".to_string(),
            ),
        };
        let brief = crate::troubleshoot::compose_brief(
            &format!("Status of this computer (`{CLI_NAME} status`)"),
            &error,
            &summary,
            crate::troubleshoot::locale_language(),
            &crate::troubleshoot::os_summary(),
            &crate::troubleshoot::host_version(),
        );
        self.say(&brief);
        0
    }

    /// `open <peer>`: opens another computer's viewer in the browser.
    #[cfg(target_os = "linux")]
    fn open_command(&mut self, args: &[String]) -> i32 {
        let usage = format!("Usage: {CLI_NAME} open <peer>");
        let query = match args {
            [flag] if matches!(flag.as_str(), "--help" | "-h") => {
                self.say(&usage);
                return 0;
            }
            [name] if !name.starts_with('-') && !name.trim().is_empty() => name.clone(),
            _ => return self.fail(&usage),
        };
        let peers = match (self.peers)() {
            Ok(peers) => peers,
            Err(e) => return self.fail(&e),
        };
        let peer = match find_peer(&query, &peers) {
            Ok(peer) => peer.clone(),
            Err(e) => return self.fail(&e),
        };
        let Some(url) = peer.url.clone() else {
            return self.fail(&format!("{} has no address on your tailnet.", peer.name));
        };
        if !peer.online {
            return self.fail(&format!(
                "{} is offline. `{CLI_NAME} wake {}` may wake it.",
                peer.name, peer.name
            ));
        }
        match (self.opener)(&url) {
            Ok(()) => {
                self.say(&format!("Opening {}: {url}", peer.name));
                0
            }
            Err(e) => self.fail(&e),
        }
    }

    /// `autostart on|off`: the host starts when this user signs in (the user's `Run` key on
    /// Windows, the systemd user service on Linux; no administrator rights), or not.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    fn autostart_command(&mut self, args: &[String]) -> i32 {
        let enable = match args.first().map(String::as_str) {
            Some("on") => true,
            Some("off") => false,
            _ => {
                let state = if crate::system::starts_at_login() {
                    "on"
                } else {
                    "off"
                };
                self.say(&format!(
                    "Start at sign-in is {state}. Usage: {CLI_NAME} autostart on|off"
                ));
                return 2;
            }
        };
        #[cfg(target_os = "windows")]
        let changed = polter_win_system::run::set_starts_at_logon(enable);
        #[cfg(target_os = "linux")]
        let changed = crate::system::set_starts_at_login(enable);
        match changed {
            Ok(()) if enable => {
                self.say(&format!("{APP_NAME} now starts when you sign in."));
                0
            }
            Ok(()) => {
                self.say(&format!("{APP_NAME} no longer starts when you sign in."));
                0
            }
            Err(e) => self.fail(&format!("Could not change start at sign-in: {e}")),
        }
    }

    fn self_update(&mut self, _args: &[String]) -> i32 {
        const CHECK_FAILED: &str = "Checking for updates failed.";
        let stopped = Self::stopped_message();
        let checked = match self
            .call("POST", "/api/update/check", None, UPDATE_WAIT)
            .object()
        {
            Ok(checked) => checked,
            Err(failure) => return self.fail(&failure.text(&stopped, CHECK_FAILED)),
        };
        if checked.bool("ok") == Some(false) {
            let reason = checked
                .text("error")
                .unwrap_or_else(|| CHECK_FAILED.to_string());
            return self.fail(&reason);
        }
        let update = checked.object("update").cloned().unwrap_or_default();
        let current = update.str("current").unwrap_or("");
        let newer = update.str("available").unwrap_or("");
        let idle = update.str("state").unwrap_or("idle") == "idle";
        if newer.is_empty() || newer == current || idle {
            if current.is_empty() {
                self.say("Up to date.");
            } else {
                self.say(&format!("Up to date ({current})."));
            }
            return 0;
        }
        match self
            .call("POST", "/api/update/install", None, UPDATE_WAIT)
            .accepted()
        {
            Ok(_) => {
                self.say(&format!("Updating {current} -> {newer}..."));
                0
            }
            Err(failure) => self.fail(&failure.text(&stopped, "The update did not start.")),
        }
    }

    fn display_command(&mut self, args: &[String]) -> i32 {
        match args.first().map(String::as_str) {
            Some("add") => self.add_display(args),
            Some("remove") => self.remove_display(),
            Some(other) => self.fail(&format!("Unknown display subcommand: {other}")),
            None => self.fail(&format!(
                "Usage: {CLI_NAME} display add --width W --height H [--hidpi] | remove"
            )),
        }
    }

    fn add_display(&mut self, args: &[String]) -> i32 {
        const FAILED: &str = "The virtual display was not created.";
        let width = flag_number("--width", args).unwrap_or(1920);
        let height = flag_number("--height", args).unwrap_or(1080);
        let wanted = polter_json::object! {
            "width" => width,
            "height" => height,
            "hiDPI" => args.iter().any(|a| a == "--hidpi"),
        };
        let created = match self
            .call("POST", "/api/displays", Some(&wanted), SHORT_WAIT)
            .object()
        {
            Ok(created) => created,
            Err(failure) => return self.fail(&failure.text(FAILED, FAILED)),
        };
        let w = created.whole("width").unwrap_or(width);
        let h = created.whole("height").unwrap_or(height);
        let pw = created.whole("pixelWidth").unwrap_or(w);
        let ph = created.whole("pixelHeight").unwrap_or(h);
        self.say(&format!("Display:  {w}x{h} ({pw}x{ph} px)"));
        0
    }

    fn remove_display(&mut self) -> i32 {
        const FAILED: &str = "The virtual display was not removed.";
        let virtual_id = self.host_status().and_then(|status| {
            status
                .rows("displays")
                .iter()
                .find(|display| display.flag("isVirtual"))
                .and_then(|display| display.str("id").map(str::to_string))
        });
        let Some(id) = virtual_id else {
            return self.fail("There is no virtual display right now.");
        };
        match self
            .call("DELETE", &format!("/api/displays/{id}"), None, SHORT_WAIT)
            .accepted()
        {
            Ok(_) => {
                self.say("Display:  virtual display removed");
                0
            }
            Err(failure) => self.fail(&failure.text(FAILED, FAILED)),
        }
    }

    fn gate_command(&mut self, args: &[String]) -> i32 {
        let Some(action) = args.first() else {
            return self.fail(&format!(
                "Usage: {CLI_NAME} direct on [--port N] | off | rotate-token"
            ));
        };
        let mut change = Object::new();
        match action.as_str() {
            "on" => {
                change.insert("enabled", true);
                if let Some(port) = flag_number("--port", args) {
                    change.insert("port", port);
                }
            }
            "off" => {
                change.insert("enabled", false);
            }
            "rotate-token" => {
                change.insert("rotateToken", true);
            }
            other => return self.fail(&format!("Unknown direct subcommand: {other}")),
        }
        let applied = match self
            .call("POST", "/api/direct", Some(&change), GATE_WAIT)
            .object()
        {
            Ok(applied) => applied,
            Err(CallFailure::Stopped) => return self.gate_while_stopped(&change),
            Err(failure) => {
                return self.fail(&failure.text("", "Direct Network settings were not saved."))
            }
        };
        let enabled = applied.flag("enabled");
        let port = applied
            .whole("port")
            .unwrap_or(i64::from(LanAccess::STANDARD_PORT));
        self.say(&format!(
            "Direct:   {} (port {port})",
            if enabled { "on" } else { "off" }
        ));
        if let Some(links) = applied
            .string_array("urls")
            .filter(|links| enabled && !links.is_empty())
        {
            Self::list(&mut *self.out, "URLs:", &links);
        }
        0
    }

    /// The host is not running: persist the change for the next launch.
    fn gate_while_stopped(&mut self, change: &Object) -> i32 {
        let mut settings = polter_net::settings::read_direct(&self.settings_path);
        if let Some(enabled) = change.bool("enabled") {
            settings.enabled = enabled;
        }
        if let Some(port) = change.int("port") {
            let reserved = [tailnet::LOOPBACK_PORT, tailnet::TAILNET_PORT].map(i64::from);
            match u16::try_from(port) {
                Ok(valid) if valid >= 1024 && !reserved.contains(&port) => settings.port = valid,
                _ => {
                    return self.fail(
                        "Choose a direct port from 1024 to 65535, other than 7443 and 17581.",
                    )
                }
            }
        }
        if change.flag("rotateToken") || (settings.enabled && settings.token.is_empty()) {
            settings.token = match LanAccess::fresh_token() {
                Ok(token) => token,
                Err(e) => {
                    return self.fail(&format!(
                        "No access token could be made: {}",
                        crate::main_thread::io_text(&e)
                    ))
                }
            };
        }
        if let Err(e) = polter_net::settings::write_direct(&settings, &self.settings_path) {
            return self.fail(&crate::main_thread::io_text(&e));
        }
        self.say(&format!(
            "Direct:   {} (port {}; starts on next `{CLI_NAME} start`)",
            if settings.enabled { "on" } else { "off" },
            settings.port
        ));
        let links: Vec<String> = direct::interfaces()
            .iter()
            .map(|nic| direct::invite_url(&nic.address, settings.port, &settings.token))
            .collect();
        if settings.enabled && !links.is_empty() {
            Self::list(&mut *self.out, "URLs:", &links);
        }
        0
    }

    fn wake_command(&mut self, args: &[String]) -> i32 {
        let usage = format!("Usage: {CLI_NAME} wake <peer|mac> [--broadcast <ip>]");
        let request = match WakeRequest::parse(args) {
            Ok(request) => request,
            Err(WakeStop::Usage) => {
                self.say(&usage);
                return 0;
            }
            Err(WakeStop::Invalid(message)) => return self.fail(&message),
        };
        let Some(target) = request.target.filter(|t| !t.is_empty()) else {
            return self.fail(&usage);
        };
        let broadcast = request.broadcast.as_deref();
        if let Some(address) = broadcast.filter(|b| !wol::usable_broadcast(b)) {
            return self.fail(&format!("Invalid broadcast IPv4 address: {address}"));
        }
        let cached = wol::cached_record(&target, &self.settings_path);
        let nics = wol::segments_for(&target, cached.as_ref());
        let this_mac = crate::system::computer_name().unwrap_or_else(|| THIS_HOST.to_string());
        if nics.is_empty() {
            // Nothing cached under that name: the target may be a bare MAC address.
            let Some(mac) = wol::canonical_mac(&target) else {
                return self.fail(&format!(
                    "No cached MAC address found for '{target}'. Run `{CLI_NAME} status` while the peer is online first, or pass a MAC address (XX:XX:XX:XX:XX:XX)."
                ));
            };
            return match wol::send_wake_frame(&mac, broadcast, None) {
                Ok(()) => {
                    self.say(&format!("Wake packet sent via {this_mac} ({mac})."));
                    0
                }
                Err(e) => self.fail(e.message()),
            };
        }
        let my_lans = wol::lan_segments();
        let on_my_subnet = nics
            .iter()
            .any(|nic| wol::in_subnet(&my_lans, Some(&nic.subnet), Some(&nic.ip)));
        // A target on another subnet needs an online peer there to relay the packet.
        let relays = if on_my_subnet {
            Vec::new()
        } else {
            desktops::discover(&HashMap::new(), None, &self.settings_path, None).unwrap_or_default()
        };
        let mut context = WakeContext::new(&relays, &this_mac);
        context.own_segments = Some(&my_lans);
        match wol::wake_segments(&nics, broadcast, &context) {
            Ok(sent) => {
                self.say(&format!(
                    "Wake packet sent via {} ({}).",
                    sent.via, sent.mac
                ));
                0
            }
            Err(e) => self.fail(e.message()),
        }
    }

    /// Prints the status report; returns 0.
    pub fn print_report(&mut self, status: &Object, include_peers: bool) -> i32 {
        self.report(status, include_peers, false)
    }

    /// What the user still has to do, as the status report lists it.
    fn actions_for(&self, status: &Object, gate: &GateStatus) -> Vec<String> {
        let no_display = status
            .rows("displays")
            .is_empty()
            .then(|| self.no_display_advice(status));
        pending_actions(status, gate, no_display)
    }

    /// Prints the status report, with a QR code of the URL when `qr` is set; returns 0.
    fn report(&mut self, status: &Object, include_peers: bool, qr: bool) -> i32 {
        let gate = GateStatus::read(status);
        let displays = status.rows("displays");
        let sessions = status.rows("sessions");
        let actions = self.actions_for(status, &gate);
        let hints: Vec<String> = relay_hint(&sessions).into_iter().collect();

        self.say(&format!(
            "Device:   {}",
            status.str("name").unwrap_or("Mac")
        ));
        if let Some(line) = version_line(status) {
            self.say(&line);
        }
        let codecs = status.string_array("codecs").unwrap_or_default().join(",");
        self.say(&format!(
            "Host:     {} ({}), codecs={}",
            host_os(),
            crate::system::arch(),
            if codecs.is_empty() { "none" } else { &codecs }
        ));
        if let Some(desktop) = status.str("desktop") {
            self.say(&format!("Desktop:  {desktop}"));
        }
        self.say(&format!(
            "Status:   {}",
            if actions.is_empty() {
                "Ready"
            } else {
                "Needs attention"
            }
        ));
        self.say(&format!(
            "URL:      {}",
            status.str("url").unwrap_or("(unavailable)")
        ));
        #[cfg(target_os = "linux")]
        if let Some(url) = status.str("url").filter(|url| qr && !url.is_empty()) {
            self.print_qr(url);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = qr;
        if gate.enabled {
            let header = format!("Direct:   on (port {})", gate.port);
            Self::list(&mut *self.out, &header, &gate.links);
        } else {
            self.say("Direct:   off");
        }
        if displays.is_empty() {
            self.say("Displays: (none)");
        } else {
            let lines: Vec<String> = displays.iter().map(display_summary).collect();
            Self::list(&mut *self.out, "Displays:", &lines);
        }
        let connections = status.whole("connections").unwrap_or(0);
        if !sessions.is_empty() {
            let lines: Vec<String> = sessions.iter().map(session_summary).collect();
            Self::list(&mut *self.out, "Sessions:", &lines);
        } else if connections > 0 {
            self.say(&format!("Sessions: {connections}"));
        } else {
            self.say("Sessions: (none)");
        }
        if let Some(last) = status.text("lastSessionError") {
            self.say(&format!("LastError: {last}"));
        }
        if let Some(problem) = status.text("displayError") {
            self.say(&format!("DisplayErr: {problem}"));
        }
        if include_peers {
            self.print_roster(false);
        }
        for (header, items) in [("\nNeeds attention:", &actions), ("\nHints:", &hints)] {
            if !items.is_empty() {
                Self::list(&mut *self.out, header, items);
            }
        }
        if !(actions.is_empty() && hints.is_empty()) {
            if let Some(url) = crate::troubleshoot::GUIDE_URL {
                self.say(&format!("\nHelp:     {url}"));
            }
        }
        0
    }
}

/// The status part of the brief: what the host reports, one `key=value` after another.
#[cfg(target_os = "linux")]
fn brief_status(status: &Object, gate: &GateStatus) -> String {
    let mut parts: Vec<String> = Vec::new();
    for key in ["platform", "desktop"] {
        parts.extend(status.text(key).map(|value| format!("{key}={value}")));
    }
    parts.push(format!(
        "tailscale={}",
        status.text("url").unwrap_or_else(|| "none".to_string())
    ));
    parts.push(if gate.enabled {
        format!(
            "direct=on(port {}, {})",
            gate.port,
            if gate.usable {
                "listening"
            } else {
                "not usable"
            }
        )
    } else {
        "direct=off".to_string()
    });
    parts.push(format!("displays={}", status.rows("displays").len()));
    parts.push(format!(
        "virtualDisplays={}",
        status.flag("virtualDisplays")
    ));
    parts.push(format!(
        "connections={}",
        status.whole("connections").unwrap_or(0)
    ));
    parts.push(format!(
        "screenRecording={}, accessibility={}",
        status.flag("screenRecording"),
        status.flag("accessibility")
    ));
    if let Some(state) = status.object("screenSharing").and_then(|s| s.text("state")) {
        parts.push(format!("screenSharing={state}"));
    }
    parts.extend(
        version_line(status)
            .map(|line| line.trim_start_matches("Version:").trim().to_string())
            .map(|v| format!("version={v}")),
    );
    for key in [
        "networkError",
        "displayError",
        "videoProblem",
        "soundProblem",
        "inputProblem",
        "clipboardProblem",
        "lastSessionError",
    ] {
        parts.extend(status.text(key).map(|value| format!("{key}={value}")));
    }
    parts.join(", ")
}

/// Name of this computer in messages when it has none.
#[cfg(target_os = "macos")]
const THIS_HOST: &str = "this Mac";
#[cfg(not(target_os = "macos"))]
const THIS_HOST: &str = "this computer";

/// The system and its version for the `Host:` line.
pub fn host_os() -> String {
    #[cfg(target_os = "macos")]
    return format!("macOS {}", crate::system::os_version_string());
    #[cfg(not(target_os = "macos"))]
    return crate::system::os_version_string();
}

/// The integer argument following the first `flag`.
fn flag_number(flag: &str, args: &[String]) -> Option<i64> {
    let at = args.iter().position(|a| a == flag)?;
    parse_decimal_int(args.get(at + 1)?)
}

/// Parses a decimal integer: an optional sign and ASCII digits only.
pub fn parse_decimal_int(raw: &str) -> Option<i64> {
    let digits = raw.strip_prefix(['+', '-']).unwrap_or(raw);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<i64>().ok()
}

/// Brings an already running copy to the front (`open -a <app>`) and exits with its status;
/// returns when no other copy runs.
#[cfg(target_os = "macos")]
pub fn raise_running_copy() {
    if crate::system::other_running_copies().is_empty() {
        return;
    }
    let code = open_bundle(&["-a"], &[])
        .ok()
        .and_then(|status| status.code())
        .unwrap_or(1);
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Clone, Default)]
    struct Buffer(Rc<RefCell<Vec<u8>>>);

    impl Write for Buffer {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Buffer {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.borrow()).into_owned()
        }
    }

    type Calls = Rc<RefCell<Vec<(String, String, Option<String>)>>>;

    fn cli(responses: Vec<LocalResult>, settings: PathBuf) -> (Cli, Buffer, Buffer, Calls) {
        let out = Buffer::default();
        let err = Buffer::default();
        let calls: Calls = Rc::default();
        let queue = Rc::new(RefCell::new(responses));
        let recorded = calls.clone();
        let api: LocalApi = Box::new(move |method, path, body, _| {
            recorded.borrow_mut().push((
                method.to_string(),
                path.to_string(),
                body.map(|b| polter_json::to_string(&Value::Object(b.clone())).unwrap_or_default()),
            ));
            let mut q = queue.borrow_mut();
            if q.is_empty() {
                LocalResult::NotRunning
            } else {
                q.remove(0)
            }
        });
        (
            Cli {
                api,
                roster: Box::new(|| {
                    (vec!["Studio (macOS, online, direct 4ms): https://studio.example.ts.net:7443".into()], None)
                }),
                settings_path: settings,
                out: Box::new(out.clone()),
                err: Box::new(err.clone()),
                tty: false,
                virtual_here: Box::new(|| true),
                no_display_cause: Box::new(|| "the X server has no monitor.".to_string()),
                peers: Box::new(|| Ok(Vec::new())),
                opener: Box::new(|_| Ok(())),
            },
            out,
            err,
            calls,
        )
    }

    fn args(list: &[&str]) -> Vec<String> {
        std::iter::once(CLI_NAME)
            .chain(list.iter().copied())
            .map(str::to_string)
            .collect()
    }

    fn temp_settings(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("polter-cli-{tag}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("settings.json");
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn should_handle_accepts_only_commands() {
        assert!(!is_command(&args(&[])));
        assert!(is_command(&args(&["status"])));
        assert!(is_command(&args(&["-h"])));
        assert!(!is_command(&args(&["--daemon"])));
        assert!(!is_command(&args(&["--headless"])));
        assert!(!is_command(&args(&["-psn_0_1234"])));
        assert!(!is_command(&args(&["bogus"])));
        assert_eq!(
            is_command(&args(&["autostart"])),
            cfg!(any(target_os = "linux", target_os = "windows"))
        );
        assert_eq!(is_command(&args(&["open"])), cfg!(target_os = "linux"));
    }

    #[test]
    fn help_keeps_the_description_column() {
        let text = help_text_for(true);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "Polter - Remote desktop over Tailscale");
        #[cfg(target_os = "macos")]
        assert_eq!(
            lines[3],
            "  polter                             Open the Polter desktop window"
        );
        #[cfg(target_os = "linux")]
        assert_eq!(
            lines[3],
            "  polter                             Run the Polter host in the foreground"
        );
        assert_eq!(
            lines[4],
            "  polter start [--headless]          Launch host in background and wait until ready"
        );
        assert_eq!(
            lines[9],
            "  polter display add --width W --height H [--hidpi]"
        );
        assert_eq!(
            lines[10],
            "                                     Create a virtual display"
        );
        assert_eq!(
            *lines.last().unwrap(),
            "  polter --help                      Show this help message"
        );
        #[cfg(target_os = "linux")]
        assert!(lines.contains(
            &"  polter autostart on|off            Start the Polter host when you sign in, or not"
        ));
        for line in &lines[3..] {
            if line.len() > 37 && !line.contains("display add") {
                assert_eq!(&line[36..37], " ");
                assert_ne!(&line[37..38], " ");
            }
        }
        #[cfg(target_os = "linux")]
        for row in [
            "  polter status [--brief]            Show host status, URL, displays, and online peers",
            "  polter url [--qr]                  Print this device's HTTPS remote desktop URL",
            "  polter open <peer>                 Open another computer's remote desktop in the browser",
        ] {
            assert!(lines.contains(&row), "{row}");
        }
        #[cfg(not(target_os = "linux"))]
        {
            assert_eq!(help_text_for(false), text);
            assert!(!text.contains("polter open"));
            assert!(lines.contains(
                &"  polter status                      Show host status, URL, displays, and online peers"
            ));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn help_without_virtual_displays_says_where_they_exist() {
        let text = help_text_for(false);
        assert!(!text.contains("display add --width"));
        assert!(!text.contains("display remove "));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[9],
            "  polter display add|remove          Not offered here: needs X11 (spare output or VNC), Sway, GNOME"
        );
        assert_eq!(lines.len(), help_text_for(true).lines().count() - 2);
    }

    #[test]
    fn unknown_command_prints_help_and_exits_2() {
        let (mut c, out, _, calls) = cli(vec![], temp_settings("unknown"));
        assert_eq!(c.run(&args(&["bogus"])), 2);
        assert_eq!(out.text(), format!("{}\n", help_text_for(true)));
        // On Linux the help asks the running host whether it offers virtual displays.
        let asked: Vec<String> = calls.borrow().iter().map(|c| c.1.clone()).collect();
        if cfg!(target_os = "linux") {
            assert_eq!(asked, ["/api/status"]);
        } else {
            assert!(asked.is_empty());
        }
        let (mut c, out, _, _) = cli(
            vec![LocalResult::Response(
                200,
                br#"{"virtualDisplays":false}"#.to_vec(),
            )],
            temp_settings("unknown2"),
        );
        c.run(&args(&["help"]));
        assert_eq!(
            out.text(),
            format!("{}\n", help_text_for(!cfg!(target_os = "linux")))
        );
    }

    #[test]
    fn url_command() {
        let (mut c, _, err, _) = cli(vec![], temp_settings("url1"));
        assert_eq!(c.run(&args(&["url"])), 1);
        assert_eq!(
            err.text(),
            "Error: Polter is not running. Run `polter start` first.\n"
        );
        let (mut c, out, _, _) = cli(
            vec![LocalResult::Response(
                200,
                br#"{"url":"https://mac.example.ts.net:7443"}"#.to_vec(),
            )],
            temp_settings("url2"),
        );
        assert_eq!(c.run(&args(&["url"])), 0);
        assert_eq!(out.text(), "https://mac.example.ts.net:7443\n");
        let (mut c, _, err, _) = cli(
            vec![LocalResult::Response(200, br#"{"url":null}"#.to_vec())],
            temp_settings("url3"),
        );
        assert_eq!(c.run(&args(&["url"])), 1);
        assert_eq!(
            err.text(),
            "Error: The Tailscale HTTPS address is not ready yet.\n"
        );
    }

    #[test]
    fn status_not_running_goes_to_stderr() {
        let (mut c, out, err, _) = cli(vec![], temp_settings("status"));
        assert_eq!(c.run(&args(&["status"])), 1);
        assert_eq!(out.text(), "");
        assert_eq!(
            err.text(),
            "Status:   Not running\nPeers:\n  - Studio (macOS, online, direct 4ms): https://studio.example.ts.net:7443\n\nNeeds attention:\n  - Polter is not running. Run `polter start`.\n"
        );
    }

    #[test]
    fn emit_status_ready_and_action_required() {
        let status = polter_json::parse_object(
            br#"{"name":"Mac Studio","url":"https://mac.example.ts.net:7443","networkError":null,
            "screenRecording":true,"accessibility":true,"connections":1,
            "sessions":[{"id":"s1","width":1920,"height":1080,"fps":60,"encoder":"H265","networkPath":"relay:tok","connectionState":"connected","iceState":"checking","framesEncoded":12.6}],
            "displays":[{"id":"1","name":"Studio Display","width":2560,"height":1440,"pixelWidth":5120,"pixelHeight":2880,"refreshRate":59.94,"primary":true,"isVirtual":false}],
            "codecs":["H265","H264"],"update":{"current":"2.0.0","state":"idle"},
            "direct":{"enabled":true,"listening":true,"port":7444,"addresses":[],"urls":["http://192.168.1.2:7444/?token=abc"]},
            "lastSessionError":"  boom  "}"#,
        )
        .unwrap();
        let (mut c, out, _, _) = cli(vec![], temp_settings("emit"));
        assert_eq!(c.print_report(&status, false), 0);
        let host = format!(
            "Host:     {} ({}), codecs=H265,H264\n",
            host_os(),
            crate::system::arch()
        );
        let expected = String::new()
            + "Device:   Mac Studio\n"
            + "Version:  2.0.0\n"
            + &host
            + "Status:   Ready\n"
            + "URL:      https://mac.example.ts.net:7443\n"
            + "Direct:   on (port 7444)\n"
            + "  - http://192.168.1.2:7444/?token=abc\n"
            + "Displays:\n"
            + "  - Studio Display (2560x1440, 5120x2880 px, 60Hz, primary)\n"
            + "Sessions:\n"
            + "  - 1920x1080, 60fps, H265, relay:tok, connected, ice=checking, frames=13\n"
            + "LastError: boom\n"
            + "\nHints:\n"
            + "  - Active session is relayed via DERP (tok). Run `tailscale netcheck` and check proxy bypass (Tailscale app, 100.64.0.0/10, fd7a:115c:a1e0::/48), IPv6, or router UPnP/NAT-PMP.\n";
        assert_eq!(out.text(), expected);

        let bare = polter_json::parse_object(
            br#"{"update":{"current":"2.0.0","available":"2.1.0","state":"available"},"connections":2,"direct":{"enabled":false,"error":"bind failed"}}"#,
        )
        .unwrap();
        let (mut c, out, _, _) = cli(vec![], temp_settings("emit2"));
        c.print_report(&bare, true);
        let text = out.text();
        assert!(text.starts_with(
            "Device:   Mac\nVersion:  2.0.0 (2.1.0 available; run `polter update`)\n"
        ));
        assert!(text.contains("Status:   Needs attention\nURL:      (unavailable)\nDirect:   off\nDisplays: (none)\nSessions: 2\nPeers:\n"));
        #[cfg(not(target_os = "linux"))]
        assert!(text.ends_with(
            "\nNeeds attention:\n  - Enable Screen Recording for Polter in System Settings -> Privacy & Security -> Screen Recording.\n  - Enable Accessibility for Polter in System Settings -> Privacy & Security -> Accessibility.\n  - bind failed\n  - No display detected. Run `polter display add --width 1920 --height 1080 --hidpi` to create a virtual display.\n"
        ));
        #[cfg(target_os = "linux")]
        assert!(text.ends_with(
            "\nNeeds attention:\n  - The screen cannot be shared or controlled: this desktop is not supported\n  - bind failed\n  - No display detected. Run `polter display add --width 1920 --height 1080 --hidpi` to create a virtual display.\n"
        ));
    }

    /// The `Needs attention:` lines `status` prints for `json`.
    #[cfg(target_os = "linux")]
    fn attention(json: &str) -> Vec<String> {
        let (mut c, out, _, _) = cli(
            vec![LocalResult::Response(200, json.as_bytes().to_vec())],
            temp_settings("attention"),
        );
        c.run(&args(&["status"]));
        let text = out.text();
        let tail = text.split("Needs attention:\n").nth(1).unwrap_or("");
        tail.lines()
            .filter_map(|line| line.strip_prefix("  - "))
            .map(str::to_string)
            .collect()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn no_display_advice_follows_what_the_desktop_offers() {
        let ready = r#""url":"https://desk.example.ts.net:7443","screenRecording":true,"accessibility":true"#;
        assert_eq!(
            attention(&format!(r#"{{{ready},"virtualDisplays":true}}"#)),
            ["No display detected. Run `polter display add --width 1920 --height 1080 --hidpi` to create a virtual display."]
        );
        assert_eq!(
            attention(&format!(r#"{{{ready},"virtualDisplays":false}}"#)),
            ["Displays: none (the X server has no monitor). This desktop offers no virtual displays (they need X11 with a spare output or VNC, Sway, or GNOME): connect or turn on a monitor."]
        );
        assert!(attention(&format!(
            r#"{{{ready},"virtualDisplays":false,"displays":[{{"id":"1"}}]}}"#
        ))
        .is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn screen_sharing_waits_for_someone_at_the_computer() {
        let base = r#""url":"https://desk.example.ts.net:7443","displays":[{"id":"1"}],"screenRecording":false,"accessibility":false"#;
        assert_eq!(
            attention(&format!(r#"{{{base},"screenSharing":{{"state":"idle"}}}}"#)),
            ["Screen sharing is not approved yet: someone at this computer must accept the screen sharing request (choose the screens and allow remote control) when the first viewer connects."]
        );
        assert_eq!(
            attention(&format!(r#"{{{base},"screenSharing":{{"state":"waiting","seconds":4}}}}"#)),
            ["Screen sharing is waiting for approval: someone at this computer must accept the screen sharing request (choose the screens and allow remote control) shown on its screen now."]
        );
        assert_eq!(
            attention(&format!(
                r#"{{{base},"screenSharing":{{"state":"failed","message":"the request was refused"}}}}"#
            )),
            ["Screen sharing was not approved (the request was refused): someone at this computer must accept the screen sharing request (choose the screens and allow remote control); the next connection asks again."]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn url_draws_a_qr_code_in_a_terminal_or_when_asked() {
        let answer = || {
            vec![LocalResult::Response(
                200,
                br#"{"url":"https://desk.example.ts.net:7443"}"#.to_vec(),
            )]
        };
        let qr = crate::linux::qr_lines("https://desk.example.ts.net:7443").unwrap();
        let (mut c, out, _, _) = cli(answer(), temp_settings("qr1"));
        assert_eq!(c.run(&args(&["url"])), 0);
        assert_eq!(out.text(), "https://desk.example.ts.net:7443\n");
        let (mut c, out, _, _) = cli(answer(), temp_settings("qr2"));
        assert_eq!(c.run(&args(&["url", "--qr"])), 0);
        let lines: Vec<String> = out.text().lines().map(str::to_string).collect();
        assert_eq!(lines[0], "https://desk.example.ts.net:7443");
        assert_eq!(
            lines[1..],
            qr.iter().map(|l| format!("  {l}")).collect::<Vec<_>>()[..]
        );
        let (mut c, out, _, _) = cli(answer(), temp_settings("qr3"));
        c.tty = true;
        assert_eq!(c.run(&args(&["url"])), 0);
        assert_eq!(out.text().lines().count(), qr.len() + 1);
        // `status` in a terminal: the code follows the URL line; piped, none.
        let (mut c, out, _, _) = cli(answer(), temp_settings("qr4"));
        c.tty = true;
        c.run(&args(&["status"]));
        let text = out.text();
        let at = text
            .find("URL:      https://desk.example.ts.net:7443\n")
            .unwrap();
        assert!(text[at..].contains(&qr[1]));
        let (mut c, out, _, _) = cli(answer(), temp_settings("qr5"));
        c.run(&args(&["status"]));
        assert!(!out.text().contains('\u{1b}'));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn status_brief_is_the_troubleshooting_prompt() {
        let (mut c, out, err, _) = cli(
            vec![LocalResult::Response(
                200,
                br#"{"platform":"linux","desktop":"X11","url":null,"networkError":"Tailscale is not running.","virtualDisplays":false,"screenRecording":true,"accessibility":true,"connections":0,"direct":{"enabled":true,"listening":true,"port":7444,"urls":["http://10.0.0.2:7444/?token=secret1"]},"soundProblem":"PulseAudio is not running."}"#.to_vec(),
            )],
            temp_settings("brief"),
        );
        assert_eq!(c.run(&args(&["status", "--brief"])), 0);
        assert_eq!(err.text(), "");
        let text = out.text();
        assert!(
            text.starts_with("Troubleshoot this issue:\nPlatform: ")
                || text.starts_with("排查以下问题：")
        );
        assert!(text.contains("polter status"));
        assert!(text.contains("Displays: none (the X server has no monitor)"));
        assert!(text.contains("desktop=X11, tailscale=none, direct=on(port 7444, listening), displays=0, virtualDisplays=false"));
        assert!(text.contains("soundProblem=PulseAudio is not running."));
        assert!(!text.contains("secret1"));
        let (mut c, out, _, _) = cli(vec![], temp_settings("brief2"));
        assert_eq!(c.run(&args(&["status", "--brief"])), 0);
        assert!(out.text().contains("Polter is not running."));
        assert!(out.text().contains("running=false"));
    }

    fn peer(name: &str, dns: &str, online: bool) -> PeerLink {
        PeerLink {
            id: format!("id-{name}"),
            name: name.to_string(),
            dns: dns.to_string(),
            url: Some(format!("https://{}:7443", dns.trim_end_matches('.'))),
            online,
        }
    }

    #[test]
    fn peers_are_found_as_wake_finds_them() {
        let peers = [
            peer("Studio", "studio.example.ts.net.", true),
            peer("Studio Mini", "mini.example.ts.net.", false),
            peer("laptop", "laptop-7.example.ts.net.", true),
        ];
        let name = |q: &str| find_peer(q, &peers).map(|p| p.name.clone());
        assert_eq!(name("studio").as_deref(), Ok("Studio"));
        assert_eq!(name("id-laptop").as_deref(), Ok("laptop"));
        assert_eq!(name("mini.example.ts.net").as_deref(), Ok("Studio Mini"));
        assert_eq!(name("MINI").as_deref(), Ok("Studio Mini"));
        assert_eq!(name("lapt").as_deref(), Ok("laptop"));
        assert_eq!(
            name("stu"),
            Err("'stu' matches Studio, Studio Mini; give the whole name.".to_string())
        );
        assert_eq!(
            name("nas"),
            Err("No computer named 'nas' on your tailnet. `polter status` lists them.".to_string())
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn open_shows_an_online_peer_in_the_browser() {
        let opened: Rc<RefCell<Vec<String>>> = Rc::default();
        let run = |argv: &[&str]| {
            let (mut c, out, err, _) = cli(vec![], temp_settings("open"));
            c.peers = Box::new(|| {
                Ok(vec![
                    peer("Studio", "studio.example.ts.net.", true),
                    peer("nas", "nas.example.ts.net.", false),
                ])
            });
            let log = opened.clone();
            c.opener = Box::new(move |url| {
                log.borrow_mut().push(url.to_string());
                Ok(())
            });
            (c.run(&args(argv)), out.text(), err.text())
        };
        assert_eq!(
            run(&["open", "studio"]),
            (
                0,
                "Opening Studio: https://studio.example.ts.net:7443\n".into(),
                String::new()
            )
        );
        assert_eq!(*opened.borrow(), ["https://studio.example.ts.net:7443"]);
        assert_eq!(
            run(&["open", "nas"]),
            (
                1,
                String::new(),
                "Error: nas is offline. `polter wake nas` may wake it.\n".into()
            )
        );
        assert_eq!(
            run(&["open"]),
            (
                1,
                String::new(),
                "Error: Usage: polter open <peer>\n".into()
            )
        );
        assert_eq!(run(&["open", "--help"]).1, "Usage: polter open <peer>\n");
        assert_eq!(opened.borrow().len(), 1);
        let (mut c, _, err, _) = cli(vec![], temp_settings("open2"));
        c.peers = Box::new(|| Err("Tailscale is not running.".to_string()));
        assert_eq!(c.run(&args(&["open", "studio"])), 1);
        assert_eq!(err.text(), "Error: Tailscale is not running.\n");
    }

    #[test]
    fn line_formatters() {
        let d = polter_json::parse_object(br#"{"id":"abc","width":1920,"height":1080,"pixelWidth":1920,"pixelHeight":1080,"isVirtual":true,"hdr":true,"gpu":" M2 "}"#).unwrap();
        assert_eq!(display_summary(&d), "abc (1920x1080, virtual, HDR, M2)");
        assert_eq!(display_summary(&Object::new()), "Display");
        let s = polter_json::parse_object(br#"{"id":"x","direct":true,"iceState":"connected"}"#)
            .unwrap();
        assert_eq!(session_summary(&s), "direct");
        let s = polter_json::parse_object(br#"{"id":"x"}"#).unwrap();
        assert_eq!(session_summary(&s), "x");
        assert_eq!(session_summary(&Object::new()), "active");
    }

    #[test]
    fn update_command_reports_up_to_date() {
        let (mut c, out, _, calls) = cli(
            vec![LocalResult::Response(
                200,
                br#"{"ok":true,"update":{"current":"2.0.0","state":"idle"}}"#.to_vec(),
            )],
            temp_settings("update"),
        );
        assert_eq!(c.run(&args(&["update"])), 0);
        assert_eq!(out.text(), "Up to date (2.0.0).\n");
        assert_eq!(calls.borrow()[0].1, "/api/update/check");
        let (mut c, _, err, _) = cli(vec![], temp_settings("update2"));
        assert_eq!(c.run(&args(&["update"])), 1);
        assert_eq!(
            err.text(),
            "Error: Polter is not running. Run `polter start` first.\n"
        );
    }

    #[test]
    fn display_commands() {
        let (mut c, _, err, _) = cli(vec![], temp_settings("disp0"));
        assert_eq!(c.run(&args(&["display"])), 1);
        assert_eq!(
            err.text(),
            "Error: Usage: polter display add --width W --height H [--hidpi] | remove\n"
        );
        let (mut c, out, _, calls) = cli(
            vec![LocalResult::Response(
                200,
                br#"{"id":"v","width":1280,"height":800,"pixelWidth":2560,"pixelHeight":1600}"#
                    .to_vec(),
            )],
            temp_settings("disp1"),
        );
        assert_eq!(
            c.run(&args(&[
                "display", "add", "--width", "1280", "--height", "800", "--hidpi"
            ])),
            0
        );
        assert_eq!(out.text(), "Display:  1280x800 (2560x1600 px)\n");
        assert_eq!(
            calls.borrow()[0].2.as_deref(),
            Some(r#"{"width":1280,"height":800,"hiDPI":true}"#)
        );
        let (mut c, _, err, _) = cli(
            vec![LocalResult::Response(
                400,
                br#"{"error":"Send width, height and hiDPI."}"#.to_vec(),
            )],
            temp_settings("disp2"),
        );
        assert_eq!(c.run(&args(&["display", "add"])), 1);
        assert_eq!(err.text(), "Error: Send width, height and hiDPI.\n");
        let (mut c, out, _, calls) = cli(
            vec![
                LocalResult::Response(
                    200,
                    br#"{"displays":[{"id":"1"},{"id":"v9","isVirtual":true}]}"#.to_vec(),
                ),
                LocalResult::Response(200, b"{}".to_vec()),
            ],
            temp_settings("disp3"),
        );
        assert_eq!(c.run(&args(&["display", "remove"])), 0);
        assert_eq!(out.text(), "Display:  virtual display removed\n");
        assert_eq!(calls.borrow()[1].0, "DELETE");
        assert_eq!(calls.borrow()[1].1, "/api/displays/v9");
        let (mut c, _, err, _) = cli(vec![], temp_settings("disp4"));
        assert_eq!(c.run(&args(&["display", "remove"])), 1);
        assert_eq!(
            err.text(),
            "Error: There is no virtual display right now.\n"
        );
        let (mut c, _, err, _) = cli(vec![], temp_settings("disp5"));
        assert_eq!(c.run(&args(&["display", "spin"])), 1);
        assert_eq!(err.text(), "Error: Unknown display subcommand: spin\n");
    }

    #[test]
    fn direct_commands_online_and_offline() {
        let (mut c, out, _, calls) = cli(
            vec![LocalResult::Response(
                200,
                br#"{"enabled":true,"listening":true,"port":8000,"addresses":[],"token":"t","urls":["http://10.0.0.2:8000/?token=t"]}"#.to_vec(),
            )],
            temp_settings("direct1"),
        );
        assert_eq!(c.run(&args(&["direct", "on", "--port", "8000"])), 0);
        assert_eq!(
            out.text(),
            "Direct:   on (port 8000)\nURLs:\n  - http://10.0.0.2:8000/?token=t\n"
        );
        assert_eq!(
            calls.borrow()[0].2.as_deref(),
            Some(r#"{"enabled":true,"port":8000}"#)
        );

        let path = temp_settings("direct2");
        let (mut c, _, err, _) = cli(vec![], path.clone());
        assert_eq!(c.run(&args(&["direct", "on", "--port", "7443"])), 1);
        assert_eq!(
            err.text(),
            "Error: Choose a direct port from 1024 to 65535, other than 7443 and 17581.\n"
        );
        let (mut c, out, _, _) = cli(vec![], path.clone());
        assert_eq!(c.run(&args(&["direct", "off"])), 0);
        assert_eq!(
            out.text(),
            "Direct:   off (port 7444; starts on next `polter start`)\n"
        );
        let (mut c, out, _, _) = cli(vec![], path.clone());
        assert_eq!(c.run(&args(&["direct", "on", "--port", "9001"])), 0);
        assert!(out
            .text()
            .starts_with("Direct:   on (port 9001; starts on next `polter start`)\n"));
        let saved = polter_net::settings::read_direct(&path);
        assert!(saved.enabled);
        assert_eq!(saved.port, 9001);
        assert!(!saved.token.is_empty());

        let (mut c, _, err, _) = cli(vec![], path.clone());
        assert_eq!(c.run(&args(&["direct"])), 1);
        assert_eq!(
            err.text(),
            "Error: Usage: polter direct on [--port N] | off | rotate-token\n"
        );
        let (mut c, _, err, _) = cli(vec![], path);
        assert_eq!(c.run(&args(&["direct", "maybe"])), 1);
        assert_eq!(err.text(), "Error: Unknown direct subcommand: maybe\n");
    }

    #[test]
    fn wake_argument_errors() {
        let path = temp_settings("wake");
        let cases: [(&[&str], i32, &str, &str); 7] = [
            (&["wake", "--help"], 0, "Usage: polter wake <peer|mac> [--broadcast <ip>]\n", ""),
            (&["wake"], 1, "", "Error: Usage: polter wake <peer|mac> [--broadcast <ip>]\n"),
            (&["wake", "a", "--broadcast"], 1, "", "Error: --broadcast needs an IPv4 address.\n"),
            (&["wake", "-x"], 1, "", "Error: Unknown flag: -x\n"),
            (&["wake", "a", "b"], 1, "", "Error: Unexpected argument: b\n"),
            (&["wake", "a", "--broadcast", "127.0.0.1"], 1, "", "Error: Invalid broadcast IPv4 address: 127.0.0.1\n"),
            (&["wake", "Nobody"], 1, "", "Error: No cached MAC address found for 'Nobody'. Run `polter status` while the peer is online first, or pass a MAC address (XX:XX:XX:XX:XX:XX).\n"),
        ];
        for (argv, code, stdout, stderr) in cases {
            let (mut c, out, err, calls) = cli(vec![], path.clone());
            assert_eq!(c.run(&args(argv)), code, "{argv:?}");
            assert_eq!(out.text(), stdout, "{argv:?}");
            assert_eq!(err.text(), stderr, "{argv:?}");
            assert!(calls.borrow().is_empty());
        }
    }

    #[test]
    fn roster_lines_show_route_and_url() {
        let node = polter_net::Node {
            id: "n1".into(),
            node_fqdn: "studio.example.ts.net.".into(),
            os: "macOS".into(),
            online: true,
            active: None,
            ips: None,
            endpoint_now: None,
            relay: None,
            seen_at: None,
        };
        let mut peer = polter_net::PeerHost {
            id: "n1".into(),
            name: "Studio".into(),
            available: true,
            probe_ms: Some(4),
            route: Some("direct".into()),
            ..Default::default()
        };
        assert_eq!(
            roster_line(&peer, Some(&node)),
            "Studio (macOS, online, direct 4ms): https://studio.example.ts.net:7443"
        );
        peer.route = None;
        assert_eq!(roster_line(&peer, None), "Studio (online, 4ms)");
        peer.probe_ms = None;
        assert_eq!(roster_line(&peer, None), "Studio (online)");
        peer.available = false;
        peer.probe_ms = Some(9);
        assert_eq!(roster_line(&peer, None), "Studio (offline)");
    }

    #[test]
    fn wake_arguments_stop_at_the_first_problem() {
        let words = |list: &[&str]| list.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        let parsed = WakeRequest::parse(&words(&["mini", "--broadcast", "10.0.0.255"]));
        let Ok(request) = parsed else {
            panic!("valid arguments were rejected");
        };
        assert_eq!(request.target.as_deref(), Some("mini"));
        assert_eq!(request.broadcast.as_deref(), Some("10.0.0.255"));
        assert!(matches!(
            WakeRequest::parse(&words(&["--help", "-x"])),
            Err(WakeStop::Usage)
        ));
        assert!(matches!(
            WakeRequest::parse(&words(&["-x", "--help"])),
            Err(WakeStop::Invalid(message)) if message == "Unknown flag: -x"
        ));
    }

    #[test]
    fn requests_carry_origin_and_length_only_when_writing() {
        let get =
            String::from_utf8(request_bytes("127.0.0.1:9", "GET", "/api/status", None)).unwrap();
        assert_eq!(
            get,
            "GET /api/status HTTP/1.1\r\nHost: 127.0.0.1:9\r\nAccept: */*\r\nConnection: close\r\n\r\n"
        );
        let delete = String::from_utf8(request_bytes("127.0.0.1:9", "DELETE", "/x", None)).unwrap();
        assert!(delete.contains("Origin: http://127.0.0.1:9\r\n"));
        assert!(delete.ends_with("Content-Length: 0\r\n\r\n"));
    }

    #[test]
    fn response_heads_and_chunked_bodies() {
        let head = ResponseHead::parse("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nX: y").unwrap();
        assert_eq!(head.status, 200);
        assert_eq!(head.declared_length(), Some(2));
        assert!(!head.is_chunked());
        assert!(ResponseHead::parse("garbage").is_none());
        assert_eq!(
            join_chunks(b"3;ext=1\r\nabc\r\n0\r\n\r\n"),
            Some(b"abc".to_vec())
        );
        assert_eq!(join_chunks(b"5\r\nabc"), None);
    }

    #[test]
    fn decimal_int_parsing() {
        assert_eq!(parse_decimal_int("+5"), Some(5));
        assert_eq!(parse_decimal_int("-5"), Some(-5));
        assert_eq!(parse_decimal_int(" 5"), None);
        assert_eq!(parse_decimal_int("5x"), None);
        assert_eq!(parse_decimal_int(""), None);
    }

    #[test]
    fn local_request_parses_responses() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap();
            let head = String::from_utf8_lossy(&buf[..n]).into_owned();
            s.write_all(b"HTTP/1.1 409 Conflict\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{\"a\":\r\n2\r\n1}\r\n0\r\n\r\n")
                .unwrap();
            head
        });
        let body = polter_json::object! { "x" => 1 };
        let result = loopback_call(port, "POST", "/api/x", Some(&body), Duration::from_secs(5));
        assert_eq!(result, LocalResult::Response(409, b"{\"a\":1}".to_vec()));
        let head = server.join().unwrap();
        assert!(head.starts_with("POST /api/x HTTP/1.1\r\n"));
        assert!(head.contains(&format!("Origin: http://127.0.0.1:{port}\r\n")));
        assert!(head.ends_with("\r\n\r\n{\"x\":1}"));

        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed = free.local_addr().unwrap().port();
        drop(free);
        assert_eq!(
            loopback_call(closed, "GET", "/api/status", None, Duration::from_secs(2)),
            LocalResult::NotRunning
        );
    }
}
