//! The host's HTTP front: the loopback listener (behind Tailscale Serve), the optional direct
//! (LAN / VPN) listener with its passcode cookie, host and origin checks, file transfer routes,
//! the web viewer's static files, and the hand-off of every other `/api/` request.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use polter_brand::APP_NAME;
use polter_http::{BodyError, FileBody, Request, Response, Server, ServerError, TransferPacer};
use polter_net::LanAccess;
use polter_transfer::{TransferError, UploadTarget, UploadWriter};

use crate::web::{self, ViewerAsset, WebAssets};

/// Name of the direct-mode session cookie.
pub const GATE_COOKIE: &str = "polter_direct";
/// Window in which failed passcode attempts are counted.
pub const AUTH_WINDOW: Duration = Duration::from_secs(60);
/// Failed attempts allowed per window and peer.
pub const PASSCODE_TRIES: usize = 5;
/// Reply when the pacer is cancelled mid-upload.
pub const CANCELLED_MESSAGE: &str = "The operation couldn’t be completed.";

/// An API request handed to the host.
#[derive(Debug, Clone, Default)]
pub struct ApiCall {
    /// Method.
    pub method: String,
    /// Decoded path.
    pub path: String,
    /// Whole body.
    pub body: Vec<u8>,
    /// From this Mac over loopback.
    pub local: bool,
    /// From the direct listener.
    pub direct: bool,
    /// Direct-mode token at the time of the request.
    pub gate_token: Option<String>,
    /// Client address (forwarded by Serve, or the direct peer).
    pub client_ip: Option<String>,
    /// `Host` header.
    pub host_header: Option<String>,
    /// Query items.
    pub query: HashMap<String, String>,
}

/// Fields of an upload request.
#[derive(Debug, Clone)]
pub struct UploadSpec {
    /// `X-Filename`, default `file`.
    pub filename: String,
    /// Lowercased `X-Destination`, default `downloads`.
    pub destination: String,
    /// `X-Relative-Path`: where the entry sits inside an uploaded folder.
    pub subpath: Option<String>,
    /// `X-Transfer-Id`: groups the entries of one upload.
    pub batch: Option<String>,
    /// `X-Entry-Type: directory`.
    pub folder: bool,
    /// `X-Destination-Path`.
    pub target_dir: Option<String>,
}

/// Answers API requests.
pub type HostHandler = Arc<dyn Fn(ApiCall) -> Response + Send + Sync>;
/// Creates an upload target.
pub type UploadOpener =
    Arc<dyn Fn(&UploadSpec) -> Result<UploadTarget, TransferError> + Send + Sync>;
/// Finds a download by token: file path and the name offered to the viewer.
pub type DownloadResolver = Arc<dyn Fn(&str) -> Option<(PathBuf, String)> + Send + Sync>;
/// Supplies the PNG served at [`web::TOUCH_ICON_ALIAS_PATH`].
pub type IconProvider = Arc<dyn Fn() -> Option<Vec<u8>> + Send + Sync>;

/// What the server needs from the app.
#[derive(Clone)]
pub struct ServerConfig {
    /// Loopback port (0 picks one).
    pub port: u16,
    /// Viewer files.
    pub web: Arc<WebAssets>,
    /// API handler.
    pub handler: HostHandler,
    /// Upload target factory.
    pub open_upload: UploadOpener,
    /// Download lookup.
    pub find_download: DownloadResolver,
    /// Touch-icon override; the page's icon file otherwise.
    pub apple_touch_icon: Option<IconProvider>,
    /// Shared pacer.
    pub pacer: Arc<TransferPacer>,
}

struct GateListener {
    server: Server,
    thread: Option<JoinHandle<()>>,
}

impl GateListener {
    fn is_bound(&self) -> bool {
        self.server.listening_port().is_some()
    }

    fn stop(mut self) {
        self.server.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Failed passcode attempts per sender, limited to [`PASSCODE_TRIES`] in any [`AUTH_WINDOW`].
#[derive(Default)]
struct Attempts {
    failed: HashMap<String, Vec<Instant>>,
}

impl Attempts {
    /// Forgets attempts older than the window; returns how many remain.
    fn recent(&mut self, sender: &str, now: Instant) -> usize {
        let Some(times) = self.failed.get_mut(sender) else {
            return 0;
        };
        times.retain(|at| now.duration_since(*at) < AUTH_WINDOW);
        let count = times.len();
        if count == 0 {
            self.failed.remove(sender);
        }
        count
    }

    /// True while `sender` has used up its tries.
    fn locked_out(&mut self, sender: &str, now: Instant) -> bool {
        self.recent(sender, now) >= PASSCODE_TRIES
    }

    fn note_failure(&mut self, sender: &str, now: Instant) {
        self.recent(sender, now);
        self.failed.entry(sender.to_string()).or_default().push(now);
    }

    fn forgive(&mut self, sender: &str) {
        self.failed.remove(sender);
    }
}

#[derive(Default)]
struct GateState {
    settings: LanAccess,
    attempts: Attempts,
}

impl GateState {
    /// Takes new settings; earlier failed attempts no longer count.
    fn adopt(&mut self, settings: &LanAccess) {
        self.settings = settings.clone();
        self.attempts = Attempts::default();
    }
}

/// Who is calling, and through which listener.
struct Caller {
    /// From this Mac over loopback.
    local: bool,
    /// Through the gate listener.
    via_gate: bool,
    /// Origin a state-changing request must carry.
    origin: String,
    /// Address of the client, when known.
    address: Option<String>,
    /// `Host` header.
    host: String,
}

impl Caller {
    fn sent_from_page(&self, request: &Request<'_>) -> bool {
        same_origin(header(request, "origin"), &self.origin)
    }
}

struct Inner {
    config: ServerConfig,
    listener: Server,
    serve_origin: Mutex<Option<String>>,
    gate: Mutex<GateState>,
    gate_listener: Mutex<Option<GateListener>>,
    reconfigure: Mutex<()>,
}

/// The host's HTTP server. Clones share it.
#[derive(Clone)]
pub struct HostServer {
    inner: Arc<Inner>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// JSON error with optional `code` and `authRequired`.
pub fn error(message: &str, status: u16) -> Response {
    Response::error(message, status)
}

fn auth_error(message: &str, status: u16) -> Response {
    Response::error_with(message, status, None, true)
}

fn origin_error() -> Response {
    error(&format!("Open this action from {APP_NAME}."), 403)
}

/// JSON body response (`application/json`, no-store, DENY, nosniff).
pub fn json_response(value: polter_json::Object, status: u16, extra: &[(&str, &str)]) -> Response {
    match polter_json::to_vec(&polter_json::Value::Object(value)) {
        Ok(body) => Response::with_type(status, "application/json", body, extra),
        Err(e) => error(&e.to_string(), 500),
    }
}

/// Characters allowed unescaped in a URL path.
fn is_path_allowed(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!$&'()*+,-./:;=@_~".contains(&b)
}

/// Percent-encodes everything outside the URL path character set.
pub fn percent_encode_path(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if is_path_allowed(b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn is_extending(c: char) -> bool {
    matches!(c as u32,
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF
        | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F | 0x200C | 0x200D | 0x1F3FB..=0x1F3FF
        | 0xE0020..=0xE007F | 0xE0100..=0xE01EF)
}

/// ASCII file name for `filename=`: each non-ASCII character (with the marks that extend it)
/// and each `"` or `\` becomes `_`.
pub fn ascii_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut joined = false;
    for c in name.chars() {
        if is_extending(c) || joined {
            joined = c == '\u{200D}';
            if let Some(last) = out.pop() {
                out.push(if last == '_' || !c.is_ascii() {
                    '_'
                } else {
                    last
                });
            }
            continue;
        }
        joined = false;
        out.push(if c.is_ascii() && c != '"' && c != '\\' {
            c
        } else {
            '_'
        });
    }
    out
}

fn header<'a>(request: &'a Request<'_>, name: &str) -> Option<&'a str> {
    request.headers.get(name).map(String::as_str)
}

/// Whether a browser says the request was made by a page of another origin. A `GET` carries
/// no `Origin` to check, so this is what keeps other websites from calling the API.
fn sent_from_another_site(request: &Request<'_>) -> bool {
    header(request, "sec-fetch-site").is_some_and(|site| {
        let site = site.trim();
        !(site.eq_ignore_ascii_case("same-origin") || site.eq_ignore_ascii_case("none"))
    })
}

fn same_origin(actual: Option<&str>, expected: &str) -> bool {
    actual.is_some_and(|a| a.to_lowercase() == expected.to_lowercase())
}

fn body_message(e: &BodyError) -> String {
    match e {
        BodyError::Framing(_) => "Invalid HTTP request body.".to_string(),
        other => other.to_string(),
    }
}

impl HostServer {
    /// Server for `config`; nothing listens until [`HostServer::run`].
    pub fn new(config: ServerConfig) -> HostServer {
        let listener = Server::new("127.0.0.1", config.port, false, config.pacer.clone());
        HostServer {
            inner: Arc::new(Inner {
                config,
                listener,
                serve_origin: Mutex::new(None),
                gate: Mutex::new(GateState::default()),
                gate_listener: Mutex::new(None),
                reconfigure: Mutex::new(()),
            }),
        }
    }

    /// Sets the Tailscale Serve URL whose host may reach the loopback listener.
    pub fn set_tailnet_link(&self, url: Option<&str>) {
        *lock(&self.inner.serve_origin) = url.map(str::to_string);
    }

    /// Blocks until the loopback listener is up.
    pub fn wait_until_ready(&self) -> Result<(), ServerError> {
        self.inner.listener.wait_until_listening()
    }

    /// Bound loopback port.
    pub fn bound_port(&self) -> Option<u16> {
        self.inner.listener.listening_port()
    }

    /// Serves the loopback listener on the calling thread until [`HostServer::stop`].
    pub fn run(&self) -> Result<(), ServerError> {
        let inner = self.inner.clone();
        self.inner
            .listener
            .run(move |request| inner.answer_loopback(request))
    }

    /// Stops both listeners.
    pub fn stop(&self) {
        {
            let _one_at_a_time = lock(&self.inner.reconfigure);
            lock(&self.inner.gate).settings.enabled = false;
            self.inner.close_gate();
        }
        self.inner.listener.stop();
    }

    /// Port of the gate listener while it runs.
    pub fn gate_port(&self) -> Option<u16> {
        lock(&self.inner.gate_listener)
            .as_ref()
            .and_then(|gate| gate.server.listening_port())
    }

    /// Applies gate settings: stops the listener when disabled, keeps it when only the token
    /// changed, otherwise starts the new listener before stopping the old one. A port that
    /// cannot be bound fails and leaves the previous state untouched.
    pub fn apply_gate(&self, settings: &LanAccess) -> Result<(), ServerError> {
        let _one_at_a_time = lock(&self.inner.reconfigure);
        if !settings.enabled {
            lock(&self.inner.gate).adopt(settings);
            self.inner.close_gate();
            return Ok(());
        }
        let bound = lock(&self.inner.gate_listener)
            .as_ref()
            .is_some_and(GateListener::is_bound);
        let same_port = lock(&self.inner.gate).settings.port == settings.port;
        if bound && same_port {
            lock(&self.inner.gate).adopt(settings);
            return Ok(());
        }
        let replacement = self.open_gate(settings.port)?;
        let previous = lock(&self.inner.gate_listener).replace(replacement);
        lock(&self.inner.gate).adopt(settings);
        if let Some(previous) = previous {
            previous.stop();
        }
        Ok(())
    }

    /// Starts a gate listener on `port` and waits until it accepts connections.
    fn open_gate(&self, port: u16) -> Result<GateListener, ServerError> {
        let server = Server::new("0.0.0.0", port, true, self.inner.config.pacer.clone());
        let serving = server.clone();
        let inner = Arc::downgrade(&self.inner);
        let thread = std::thread::Builder::new()
            .name("direct-http".to_string())
            .spawn(move || {
                let outcome = serving.run(move |request| match inner.upgrade() {
                    Some(inner) => inner.answer_gate(request),
                    None => error("Direct Network is turned off.", 403),
                });
                match outcome {
                    Ok(()) | Err(ServerError::Cancelled) => {}
                    Err(e) => eprintln!("{APP_NAME} gate listener stopped: {e}"),
                }
            })
            .map_err(ServerError::from)?;
        if let Err(e) = server.wait_until_listening() {
            server.stop();
            let _ = thread.join();
            return Err(e);
        }
        Ok(GateListener {
            server,
            thread: Some(thread),
        })
    }
}

/// The last non-empty entry of `X-Forwarded-For`: the address Tailscale Serve saw.
fn forwarded_client(forwarded: &str) -> Option<String> {
    forwarded
        .split(',')
        .rfind(|entry| !entry.is_empty())
        .map(|entry| entry.trim_matches([' ', '\t']).to_string())
}

/// The value of cookie `name` in a `Cookie` header.
fn cookie_value<'a>(cookies: &'a str, name: &str) -> Option<&'a str> {
    cookies
        .split(';')
        .filter_map(|pair| pair.trim_matches([' ', '\t']).split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value)
}

/// Largest JSON body accepted on `path`.
fn body_limit(path: &str) -> usize {
    if path == "/api/clipboard" {
        // JSON can encode each clipboard byte as a six-byte Unicode escape.
        12 * 1024 * 1024 + 4096
    } else {
        512 * 1024
    }
}

const TOO_MANY_TRIES: &str = "Too many wrong passcodes. Wait a minute and try again.";
const PASSCODE_NEEDED: &str = "Type the passcode to connect.";

impl UploadSpec {
    fn from_headers(request: &Request<'_>) -> UploadSpec {
        let text = |name: &str| header(request, name).map(str::to_string);
        UploadSpec {
            filename: text("x-filename").unwrap_or_else(|| "file".to_string()),
            destination: header(request, "x-destination")
                .unwrap_or("downloads")
                .to_lowercase(),
            subpath: text("x-relative-path"),
            batch: text("x-transfer-id"),
            folder: header(request, "x-entry-type")
                .is_some_and(|kind| kind.to_lowercase() == "directory"),
            target_dir: text("x-destination-path"),
        }
    }
}

impl Inner {
    fn gate_settings_now(&self) -> LanAccess {
        lock(&self.gate).settings.clone()
    }

    fn close_gate(&self) {
        if let Some(listener) = lock(&self.gate_listener).take() {
            listener.stop();
        }
    }

    /// Answers a request on the loopback listener: from this Mac, or forwarded by Tailscale
    /// Serve (never by Funnel).
    fn answer_loopback(&self, request: &mut Request<'_>) -> Response {
        let funnel = request.headers.contains_key("tailscale-funnel-request");
        let Some(host) = request.headers.get("host").cloned().filter(|_| !funnel) else {
            return error("This needs a private connection.", 403);
        };
        let forwarded = request.headers.get("x-forwarded-for").cloned();
        let loopback_authority = self
            .listener
            .listening_port()
            .map(|port| format!("127.0.0.1:{port}"));
        let local = Some(&host) == loopback_authority.as_ref() && forwarded.is_none();
        let origin = format!("{}{host}", if local { "http://" } else { "https://" });
        let through_serve =
            forwarded.is_some() && Some(&origin) == lock(&self.serve_origin).as_ref();
        if !(local || through_serve) {
            return error("Unrecognized host name.", 403);
        }
        let caller = Caller {
            local,
            via_gate: false,
            origin,
            address: forwarded.as_deref().and_then(forwarded_client),
            host,
        };
        self.respond(request, &caller, true)
    }

    /// Answers a request on the gate listener: the share link's token opens the page and
    /// sets the cookie, `/api/auth` trades a typed passcode for it, everything else under
    /// `/api/` needs the cookie.
    fn answer_gate(&self, request: &mut Request<'_>) -> Response {
        let settings = self.gate_settings_now();
        if !settings.enabled || settings.token.is_empty() {
            return error("Direct Network is turned off.", 403);
        }
        let funnel = request.headers.contains_key("tailscale-funnel-request");
        let Some(host) = request
            .headers
            .get("host")
            .cloned()
            .filter(|host| !funnel && !host.is_empty())
        else {
            return error("This needs a direct connection.", 403);
        };
        let sender = request.client_ip.clone();
        let mut caller = Caller {
            local: false,
            via_gate: true,
            origin: format!("http://{host}"),
            address: Some(sender.clone()),
            host,
        };
        let is_api = request.path.starts_with("/api/");

        if request.method == "GET" && !is_api {
            let offered = request
                .query
                .get("token")
                .filter(|t| !t.is_empty())
                .cloned();
            if let Some(offered) = offered {
                if lock(&self.gate)
                    .attempts
                    .locked_out(&sender, Instant::now())
                {
                    return auth_error(TOO_MANY_TRIES, 429);
                }
                if LanAccess::tokens_match(&offered, &settings.token) {
                    lock(&self.gate).attempts.forgive(&sender);
                    let page = self.respond(request, &caller, true);
                    return bootstrap_response(page, &request.path, &settings.token);
                }
                lock(&self.gate)
                    .attempts
                    .note_failure(&sender, Instant::now());
            }
        }

        if request.path == "/api/auth" && request.method == "POST" {
            if !caller.sent_from_page(request) {
                return origin_error();
            }
            return self.check_passcode(request, &sender);
        }

        let has_cookie = self.has_gate_cookie(request);
        if is_api && !has_cookie {
            return auth_error("Please sign in first.", 401);
        }
        caller.address = Some(sender);
        self.respond(request, &caller, has_cookie)
    }

    fn check_passcode(&self, request: &mut Request<'_>, sender: &str) -> Response {
        let locked_out = || lock(&self.gate).attempts.locked_out(sender, Instant::now());
        if locked_out() {
            return auth_error(TOO_MANY_TRIES, 429);
        }
        let body = match request.read_body_data(4096) {
            Ok(body) => body,
            Err(BodyError::PayloadTooLarge) => {
                return auth_error("The request body is over the size limit.", 413)
            }
            Err(_) => return auth_error(PASSCODE_NEEDED, 400),
        };
        let settings = self.gate_settings_now();
        if !settings.enabled {
            return auth_error("This direct link is no longer valid.", 401);
        }
        let Some(typed) =
            polter_json::parse_object(&body).and_then(|o| o.str("token").map(str::to_string))
        else {
            return auth_error(PASSCODE_NEEDED, 400);
        };
        // Reading the body took time; another attempt may have used the last try meanwhile.
        if locked_out() {
            return auth_error(TOO_MANY_TRIES, 429);
        }
        if !LanAccess::tokens_match(typed.trim(), &settings.token) {
            lock(&self.gate)
                .attempts
                .note_failure(sender, Instant::now());
            return auth_error("Wrong passcode.", 401);
        }
        lock(&self.gate).attempts.forgive(sender);
        let cookie = gate_cookie(&settings.token);
        json_response(
            polter_json::object! { "ok" => true },
            200,
            &[("Set-Cookie", cookie.as_str())],
        )
    }

    fn has_gate_cookie(&self, request: &Request<'_>) -> bool {
        let token = self.gate_settings_now().token;
        if token.is_empty() {
            return false;
        }
        request
            .headers
            .get("cookie")
            .and_then(|cookies| cookie_value(cookies, GATE_COOKIE))
            .is_some_and(|value| LanAccess::tokens_match(value, &token))
    }

    /// The routes both listeners share: file transfer, the host API, then the viewer's files.
    /// `embed_status` allows the page to be served with the host status inlined.
    fn respond(&self, request: &mut Request<'_>, caller: &Caller, embed_status: bool) -> Response {
        if request.path.starts_with("/api/") && sent_from_another_site(request) {
            return origin_error();
        }
        match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/api/files/upload") => {
                if !caller.sent_from_page(request) {
                    return origin_error();
                }
                return self.accept_upload(request);
            }
            ("GET", "/api/files/download") => return self.serve_download(request),
            _ => {}
        }
        if request.path.starts_with("/api/") {
            return self.forward_api(request, caller);
        }
        if request.method != "GET" && request.method != "HEAD" {
            return error("That HTTP method is not allowed here.", 405);
        }
        if request.path == web::HUB_PATH {
            // The hub shows the share links and their token: this computer only.
            if !caller.local {
                return error("Not found.", 404);
            }
            return Response::with_type(
                200,
                web::HTML_TYPE,
                web::HUB_PAGE.as_bytes().to_vec(),
                &[("Cache-Control", "no-store")],
            );
        }
        let Some(asset) = web::viewer_asset(&request.path) else {
            return error("Not found.", 404);
        };
        let files = &self.config.web;
        let found = match &asset {
            ViewerAsset::Index => files.page().map(|page| (web::HTML_TYPE, page)),
            ViewerAsset::File(path, mime) => files.file(path).map(|file| (*mime, file)),
        };
        if let Some((mime, body)) = found {
            if asset == ViewerAsset::Index && request.method == "GET" && embed_status {
                if let Some(page) = self.page_with_status(&body, caller) {
                    return Response::with_type(200, mime, page, &[("Cache-Control", "no-store")]);
                }
            }
            return Response::with_type(200, mime, body, &[]);
        }
        if request.path == web::TOUCH_ICON_ALIAS_PATH {
            let png = match &self.config.apple_touch_icon {
                Some(provider) => provider(),
                None => files.apple_touch_icon_png(),
            };
            if let Some(png) = png {
                return Response::with_type(
                    200,
                    "image/png",
                    png,
                    &[("Cache-Control", "public, max-age=86400")],
                );
            }
        }
        error("No such page or file.", 404)
    }

    /// The token gate callers are checked against, captured when the call is built.
    fn token_for(&self, caller: &Caller) -> Option<String> {
        caller.via_gate.then(|| self.gate_settings_now().token)
    }

    /// Reads the JSON body and hands the call to the host.
    fn forward_api(&self, request: &mut Request<'_>, caller: &Caller) -> Response {
        if request.method != "GET" && !caller.sent_from_page(request) {
            return origin_error();
        }
        let gate_token = self.token_for(caller);
        let body = match request.read_body_data(body_limit(&request.path)) {
            Ok(body) => body,
            Err(BodyError::PayloadTooLarge) => {
                return error("The request body is over the size limit.", 413)
            }
            Err(e) => return error(&body_message(&e), 400),
        };
        (self.config.handler)(ApiCall {
            method: request.method.clone(),
            path: request.path.clone(),
            body,
            local: caller.local,
            direct: caller.via_gate,
            gate_token,
            client_ip: caller.address.clone(),
            host_header: Some(caller.host.clone()),
            query: request.query.clone(),
        })
    }

    /// The viewer page with the caller's `/api/status` inlined, when the host answers it.
    fn page_with_status(&self, page: &[u8], caller: &Caller) -> Option<Vec<u8>> {
        let status = (self.config.handler)(ApiCall {
            method: "GET".to_string(),
            path: "/api/status".to_string(),
            body: Vec::new(),
            local: caller.local,
            direct: caller.via_gate,
            gate_token: self.token_for(caller),
            client_ip: caller.address.clone(),
            host_header: Some(caller.host.clone()),
            query: HashMap::new(),
        });
        if status.status != 200 {
            return None;
        }
        web::embed_status_json(page, &status.body)
    }

    fn accept_upload(&self, request: &mut Request<'_>) -> Response {
        let spec = UploadSpec::from_headers(request);
        let target = match (self.config.open_upload)(&spec) {
            Ok(target) => target,
            Err(e) => return error(&e.message, e.status),
        };
        let UploadTarget {
            path,
            file,
            relative_path: stored_as,
            lease,
        } = target;
        // The folder lease is held until the reply is built.
        let _lease = lease;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        // Where the entry lasts; clipboard staging is swept, so it gets none.
        let lasting = (spec.destination != "clipboard" && path.is_absolute())
            .then(|| path.to_string_lossy().into_owned());
        let stored = |size: i64| {
            let mut answer = polter_json::object! {
                "name" => name.as_str(),
                "path" => stored_as.as_str(),
                "destination" => spec.destination.as_str(),
                "size" => size,
            };
            if let Some(lasting) = &lasting {
                answer.insert("absolutePath", lasting.as_str());
            }
            json_response(answer, 200, &[])
        };
        let Some(file) = file.filter(|_| !spec.folder) else {
            // A folder entry has no content; whatever body came with it is read and dropped.
            loop {
                match request.next_body_chunk() {
                    Ok(Some(_)) => {}
                    Ok(None) => return stored(0),
                    Err(e) => return body_error(e),
                }
            }
        };
        let mut writer = UploadWriter::new(file, path.clone());
        let cancel = request.cancel_flag();
        loop {
            let chunk = match request.next_body_chunk() {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(e) => {
                    writer.abort();
                    return body_error(e);
                }
            };
            if self.config.pacer.pace(chunk.len(), Some(&cancel)).is_err() {
                writer.abort();
                return error(CANCELLED_MESSAGE, 500);
            }
            if let Err(e) = writer.write_chunk(&chunk) {
                writer.abort();
                return error(&e.message, e.status);
            }
        }
        match writer.finish() {
            Ok(size) => stored(size),
            Err(e) => error(&e.message, e.status),
        }
    }

    fn serve_download(&self, request: &mut Request<'_>) -> Response {
        let gone = || error("The file has been removed.", 404);
        let offered = request
            .query
            .get("token")
            .filter(|token| !token.is_empty())
            .and_then(|token| (self.config.find_download)(token));
        let Some((path, name)) = offered else {
            return gone();
        };
        let Ok(body) = FileBody::open(&path) else {
            return gone();
        };
        let disposition = format!(
            "attachment; filename=\"{}\"; filename*=UTF-8''{}",
            ascii_filename(&name),
            percent_encode_path(&name)
        );
        Response::new(
            200,
            vec![
                ("content-type".into(), "application/octet-stream".into()),
                ("cache-control".into(), "no-store".into()),
                ("x-frame-options".into(), "DENY".into()),
                ("content-disposition".into(), disposition),
            ],
            Vec::new(),
            Some(body),
        )
    }
}

fn body_error(e: BodyError) -> Response {
    match e {
        BodyError::Framing(status) => error("Invalid HTTP request body.", status),
        other => error(&other.to_string(), 500),
    }
}

/// `polter_direct=<token>; HttpOnly; SameSite=Lax; Path=/`.
pub fn gate_cookie(token: &str) -> String {
    format!("{GATE_COOKIE}={token}; HttpOnly; SameSite=Lax; Path=/")
}

/// Sets the cookie on the page itself, or redirects to the bare path for anything else.
fn bootstrap_response(base: Response, path: &str, token: &str) -> Response {
    let cookie = gate_cookie(token);
    let is_html = base
        .header("content-type")
        .is_some_and(|t| t.to_lowercase().starts_with("text/html"));
    if base.status == 200 && is_html {
        let mut response = base;
        response.set_header("cache-control", "no-store");
        response.set_header("set-cookie", &cookie);
        response.set_header("referrer-policy", "no-referrer");
        return response;
    }
    let raw = if path.is_empty() { "/" } else { path };
    let safe = if raw.starts_with('/') && !raw.starts_with("//") && !raw.contains(['\r', '\n']) {
        raw
    } else {
        "/"
    };
    Response::new(
        302,
        vec![
            ("location".into(), percent_encode_path(safe)),
            ("cache-control".into(), "no-store".into()),
            ("set-cookie".into(), cookie),
            ("x-frame-options".into(), "DENY".into()),
            ("x-content-type-options".into(), "nosniff".into()),
        ],
        Vec::new(),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disposition_names_match_foundation() {
        assert_eq!(ascii_filename("文件 café.png"), "__ caf_.png");
        assert_eq!(ascii_filename("a\"b"), "a_b");
        assert_eq!(ascii_filename("e\u{301}x"), "_x");
        assert_eq!(
            percent_encode_path("文件 café.png"),
            "%E6%96%87%E4%BB%B6%20caf%C3%A9.png"
        );
        assert_eq!(percent_encode_path("/a b/~c"), "/a%20b/~c");
    }

    #[test]
    fn bootstrap_redirect_sanitizes_path() {
        let base = error("Not found.", 404);
        let r = bootstrap_response(base, "//evil", "t");
        assert_eq!(r.status, 302);
        assert_eq!(r.header("location"), Some("/"));
        assert_eq!(
            r.header("set-cookie"),
            Some("polter_direct=t; HttpOnly; SameSite=Lax; Path=/")
        );
        let r = bootstrap_response(error("x", 404), "/a b.js", "t");
        assert_eq!(r.header("location"), Some("/a%20b.js"));
    }
}
