//! Script- and agent-friendly command line, built into the app binary. Commands talk to the
//! running host over its loopback API (`http://127.0.0.1:17581`).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use polter_brand::{APP_NAME, CLI_NAME};
use polter_json::{Object, Value};
use polter_net::wake_on_lan::{self, WakeContext};
use polter_net::{direct_network, peer_discovery, ts_access, DirectNetworkConfig};

const SUBCOMMANDS: [&str; 11] = [
    "start", "stop", "url", "status", "update", "display", "direct", "wake", "help", "--help", "-h",
];

/// True when the arguments name a CLI command (not `--daemon`, `--headless` or `-psn_…`).
pub fn should_handle(args: &[String]) -> bool {
    let Some(first) = args.get(1) else {
        return false;
    };
    if first == "--daemon" || first == "--headless" || first.starts_with("-psn_") {
        return false;
    }
    SUBCOMMANDS.contains(&first.as_str())
}

/// The help text (without the trailing newline).
pub fn help_text() -> String {
    let open = format!("Open the {APP_NAME} desktop window");
    let stop = format!("Stop the running {APP_NAME} host");
    let rows: [(&str, &str); 13] = [
        ("", &open),
        (
            "start [--headless]",
            "Launch host in background and wait until ready",
        ),
        ("stop", &stop),
        (
            "status",
            "Show host status, URL, displays, and online peers",
        ),
        ("url", "Print this device's HTTPS remote desktop URL"),
        ("update", "Check for updates and install if available"),
        ("display add --width W --height H [--hidpi]", ""),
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
        ("--help", "Show this help message"),
    ];
    // Descriptions start at column 37.
    const COLUMN: usize = 37;
    let mut text = format!("{APP_NAME} - Remote desktop over Tailscale\n\nUsage:\n");
    for (command, description) in rows {
        let head = if command.is_empty() {
            format!("  {CLI_NAME}")
        } else {
            format!("  {CLI_NAME} {command}")
        };
        text.push_str(&head);
        if description.is_empty() {
            text.push('\n');
            text.push_str(&" ".repeat(COLUMN));
            text.push_str("Create a virtual display\n");
            continue;
        }
        text.push_str(&" ".repeat(COLUMN.saturating_sub(head.chars().count()).max(1)));
        text.push_str(description);
        text.push('\n');
    }
    if let Some(url) = crate::troubleshoot::SKILL_URL {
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

/// Performs a loopback API call: method, path, JSON body, timeout.
pub type LocalApi = Box<dyn Fn(&str, &str, Option<&Object>, Duration) -> LocalResult>;
/// Lines describing tailnet peers, or a discovery error.
pub type PeerLines = Box<dyn Fn() -> (Vec<String>, Option<String>)>;

/// What a command needs; replaced in tests.
pub struct Cli {
    /// Loopback API.
    pub api: LocalApi,
    /// Peer lines for `status`.
    pub peer_lines: PeerLines,
    /// Settings file.
    pub settings_path: PathBuf,
    /// Standard output.
    pub out: Box<dyn Write>,
    /// Standard error.
    pub err: Box<dyn Write>,
}

/// Reads one HTTP/1.1 response from a `Connection: close` stream.
fn read_response(stream: &mut TcpStream) -> std::io::Result<(u16, Vec<u8>)> {
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    };
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut body = raw[split + 4..].to_vec();
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or(std::io::ErrorKind::InvalidData)?;
    let headers: HashMap<String, String> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    if headers
        .get("transfer-encoding")
        .is_some_and(|v| v.eq_ignore_ascii_case("chunked"))
    {
        body = dechunk(&body).ok_or(std::io::ErrorKind::InvalidData)?;
    } else if let Some(len) = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
    {
        body.truncate(len);
    }
    Ok((status, body))
}

fn dechunk(mut data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = data.windows(2).position(|w| w == b"\r\n")?;
        let size_text = std::str::from_utf8(&data[..line_end]).ok()?;
        let size = usize::from_str_radix(size_text.split(';').next()?.trim(), 16).ok()?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(data.get(..size)?);
        data = data.get(size + 2..)?;
    }
}

fn transport_text(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => {
            "The request timed out.".to_string()
        }
        std::io::ErrorKind::ConnectionReset
        | std::io::ErrorKind::ConnectionAborted
        | std::io::ErrorKind::UnexpectedEof
        | std::io::ErrorKind::BrokenPipe => "The network connection was lost.".to_string(),
        _ => format!("Could not reach local {APP_NAME} host."),
    }
}

/// Calls the host's loopback API at `127.0.0.1:<port>`.
pub fn local_request(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&Object>,
    timeout: Duration,
) -> LocalResult {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = match TcpStream::connect_timeout(&addr, timeout) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
            return LocalResult::NotRunning
        }
        Err(e) => return LocalResult::TransportError(transport_text(&e)),
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let authority = format!("127.0.0.1:{port}");
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {authority}\r\nAccept: */*\r\nConnection: close\r\n"
    );
    if method != "GET" && method != "HEAD" {
        request.push_str(&format!("Origin: http://{authority}\r\n"));
    }
    let payload = body.and_then(|b| polter_json::to_vec(&Value::Object(b.clone())).ok());
    match &payload {
        Some(p) => {
            request.push_str("Content-Type: application/json\r\n");
            request.push_str(&format!("Content-Length: {}\r\n", p.len()));
        }
        None if method != "GET" && method != "HEAD" => {
            request.push_str("Content-Length: 0\r\n");
        }
        None => {}
    }
    request.push_str("\r\n");
    let mut bytes = request.into_bytes();
    if let Some(p) = payload {
        bytes.extend_from_slice(&p);
    }
    if let Err(e) = stream.write_all(&bytes) {
        return LocalResult::TransportError(transport_text(&e));
    }
    match read_response(&mut stream) {
        Ok((status, body)) => LocalResult::Response(status, body),
        Err(e) => LocalResult::TransportError(transport_text(&e)),
    }
}

/// Peer lines from Tailscale and peer discovery.
pub fn discover_peer_lines(settings_path: &std::path::Path) -> (Vec<String>, Option<String>) {
    let nodes = match ts_access::peers() {
        Ok(n) => n,
        Err(e) => return (Vec::new(), Some(e.message().to_string())),
    };
    let peers = match peer_discovery::discover(&HashMap::new(), None, settings_path, None) {
        Ok(p) => p,
        Err(e) => return (Vec::new(), Some(e.message().to_string())),
    };
    let by_id: HashMap<&str, &polter_net::Node> =
        nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let lines = peers
        .iter()
        .map(|peer| {
            let node = by_id.get(peer.id.as_str());
            let url = node.and_then(|n| n.url()).unwrap_or_default();
            let mut meta: Vec<String> = Vec::new();
            if let Some(os) = node.map(|n| n.os.as_str()).filter(|o| !o.is_empty()) {
                meta.push(os.to_string());
            }
            meta.push(if peer.available { "online" } else { "offline" }.to_string());
            if peer.available {
                let path = peer.network_path.clone().unwrap_or_default();
                let ms = peer
                    .latency_ms
                    .map(|m| format!("{m}ms"))
                    .unwrap_or_default();
                let route = [path, ms]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                if !route.is_empty() {
                    meta.push(route);
                }
            }
            let summary = format!("{} ({})", peer.name, meta.join(", "));
            if url.is_empty() {
                summary
            } else {
                format!("{summary}: {url}")
            }
        })
        .collect();
    (lines, None)
}

fn trimmed(dict: &Object, key: &str) -> Option<String> {
    let raw = dict.str(key)?.trim();
    (!raw.is_empty()).then(|| raw.to_string())
}

/// An integer field, or a number rounded half away from zero; 0 otherwise.
fn int_val(dict: &Object, key: &str) -> i64 {
    match dict.get(key) {
        Some(Value::Number(n)) => n
            .as_i64_exact()
            .unwrap_or_else(|| n.as_f64().round() as i64),
        _ => 0,
    }
}

/// `as? Int`: integral numbers only.
fn exact_int(dict: &Object, key: &str) -> Option<i64> {
    match dict.get(key) {
        Some(Value::Number(n)) => n.as_i64_exact(),
        _ => None,
    }
}

/// One line of the `Displays:` section.
pub fn format_display_line(display: &Object) -> String {
    let name = trimmed(display, "name")
        .or_else(|| trimmed(display, "id"))
        .unwrap_or_else(|| "Display".to_string());
    let (width, height) = (int_val(display, "width"), int_val(display, "height"));
    let (pw, ph) = (
        int_val(display, "pixelWidth"),
        int_val(display, "pixelHeight"),
    );
    let hz = int_val(display, "refreshRate");
    let mut meta: Vec<String> = Vec::new();
    if width > 0 && height > 0 {
        meta.push(format!("{width}x{height}"));
    }
    if pw > 0 && ph > 0 && (pw != width || ph != height) {
        meta.push(format!("{pw}x{ph} px"));
    }
    if hz > 0 {
        meta.push(format!("{hz}Hz"));
    }
    if display.bool("primary") == Some(true) {
        meta.push("primary".into());
    }
    if display.bool("isVirtual") == Some(true) {
        meta.push("virtual".into());
    }
    if display.bool("hdr") == Some(true) {
        meta.push("HDR".into());
    }
    if let Some(gpu) = trimmed(display, "gpu") {
        meta.push(gpu);
    }
    if meta.is_empty() {
        name
    } else {
        format!("{name} ({})", meta.join(", "))
    }
}

/// One line of the `Sessions:` section.
pub fn format_session_line(session: &Object) -> String {
    let (width, height) = (int_val(session, "width"), int_val(session, "height"));
    let fps = int_val(session, "fps");
    let is_direct = session.bool("direct") == Some(true);
    let mut meta: Vec<String> = Vec::new();
    if width > 0 && height > 0 {
        meta.push(format!("{width}x{height}"));
    }
    if fps > 0 {
        meta.push(format!("{fps}fps"));
    }
    if let Some(enc) = trimmed(session, "encoder").or_else(|| trimmed(session, "codec")) {
        meta.push(enc);
    }
    if let Some(path) = trimmed(session, "networkPath") {
        meta.push(path);
    } else if is_direct {
        meta.push("direct".into());
    }
    if let Some(state) = trimmed(session, "connectionState") {
        meta.push(state);
    }
    if let Some(ice) = trimmed(session, "iceState").filter(|i| i != "connected") {
        meta.push(format!("ice={ice}"));
    }
    if matches!(
        session.get("framesEncoded"),
        Some(Value::Number(_)) | Some(Value::Bool(_))
    ) {
        meta.push(format!("frames={}", int_val(session, "framesEncoded")));
    }
    if !meta.is_empty() {
        return meta.join(", ");
    }
    trimmed(session, "id").unwrap_or_else(|| "active".to_string())
}

fn objects(value: Option<&Value>) -> Vec<Object> {
    value
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_object().cloned()).collect())
        .unwrap_or_default()
}

fn extract_error(data: &[u8]) -> Option<String> {
    polter_json::parse_object(data).and_then(|o| o.str("error").map(str::to_string))
}

impl Cli {
    /// The live CLI: the host on its loopback port, the real settings file, stdout and stderr.
    pub fn live() -> Cli {
        let settings_path = polter_net::settings::default_path();
        let peers_path = settings_path.clone();
        Cli {
            api: Box::new(|method, path, body, timeout| {
                local_request(ts_access::LOCAL_PORT, method, path, body, timeout)
            }),
            peer_lines: Box::new(move || discover_peer_lines(&peers_path)),
            settings_path,
            out: Box::new(std::io::stdout()),
            err: Box::new(std::io::stderr()),
        }
    }

    fn out(&mut self, line: &str) {
        let _ = writeln!(self.out, "{line}");
    }

    fn fail(&mut self, message: &str) -> i32 {
        let _ = writeln!(self.err, "Error: {message}");
        1
    }

    fn section(&mut self, header: &str, items: &[String], to_err: bool) {
        let stream: &mut dyn Write = if to_err {
            &mut *self.err
        } else {
            &mut *self.out
        };
        let _ = writeln!(stream, "{header}");
        for item in items {
            let _ = writeln!(stream, "  - {item}");
        }
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&Object>,
        timeout: Duration,
    ) -> LocalResult {
        (self.api)(method, path, body, timeout)
    }

    fn fetch_status(&self) -> Option<Object> {
        match self.request("GET", "/api/status", None, Duration::from_secs(5)) {
            LocalResult::Response(200, data) => polter_json::parse_object(&data),
            _ => None,
        }
    }

    /// Runs `args[1]` with the rest as its arguments; returns the exit code.
    pub fn run(&mut self, args: &[String]) -> i32 {
        let cmd = args.get(1).map(String::as_str).unwrap_or("");
        let rest: Vec<String> = args.iter().skip(2).cloned().collect();
        let code = match cmd {
            "help" | "--help" | "-h" => {
                let text = help_text();
                self.out(&text);
                0
            }
            "start" => self.run_start(),
            "stop" => self.run_stop(),
            "url" => self.run_url(),
            "status" => self.run_status(),
            "update" => self.run_update(),
            "display" => self.run_display(&rest),
            "direct" => self.run_direct(&rest),
            "wake" => self.run_wake(&rest),
            _ => {
                let text = help_text();
                self.out(&text);
                2
            }
        };
        let _ = self.out.flush();
        let _ = self.err.flush();
        code
    }

    fn not_running_message() -> String {
        format!("{APP_NAME} is not running. Run `{CLI_NAME} start` first.")
    }

    fn run_start(&mut self) -> i32 {
        if let Some(status) = self.fetch_status() {
            if status.str("url").is_some() {
                return self.emit_status(&status, false);
            }
        }
        let app = crate::system::resolve_app_bundle_path();
        // Start headless so agents and scripts never steal window focus.
        let launched = std::process::Command::new("/usr/bin/open")
            .arg("-g")
            .arg("-a")
            .arg(&app)
            .args(["--args", "--headless"])
            .status();
        if let Err(e) = launched {
            return self.fail(&format!(
                "Could not launch {APP_NAME}: {}",
                crate::main_thread::io_text(&e)
            ));
        }
        let mut last: Option<Object> = None;
        for _ in 0..60 {
            if let Some(status) = self.fetch_status() {
                let ready = status.str("url").is_some_and(|u| !u.is_empty())
                    || status.str("networkError").is_some_and(|e| !e.is_empty());
                if ready {
                    return self.emit_status(&status, false);
                }
                last = Some(status);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        if let Some(status) = last {
            return self.emit_status(&status, false);
        }
        self.fail(&format!(
            "Timed out waiting for {APP_NAME} host on 127.0.0.1:{}.",
            ts_access::LOCAL_PORT
        ))
    }

    fn run_stop(&mut self) -> i32 {
        let mut stopped = 0;
        for app in crate::system::other_running_copies() {
            if app.terminate() {
                stopped += 1;
            }
        }
        if stopped > 0 {
            self.out(&format!("Stopped {APP_NAME}."));
        } else {
            self.out(&format!("{APP_NAME} is not running."));
        }
        0
    }

    fn run_url(&mut self) -> i32 {
        let Some(status) = self.fetch_status() else {
            return self.fail(&Self::not_running_message());
        };
        match status.str("url").filter(|u| !u.is_empty()) {
            Some(url) => {
                let url = url.to_string();
                self.out(&url);
                0
            }
            None => {
                let reason = status
                    .str("networkError")
                    .unwrap_or("Tailscale HTTPS URL is not ready yet.")
                    .to_string();
                self.fail(&reason)
            }
        }
    }

    fn run_status(&mut self) -> i32 {
        let Some(status) = self.fetch_status() else {
            let _ = writeln!(self.err, "Status:   Not running");
            let (lines, error) = (self.peer_lines)();
            match error.filter(|e| !e.is_empty()) {
                Some(error) => {
                    let _ = writeln!(self.err, "Peers:    unavailable ({error})");
                }
                None if lines.is_empty() => {
                    let _ = writeln!(self.err, "Peers:    none");
                }
                None => self.section("Peers:", &lines, true),
            }
            let _ = write!(
                self.err,
                "\nAction required:\n  - {APP_NAME} is not running. Run `{CLI_NAME} start`.\n"
            );
            return 1;
        };
        self.emit_status(&status, true)
    }

    fn run_update(&mut self) -> i32 {
        let result = self.request("POST", "/api/update/check", None, Duration::from_secs(15));
        let data = match result {
            LocalResult::NotRunning => return self.fail(&Self::not_running_message()),
            LocalResult::TransportError(m) => return self.fail(&m),
            LocalResult::Response(code, data) => {
                let obj = if code == 200 {
                    polter_json::parse_object(&data)
                } else {
                    None
                };
                match obj {
                    Some(obj) => obj,
                    None => {
                        let message = extract_error(&data)
                            .unwrap_or_else(|| "Could not check for updates.".to_string());
                        return self.fail(&message);
                    }
                }
            }
        };
        if data.bool("ok") == Some(false) {
            let message = data
                .str("error")
                .map(|e| e.trim().to_string())
                .filter(|e| !e.is_empty())
                .unwrap_or_else(|| "Could not check for updates.".to_string());
            return self.fail(&message);
        }
        let update = data.object("update").cloned().unwrap_or_default();
        let current = update.str("current").unwrap_or("").to_string();
        let available = update.str("available").unwrap_or("").to_string();
        let state = update.str("state").unwrap_or("idle");
        if available.is_empty() || available == current || state == "idle" {
            if current.is_empty() {
                self.out("Up to date.");
            } else {
                self.out(&format!("Up to date ({current})."));
            }
            return 0;
        }
        match self.request("POST", "/api/update/install", None, Duration::from_secs(15)) {
            LocalResult::NotRunning => self.fail(&Self::not_running_message()),
            LocalResult::TransportError(m) => self.fail(&m),
            LocalResult::Response(200, _) => {
                self.out(&format!("Updating {current} -> {available}..."));
                0
            }
            LocalResult::Response(_, data) => {
                let message =
                    extract_error(&data).unwrap_or_else(|| "Could not start update.".to_string());
                self.fail(&message)
            }
        }
    }

    fn run_display(&mut self, args: &[String]) -> i32 {
        let Some(action) = args.first() else {
            return self.fail(&format!(
                "Usage: {CLI_NAME} display add --width W --height H [--hidpi] | remove"
            ));
        };
        match action.as_str() {
            "add" => {
                let width = int_flag("--width", args).unwrap_or(1920);
                let height = int_flag("--height", args).unwrap_or(1080);
                let hi_dpi = args.iter().any(|a| a == "--hidpi");
                let body = polter_json::object! {
                    "width" => width,
                    "height" => height,
                    "hiDPI" => hi_dpi,
                };
                let result =
                    self.request("POST", "/api/displays", Some(&body), Duration::from_secs(5));
                let obj = match &result {
                    LocalResult::Response(200, data) => polter_json::parse_object(data),
                    _ => None,
                };
                let Some(obj) = obj else {
                    if let LocalResult::TransportError(m) = &result {
                        return self.fail(m);
                    }
                    if let LocalResult::Response(_, data) = &result {
                        if let Some(err) = extract_error(data) {
                            return self.fail(&err);
                        }
                    }
                    return self.fail("Could not create virtual display.");
                };
                let w = exact_int(&obj, "width").unwrap_or(width);
                let h = exact_int(&obj, "height").unwrap_or(height);
                let pw = exact_int(&obj, "pixelWidth").unwrap_or(w);
                let ph = exact_int(&obj, "pixelHeight").unwrap_or(h);
                self.out(&format!("Display:  {w}x{h} ({pw}x{ph} px)"));
                0
            }
            "remove" => {
                let id = self.fetch_status().and_then(|status| {
                    objects(status.get("displays"))
                        .into_iter()
                        .find(|d| d.bool("isVirtual") == Some(true))
                        .and_then(|d| d.str("id").map(str::to_string))
                });
                let Some(id) = id else {
                    return self.fail("No virtual display is active.");
                };
                let result = self.request(
                    "DELETE",
                    &format!("/api/displays/{id}"),
                    None,
                    Duration::from_secs(5),
                );
                match result {
                    LocalResult::Response(200, _) => {
                        self.out("Display:  removed");
                        0
                    }
                    LocalResult::TransportError(m) => self.fail(&m),
                    LocalResult::Response(_, data) => {
                        let message = extract_error(&data)
                            .unwrap_or_else(|| "Could not remove virtual display.".to_string());
                        self.fail(&message)
                    }
                    LocalResult::NotRunning => self.fail("Could not remove virtual display."),
                }
            }
            other => {
                let message = format!("Unknown display subcommand: {other}");
                self.fail(&message)
            }
        }
    }

    fn run_direct(&mut self, args: &[String]) -> i32 {
        let Some(action) = args.first() else {
            return self.fail(&format!(
                "Usage: {CLI_NAME} direct on [--port N] | off | rotate-token"
            ));
        };
        let mut payload = Object::new();
        match action.as_str() {
            "on" => {
                payload.insert("enabled", true);
                if let Some(port) = int_flag("--port", args) {
                    payload.insert("port", port);
                }
            }
            "off" => {
                payload.insert("enabled", false);
            }
            "rotate-token" => {
                payload.insert("rotateToken", true);
            }
            other => {
                let message = format!("Unknown direct subcommand: {other}");
                return self.fail(&message);
            }
        }
        let result = self.request(
            "POST",
            "/api/direct",
            Some(&payload),
            Duration::from_secs(10),
        );
        match result {
            LocalResult::NotRunning => self.direct_offline(&payload),
            LocalResult::TransportError(m) => self.fail(&m),
            LocalResult::Response(code, data) => {
                let obj = if code == 200 {
                    polter_json::parse_object(&data)
                } else {
                    None
                };
                let Some(obj) = obj else {
                    let message = extract_error(&data)
                        .unwrap_or_else(|| "Could not update Direct Network settings.".to_string());
                    return self.fail(&message);
                };
                let enabled = obj.bool("enabled") == Some(true);
                let port =
                    exact_int(&obj, "port").unwrap_or(i64::from(DirectNetworkConfig::DEFAULT_PORT));
                self.out(&format!(
                    "Direct:   {} (port {port})",
                    if enabled { "enabled" } else { "disabled" }
                ));
                if enabled {
                    if let Some(urls) = obj.string_array("urls").filter(|u| !u.is_empty()) {
                        self.section("URLs:", &urls, false);
                    }
                }
                0
            }
        }
    }

    /// The host is not running: persist the change for the next launch.
    fn direct_offline(&mut self, payload: &Object) -> i32 {
        let mut cfg = polter_net::settings::load_direct_network(&self.settings_path);
        if let Some(enabled) = payload.bool("enabled") {
            cfg.enabled = enabled;
        }
        if let Some(port) = payload.int("port") {
            let valid = (1024..=65535).contains(&port)
                && port != i64::from(ts_access::LOCAL_PORT)
                && port != i64::from(ts_access::REMOTE_PORT);
            if !valid {
                return self.fail(
                    "Direct port must be between 1024 and 65535 (excluding 7443 and 17581).",
                );
            }
            cfg.port = port as u16;
        }
        if payload.bool("rotateToken") == Some(true) || (cfg.enabled && cfg.token.is_empty()) {
            cfg.token = DirectNetworkConfig::generate_token();
        }
        if let Err(e) = polter_net::settings::save_direct_network(&cfg, &self.settings_path) {
            return self.fail(&crate::main_thread::io_text(&e));
        }
        let urls: Vec<String> = direct_network::interfaces()
            .iter()
            .map(|i| direct_network::share_url(&i.address, cfg.port, &cfg.token))
            .collect();
        self.out(&format!(
            "Direct:   {} (port {}; starts on next `{CLI_NAME} start`)",
            if cfg.enabled { "enabled" } else { "disabled" },
            cfg.port
        ));
        if cfg.enabled && !urls.is_empty() {
            self.section("URLs:", &urls, false);
        }
        0
    }

    fn run_wake(&mut self, args: &[String]) -> i32 {
        let usage = format!("Usage: {CLI_NAME} wake <peer|mac> [--broadcast <ip>]");
        let mut target: Option<String> = None;
        let mut broadcast: Option<String> = None;
        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            if arg == "--broadcast" {
                let Some(value) = args.get(i + 1) else {
                    return self.fail("Missing IPv4 address after --broadcast.");
                };
                broadcast = Some(value.clone());
                i += 2;
            } else if arg == "--help" || arg == "-h" {
                self.out(&usage);
                return 0;
            } else if arg.starts_with('-') {
                let message = format!("Unknown flag: {arg}");
                return self.fail(&message);
            } else if target.is_none() {
                target = Some(arg.clone());
                i += 1;
            } else {
                let message = format!("Unexpected argument: {arg}");
                return self.fail(&message);
            }
        }
        let Some(target) = target.filter(|t| !t.is_empty()) else {
            return self.fail(&usage);
        };
        if let Some(b) = &broadcast {
            if !wake_on_lan::is_valid_broadcast_ipv4(b) {
                let message = format!("Invalid broadcast IPv4 address: {b}");
                return self.fail(&message);
            }
        }
        let cached = wake_on_lan::find_cached_peer(&target, &self.settings_path);
        let interfaces = wake_on_lan::resolve_interfaces(&target, cached.as_ref());
        let raw_mac = wake_on_lan::normalize_mac(&target);
        if interfaces.is_empty() {
            if let Some(mac) = raw_mac {
                let local_name =
                    crate::system::computer_name().unwrap_or_else(|| "this Mac".to_string());
                return match wake_on_lan::send_magic_packet(&mac, broadcast.as_deref(), None) {
                    Ok(()) => {
                        self.out(&format!("Wake packet sent via {local_name} ({mac})."));
                        0
                    }
                    Err(e) => self.fail(e.message()),
                };
            }
            let message = format!(
                "No cached MAC address found for '{target}'. Run `{CLI_NAME} status` while the peer is online first, or pass a MAC address (XX:XX:XX:XX:XX:XX)."
            );
            return self.fail(&message);
        }
        let local_name = crate::system::computer_name().unwrap_or_else(|| "this Mac".to_string());
        let local_lans = wake_on_lan::active_lan_interfaces();
        let has_local_match = interfaces
            .iter()
            .any(|i| wake_on_lan::matches_subnet(&local_lans, Some(&i.subnet), Some(&i.ip)));
        let online = if has_local_match {
            Vec::new()
        } else {
            peer_discovery::discover(&HashMap::new(), None, &self.settings_path, None)
                .unwrap_or_default()
        };
        let mut ctx = WakeContext::new(&online, &local_name);
        ctx.local_lans = Some(&local_lans);
        match wake_on_lan::wake_interfaces(&interfaces, broadcast.as_deref(), &ctx) {
            Ok(result) => {
                self.out(&format!(
                    "Wake packet sent via {} ({}).",
                    result.via, result.mac
                ));
                0
            }
            Err(e) => self.fail(e.message()),
        }
    }

    /// Prints the status report; returns 0.
    pub fn emit_status(&mut self, status: &Object, include_peers: bool) -> i32 {
        let screen_recording = status.bool("screenRecording") == Some(true);
        let accessibility = status.bool("accessibility") == Some(true);
        let url = status.str("url").map(str::to_string);
        let network_error = status.str("networkError").map(str::to_string);
        let displays = objects(status.get("displays"));
        let direct = status.object("direct").cloned();
        let direct_enabled = direct.as_ref().and_then(|d| d.bool("enabled")) == Some(true);
        let direct_urls = direct
            .as_ref()
            .and_then(|d| d.string_array("urls"))
            .unwrap_or_default();
        let direct_port = direct
            .as_ref()
            .and_then(|d| exact_int(d, "port"))
            .unwrap_or(i64::from(DirectNetworkConfig::DEFAULT_PORT));
        let update = status.object("update");
        let version = update
            .and_then(|u| u.str("current").or_else(|| u.str("currentVersion")))
            .map(str::to_string);
        let available_version = update.and_then(|u| u.str("available")).map(str::to_string);

        let mut actions: Vec<String> = Vec::new();
        if !screen_recording {
            actions.push(format!("Enable Screen Recording for {APP_NAME} in System Settings -> Privacy & Security -> Screen Recording."));
        }
        if !accessibility {
            actions.push(format!("Enable Accessibility for {APP_NAME} in System Settings -> Privacy & Security -> Accessibility."));
        }
        let tailscale_ready =
            url.as_ref().is_some_and(|u| !u.is_empty()) && network_error.is_none();
        let direct_error = direct.as_ref().and_then(|d| d.get("error"));
        let direct_ready = direct_enabled
            && direct.as_ref().and_then(|d| d.bool("listening")) == Some(true)
            && !direct_urls.is_empty()
            && direct_error.is_none();
        if !tailscale_ready && !direct_ready {
            let action = direct_error
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| network_error.clone())
                .unwrap_or_else(|| format!("Connect Tailscale and enable HTTPS on your tailnet, or enable Direct Network (`{CLI_NAME} direct on`)."));
            actions.push(action);
        }
        if displays.is_empty() {
            actions.push(format!("No display detected. Run `{CLI_NAME} display add --width 1920 --height 1080 --hidpi` to create a virtual display."));
        }
        let ready = actions.is_empty();

        let sessions = objects(status.get("sessions"));
        let mut hints: Vec<String> = Vec::new();
        if status.get("sessions").and_then(Value::as_array).is_some() {
            let mut regions: Vec<String> = Vec::new();
            for session in &sessions {
                let Some(path) = session
                    .str("networkPath")
                    .filter(|p| p.starts_with("relay:"))
                else {
                    continue;
                };
                let region = path["relay:".len()..].trim().to_string();
                if !regions.contains(&region) {
                    regions.push(region);
                }
            }
            regions.sort();
            if !regions.is_empty() {
                let label = regions
                    .iter()
                    .filter(|r| !r.is_empty())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                let derp = if label.is_empty() {
                    "DERP".to_string()
                } else {
                    format!("DERP ({label})")
                };
                hints.push(format!("Active session is relayed via {derp}. Run `tailscale netcheck` and check proxy bypass (Tailscale app, 100.64.0.0/10, fd7a:115c:a1e0::/48), IPv6, or router UPnP/NAT-PMP."));
            }
        }

        let name = status.str("name").unwrap_or("Mac").to_string();
        self.out(&format!("Device:   {name}"));
        if let Some(version) = version.filter(|v| !v.is_empty()) {
            match available_version.filter(|a| !a.is_empty() && *a != version) {
                Some(available) => self.out(&format!(
                    "Version:  {version} ({available} available; run `{CLI_NAME} update`)"
                )),
                None => self.out(&format!("Version:  {version}")),
            }
        }
        let codecs = status.string_array("codecs").unwrap_or_default().join(",");
        self.out(&format!(
            "Host:     macOS {} ({}), codecs={}",
            crate::system::os_version_string(),
            crate::system::arch(),
            if codecs.is_empty() { "none" } else { &codecs }
        ));
        self.out(&format!(
            "Status:   {}",
            if ready { "Ready" } else { "Action required" }
        ));
        self.out(&format!(
            "URL:      {}",
            url.as_deref().unwrap_or("(unavailable)")
        ));
        if direct_enabled {
            self.section(
                &format!("Direct:   enabled (port {direct_port})"),
                &direct_urls,
                false,
            );
        } else {
            self.out("Direct:   disabled");
        }
        if displays.is_empty() {
            self.out("Displays: none");
        } else {
            let lines: Vec<String> = displays.iter().map(format_display_line).collect();
            self.section("Displays:", &lines, false);
        }
        let connections = exact_int(status, "connections").unwrap_or(0);
        if !sessions.is_empty() {
            let lines: Vec<String> = sessions.iter().map(format_session_line).collect();
            self.section("Sessions:", &lines, false);
        } else if connections > 0 {
            self.out(&format!("Sessions: {connections}"));
        } else {
            self.out("Sessions: none");
        }
        if let Some(last) = trimmed(status, "lastSessionError") {
            self.out(&format!("LastError: {last}"));
        }
        if let Some(err) = trimmed(status, "displayError") {
            self.out(&format!("DisplayErr: {err}"));
        }
        if include_peers {
            let (lines, error) = (self.peer_lines)();
            match error.filter(|e| !e.is_empty()) {
                Some(error) => self.out(&format!("Peers:    unavailable ({error})")),
                None if lines.is_empty() => self.out("Peers:    none"),
                None => self.section("Peers:", &lines, false),
            }
        }
        if !actions.is_empty() {
            self.section("\nAction required:", &actions, false);
        }
        if !hints.is_empty() {
            self.section("\nHints:", &hints, false);
        }
        if !actions.is_empty() || !hints.is_empty() {
            if let Some(url) = crate::troubleshoot::SKILL_URL {
                self.out(&format!("\nHelp:     {url}"));
            }
        }
        0
    }
}

/// The integer argument following the first `flag`.
fn int_flag(flag: &str, args: &[String]) -> Option<i64> {
    let idx = args.iter().position(|a| a == flag)?;
    parse_decimal_int(args.get(idx + 1)?)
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
pub fn activate_existing_if_running() {
    if crate::system::other_running_copies().is_empty() {
        return;
    }
    let app = crate::system::resolve_app_bundle_path();
    let status = std::process::Command::new("/usr/bin/open")
        .arg("-a")
        .arg(&app)
        .status();
    let code = status.ok().and_then(|s| s.code()).unwrap_or(1);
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
                peer_lines: Box::new(|| {
                    (vec!["Studio (macOS, online, direct 4ms): https://studio.example.ts.net:7443".into()], None)
                }),
                settings_path: settings,
                out: Box::new(out.clone()),
                err: Box::new(err.clone()),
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
        assert!(!should_handle(&args(&[])));
        assert!(should_handle(&args(&["status"])));
        assert!(should_handle(&args(&["-h"])));
        assert!(!should_handle(&args(&["--daemon"])));
        assert!(!should_handle(&args(&["--headless"])));
        assert!(!should_handle(&args(&["-psn_0_1234"])));
        assert!(!should_handle(&args(&["bogus"])));
    }

    #[test]
    fn help_keeps_the_description_column() {
        let text = help_text();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "Polter - Remote desktop over Tailscale");
        assert_eq!(
            lines[3],
            "  polter                             Open the Polter desktop window"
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
        for line in &lines[3..] {
            if line.len() > 37 && !line.contains("display add") {
                assert_eq!(&line[36..37], " ");
                assert_ne!(&line[37..38], " ");
            }
        }
    }

    #[test]
    fn unknown_command_prints_help_and_exits_2() {
        let (mut c, out, _, calls) = cli(vec![], temp_settings("unknown"));
        assert_eq!(c.run(&args(&["bogus"])), 2);
        assert_eq!(out.text(), format!("{}\n", help_text()));
        assert!(calls.borrow().is_empty());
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
        assert_eq!(err.text(), "Error: Tailscale HTTPS URL is not ready yet.\n");
    }

    #[test]
    fn status_not_running_goes_to_stderr() {
        let (mut c, out, err, _) = cli(vec![], temp_settings("status"));
        assert_eq!(c.run(&args(&["status"])), 1);
        assert_eq!(out.text(), "");
        assert_eq!(
            err.text(),
            "Status:   Not running\nPeers:\n  - Studio (macOS, online, direct 4ms): https://studio.example.ts.net:7443\n\nAction required:\n  - Polter is not running. Run `polter start`.\n"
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
        assert_eq!(c.emit_status(&status, false), 0);
        let host = format!(
            "Host:     macOS {} ({}), codecs=H265,H264\n",
            crate::system::os_version_string(),
            crate::system::arch()
        );
        let expected = String::new()
            + "Device:   Mac Studio\n"
            + "Version:  2.0.0\n"
            + &host
            + "Status:   Ready\n"
            + "URL:      https://mac.example.ts.net:7443\n"
            + "Direct:   enabled (port 7444)\n"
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
        c.emit_status(&bare, true);
        let text = out.text();
        assert!(text.starts_with(
            "Device:   Mac\nVersion:  2.0.0 (2.1.0 available; run `polter update`)\n"
        ));
        assert!(text.contains("Status:   Action required\nURL:      (unavailable)\nDirect:   disabled\nDisplays: none\nSessions: 2\nPeers:\n"));
        assert!(text.ends_with(
            "\nAction required:\n  - Enable Screen Recording for Polter in System Settings -> Privacy & Security -> Screen Recording.\n  - Enable Accessibility for Polter in System Settings -> Privacy & Security -> Accessibility.\n  - bind failed\n  - No display detected. Run `polter display add --width 1920 --height 1080 --hidpi` to create a virtual display.\n"
        ));
    }

    #[test]
    fn line_formatters() {
        let d = polter_json::parse_object(br#"{"id":"abc","width":1920,"height":1080,"pixelWidth":1920,"pixelHeight":1080,"isVirtual":true,"hdr":true,"gpu":" M2 "}"#).unwrap();
        assert_eq!(format_display_line(&d), "abc (1920x1080, virtual, HDR, M2)");
        assert_eq!(format_display_line(&Object::new()), "Display");
        let s = polter_json::parse_object(br#"{"id":"x","direct":true,"iceState":"connected"}"#)
            .unwrap();
        assert_eq!(format_session_line(&s), "direct");
        let s = polter_json::parse_object(br#"{"id":"x"}"#).unwrap();
        assert_eq!(format_session_line(&s), "x");
        assert_eq!(format_session_line(&Object::new()), "active");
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
                br#"{"error":"Supply width, height and hiDPI."}"#.to_vec(),
            )],
            temp_settings("disp2"),
        );
        assert_eq!(c.run(&args(&["display", "add"])), 1);
        assert_eq!(err.text(), "Error: Supply width, height and hiDPI.\n");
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
        assert_eq!(out.text(), "Display:  removed\n");
        assert_eq!(calls.borrow()[1].0, "DELETE");
        assert_eq!(calls.borrow()[1].1, "/api/displays/v9");
        let (mut c, _, err, _) = cli(vec![], temp_settings("disp4"));
        assert_eq!(c.run(&args(&["display", "remove"])), 1);
        assert_eq!(err.text(), "Error: No virtual display is active.\n");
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
            "Direct:   enabled (port 8000)\nURLs:\n  - http://10.0.0.2:8000/?token=t\n"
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
            "Error: Direct port must be between 1024 and 65535 (excluding 7443 and 17581).\n"
        );
        let (mut c, out, _, _) = cli(vec![], path.clone());
        assert_eq!(c.run(&args(&["direct", "off"])), 0);
        assert_eq!(
            out.text(),
            "Direct:   disabled (port 7444; starts on next `polter start`)\n"
        );
        let (mut c, out, _, _) = cli(vec![], path.clone());
        assert_eq!(c.run(&args(&["direct", "on", "--port", "9001"])), 0);
        assert!(out
            .text()
            .starts_with("Direct:   enabled (port 9001; starts on next `polter start`)\n"));
        let saved = polter_net::settings::load_direct_network(&path);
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
            (&["wake", "a", "--broadcast"], 1, "", "Error: Missing IPv4 address after --broadcast.\n"),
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
        let result = local_request(port, "POST", "/api/x", Some(&body), Duration::from_secs(5));
        assert_eq!(result, LocalResult::Response(409, b"{\"a\":1}".to_vec()));
        let head = server.join().unwrap();
        assert!(head.starts_with("POST /api/x HTTP/1.1\r\n"));
        assert!(head.contains(&format!("Origin: http://127.0.0.1:{port}\r\n")));
        assert!(head.ends_with("\r\n\r\n{\"x\":1}"));

        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed = free.local_addr().unwrap().port();
        drop(free);
        assert_eq!(
            local_request(closed, "GET", "/api/status", None, Duration::from_secs(2)),
            LocalResult::NotRunning
        );
    }
}
