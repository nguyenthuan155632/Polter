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
use polter_net::DirectNetworkConfig;
use polter_transfer::{TransferError, UploadTarget, UploadWriter};

use crate::web::{self, StaticResource, WebAssets};

/// Name of the direct-mode session cookie.
pub const DIRECT_COOKIE_NAME: &str = "polter_direct";
/// Window in which failed passcode attempts are counted.
pub const AUTH_WINDOW: Duration = Duration::from_secs(60);
/// Failed attempts allowed per window and peer.
pub const AUTH_MAX_FAILURES: usize = 5;
/// Reply when the pacer is cancelled mid-upload.
pub const CANCELLED_MESSAGE: &str = "The operation couldn’t be completed.";

/// An API request handed to the host.
#[derive(Debug, Clone, Default)]
pub struct HostRequest {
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
    pub direct_token: Option<String>,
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
    /// `X-Relative-Path`.
    pub relative_path: Option<String>,
    /// `X-Transfer-Id`.
    pub transfer_id: Option<String>,
    /// `X-Entry-Type: directory`.
    pub is_directory: bool,
    /// `X-Destination-Path`.
    pub destination_path: Option<String>,
}

/// Answers API requests.
pub type HostHandler = Arc<dyn Fn(HostRequest) -> Response + Send + Sync>;
/// Creates an upload target.
pub type UploadCreator =
    Arc<dyn Fn(&UploadSpec) -> Result<UploadTarget, TransferError> + Send + Sync>;
/// Finds a download by token: file path and the name offered to the viewer.
pub type DownloadLookup = Arc<dyn Fn(&str) -> Option<(PathBuf, String)> + Send + Sync>;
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
    pub create_upload: UploadCreator,
    /// Download lookup.
    pub download_lookup: DownloadLookup,
    /// Touch-icon override; the page's icon file otherwise.
    pub apple_touch_icon: Option<IconProvider>,
    /// Shared pacer.
    pub pacer: Arc<TransferPacer>,
}

struct DirectListener {
    server: Server,
    thread: Option<JoinHandle<()>>,
}

impl DirectListener {
    fn stop(mut self) {
        self.server.stop();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[derive(Default)]
struct DirectState {
    config: DirectNetworkConfig,
    failures: HashMap<String, Vec<Instant>>,
}

struct Inner {
    config: ServerConfig,
    listener: Server,
    remote_origin: Mutex<Option<String>>,
    direct: Mutex<DirectState>,
    direct_listener: Mutex<Option<DirectListener>>,
    configure: Mutex<()>,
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
/// and each `"` becomes `_`.
pub fn ascii_fallback(name: &str) -> String {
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
        out.push(if c.is_ascii() && c != '"' { c } else { '_' });
    }
    out
}

fn header<'a>(request: &'a Request<'_>, name: &str) -> Option<&'a str> {
    request.headers.get(name).map(String::as_str)
}

fn origin_matches(actual: Option<&str>, expected: &str) -> bool {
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
                remote_origin: Mutex::new(None),
                direct: Mutex::new(DirectState::default()),
                direct_listener: Mutex::new(None),
                configure: Mutex::new(()),
            }),
        }
    }

    /// Sets the Tailscale Serve URL whose host may reach the loopback listener.
    pub fn set_remote_url(&self, url: Option<&str>) {
        *lock(&self.inner.remote_origin) = url.map(str::to_string);
    }

    /// Blocks until the loopback listener is up.
    pub fn wait_until_listening(&self) -> Result<(), ServerError> {
        self.inner.listener.wait_until_listening()
    }

    /// Bound loopback port.
    pub fn listening_port(&self) -> Option<u16> {
        self.inner.listener.listening_port()
    }

    /// Serves the loopback listener on the calling thread until [`HostServer::stop`].
    pub fn run(&self) -> Result<(), ServerError> {
        let inner = self.inner.clone();
        self.inner
            .listener
            .run(move |request| inner.loopback_response(request))
    }

    /// Stops both listeners.
    pub fn stop(&self) {
        {
            let _guard = lock(&self.inner.configure);
            lock(&self.inner.direct).config.enabled = false;
            if let Some(listener) = lock(&self.inner.direct_listener).take() {
                listener.stop();
            }
        }
        self.inner.listener.stop();
    }

    /// Port of the direct listener while it runs.
    pub fn direct_port(&self) -> Option<u16> {
        lock(&self.inner.direct_listener)
            .as_ref()
            .and_then(|l| l.server.listening_port())
    }

    /// Applies a direct configuration: stops the listener when disabled, keeps it when only the
    /// token changed, otherwise starts the new listener before stopping the old one. A port
    /// that cannot be bound fails and leaves the previous state untouched.
    pub fn configure_direct(&self, config: &DirectNetworkConfig) -> Result<(), ServerError> {
        let _guard = lock(&self.inner.configure);
        if !config.enabled {
            {
                let mut d = lock(&self.inner.direct);
                d.config = config.clone();
                d.failures.clear();
            }
            if let Some(listener) = lock(&self.inner.direct_listener).take() {
                listener.stop();
            }
            return Ok(());
        }
        let alive = lock(&self.inner.direct_listener)
            .as_ref()
            .is_some_and(|l| l.server.listening_port().is_some());
        let needs_restart = !alive || lock(&self.inner.direct).config.port != config.port;
        if !needs_restart {
            let mut d = lock(&self.inner.direct);
            d.config = config.clone();
            d.failures.clear();
            return Ok(());
        }
        let server = Server::new(
            "0.0.0.0",
            config.port,
            true,
            self.inner.config.pacer.clone(),
        );
        let run_server = server.clone();
        let inner = Arc::downgrade(&self.inner);
        let thread = std::thread::Builder::new()
            .name("direct-http".to_string())
            .spawn(move || {
                let result = run_server.run(move |request| match inner.upgrade() {
                    Some(inner) => inner.direct_response(request),
                    None => error("Direct Network is disabled.", 403),
                });
                if let Err(e) = result {
                    if e != ServerError::Cancelled {
                        eprintln!("{APP_NAME} Direct HTTP: {e}");
                    }
                }
            })
            .map_err(ServerError::from)?;
        if let Err(e) = server.wait_until_listening() {
            server.stop();
            let _ = thread.join();
            return Err(e);
        }
        let old = lock(&self.inner.direct_listener).replace(DirectListener {
            server,
            thread: Some(thread),
        });
        {
            let mut d = lock(&self.inner.direct);
            d.config = config.clone();
            d.failures.clear();
        }
        if let Some(old) = old {
            old.stop();
        }
        Ok(())
    }
}

impl Inner {
    // MARK: Loopback and Tailscale Serve

    fn loopback_response(&self, request: &mut Request<'_>) -> Response {
        let funnel = request.headers.contains_key("tailscale-funnel-request");
        let Some(host) = request.headers.get("host").cloned().filter(|_| !funnel) else {
            return error("Private connection required.", 403);
        };
        let forwarded = request.headers.get("x-forwarded-for").cloned();
        let local_authority = self
            .listener
            .listening_port()
            .map(|p| format!("127.0.0.1:{p}"));
        let local = Some(&host) == local_authority.as_ref() && forwarded.is_none();
        let origin = format!("{}{host}", if local { "http://" } else { "https://" });
        let remote = lock(&self.remote_origin).clone();
        if !(local || (Some(&origin) == remote.as_ref() && forwarded.is_some())) {
            return error("Unknown host.", 403);
        }
        let client_ip = forwarded.as_deref().and_then(|v| {
            v.split(',')
                .rfind(|p| !p.is_empty())
                .map(|p| p.trim_matches([' ', '\t']).to_string())
        });
        self.response(request, local, false, &origin, client_ip, Some(host), true)
    }

    // MARK: Direct network

    fn direct_snapshot(&self) -> DirectNetworkConfig {
        lock(&self.direct).config.clone()
    }

    fn direct_response(&self, request: &mut Request<'_>) -> Response {
        let config = self.direct_snapshot();
        if !config.enabled || config.token.is_empty() {
            return error("Direct Network is disabled.", 403);
        }
        let funnel = request.headers.contains_key("tailscale-funnel-request");
        let Some(host) = request
            .headers
            .get("host")
            .cloned()
            .filter(|h| !funnel && !h.is_empty())
        else {
            return error("Direct connection required.", 403);
        };
        let origin = format!("http://{host}");
        let peer_ip = request.client_ip.clone();

        if request.method == "GET" && !request.path.starts_with("/api/") {
            if let Some(query_token) = request
                .query
                .get("token")
                .filter(|t| !t.is_empty())
                .cloned()
            {
                if self.is_rate_limited(&peer_ip) {
                    return auth_error("Too many failed attempts. Try again in a minute.", 429);
                }
                if DirectNetworkConfig::constant_time_equal(&query_token, &config.token) {
                    lock(&self.direct).failures.remove(&peer_ip);
                    let base = self.response(
                        request,
                        false,
                        true,
                        &origin,
                        Some(peer_ip.clone()),
                        Some(host.clone()),
                        true,
                    );
                    let path = request.path.clone();
                    return bootstrap_response(base, &path, &config.token);
                }
                self.record_auth_failure(&peer_ip);
            }
        }

        if request.path == "/api/auth" && request.method == "POST" {
            if !origin_matches(header(request, "origin"), &origin) {
                return origin_error();
            }
            return self.handle_direct_auth(request, &peer_ip);
        }

        let authenticated = self.is_direct_authenticated(request);
        if request.path.starts_with("/api/") && !authenticated {
            return auth_error("Authentication required.", 401);
        }
        self.response(
            request,
            false,
            true,
            &origin,
            Some(peer_ip),
            Some(host),
            authenticated,
        )
    }

    fn is_rate_limited(&self, peer: &str) -> bool {
        let now = Instant::now();
        let mut d = lock(&self.direct);
        let recent: Vec<Instant> = d
            .failures
            .get(peer)
            .map(|v| {
                v.iter()
                    .copied()
                    .filter(|t| now.duration_since(*t) < AUTH_WINDOW)
                    .collect()
            })
            .unwrap_or_default();
        if recent.len() >= AUTH_MAX_FAILURES {
            d.failures.insert(peer.to_string(), recent);
            return true;
        }
        if recent.is_empty() {
            d.failures.remove(peer);
        } else {
            d.failures.insert(peer.to_string(), recent);
        }
        false
    }

    fn record_auth_failure(&self, peer: &str) {
        let now = Instant::now();
        let mut d = lock(&self.direct);
        let mut recent: Vec<Instant> = d
            .failures
            .get(peer)
            .map(|v| {
                v.iter()
                    .copied()
                    .filter(|t| now.duration_since(*t) < AUTH_WINDOW)
                    .collect()
            })
            .unwrap_or_default();
        recent.push(now);
        d.failures.insert(peer.to_string(), recent);
    }

    fn handle_direct_auth(&self, request: &mut Request<'_>, peer: &str) -> Response {
        if self.is_rate_limited(peer) {
            return auth_error("Too many failed attempts. Try again in a minute.", 429);
        }
        let body = match request.read_body_data(4096) {
            Ok(body) => body,
            Err(BodyError::PayloadTooLarge) => return auth_error("Request body too large.", 413),
            Err(_) => return auth_error("Enter the passcode to connect.", 400),
        };
        let config = self.direct_snapshot();
        if !config.enabled {
            return auth_error("Direct access has expired.", 401);
        }
        let Some(token) =
            polter_json::parse_object(&body).and_then(|d| d.str("token").map(str::to_string))
        else {
            return auth_error("Enter the passcode to connect.", 400);
        };
        if self.is_rate_limited(peer) {
            return auth_error("Too many failed attempts. Try again in a minute.", 429);
        }
        let candidate = token.trim();
        if !DirectNetworkConfig::constant_time_equal(candidate, &config.token) {
            self.record_auth_failure(peer);
            return auth_error("Incorrect passcode.", 401);
        }
        lock(&self.direct).failures.remove(peer);
        let cookie = direct_cookie(&config.token);
        json_response(
            polter_json::object! { "ok" => true },
            200,
            &[("Set-Cookie", cookie.as_str())],
        )
    }

    fn is_direct_authenticated(&self, request: &Request<'_>) -> bool {
        let token = self.direct_snapshot().token;
        if token.is_empty() {
            return false;
        }
        let Some(cookies) = request.headers.get("cookie") else {
            return false;
        };
        for part in cookies.split(';') {
            let trimmed = part.trim_matches([' ', '\t']);
            let Some((name, value)) = trimmed.split_once('=') else {
                continue;
            };
            if name == DIRECT_COOKIE_NAME {
                return DirectNetworkConfig::constant_time_equal(value, &token);
            }
        }
        false
    }

    // MARK: Shared routes

    #[allow(clippy::too_many_arguments)]
    fn response(
        &self,
        request: &mut Request<'_>,
        local: bool,
        direct: bool,
        origin: &str,
        client_ip: Option<String>,
        host_header: Option<String>,
        inline_status: bool,
    ) -> Response {
        if request.path == "/api/files/upload" && request.method == "POST" {
            if !origin_matches(header(request, "origin"), origin) {
                return origin_error();
            }
            return self.handle_file_upload(request);
        }
        if request.path == "/api/files/download" && request.method == "GET" {
            return self.handle_file_download(request);
        }
        let direct_token = if direct {
            Some(self.direct_snapshot().token)
        } else {
            None
        };
        if request.path.starts_with("/api/") {
            if request.method != "GET" && !origin_matches(header(request, "origin"), origin) {
                return origin_error();
            }
            // JSON can encode each clipboard byte as a six-byte Unicode escape.
            let max = if request.path == "/api/clipboard" {
                12 * 1024 * 1024 + 4096
            } else {
                512 * 1024
            };
            let body = match request.read_body_data(max) {
                Ok(body) => body,
                Err(BodyError::PayloadTooLarge) => return error("Request body too large.", 413),
                Err(e) => return error(&body_message(&e), 400),
            };
            let input = HostRequest {
                method: request.method.clone(),
                path: request.path.clone(),
                body,
                local,
                direct,
                direct_token,
                client_ip,
                host_header,
                query: request.query.clone(),
            };
            return (self.config.handler)(input);
        }

        if request.method != "GET" && request.method != "HEAD" {
            return error("Method not supported.", 405);
        }
        let Some(resource) = web::static_resource(&request.path) else {
            return error("Not found.", 404);
        };
        let found = match &resource {
            StaticResource::Index => self
                .config
                .web
                .index
                .as_ref()
                .map(|b| (web::HTML_TYPE, b.to_vec())),
            StaticResource::File(path, mime) => self
                .config
                .web
                .files
                .get(path)
                .map(|f| (*mime, f.bytes.to_vec())),
        };
        if let Some((mime, body)) = found {
            if resource == StaticResource::Index && request.method == "GET" && inline_status {
                let status = (self.config.handler)(HostRequest {
                    method: "GET".to_string(),
                    path: "/api/status".to_string(),
                    body: Vec::new(),
                    local,
                    direct,
                    direct_token,
                    client_ip,
                    host_header,
                    query: HashMap::new(),
                });
                if status.status == 200 {
                    if let Some(inlined) = web::inline_status_html(&body, &status.body) {
                        return Response::with_type(
                            200,
                            mime,
                            inlined,
                            &[("Cache-Control", "no-store")],
                        );
                    }
                }
            }
            return Response::with_type(200, mime, body, &[]);
        }
        if request.path == web::TOUCH_ICON_ALIAS_PATH {
            let png = match &self.config.apple_touch_icon {
                Some(provider) => provider(),
                None => self.config.web.apple_touch_icon_png(),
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
        error("Web resource not found.", 404)
    }

    fn handle_file_upload(&self, request: &mut Request<'_>) -> Response {
        let spec = UploadSpec {
            filename: header(request, "x-filename").unwrap_or("file").to_string(),
            relative_path: header(request, "x-relative-path").map(str::to_string),
            transfer_id: header(request, "x-transfer-id").map(str::to_string),
            is_directory: header(request, "x-entry-type").unwrap_or("").to_lowercase()
                == "directory",
            destination: header(request, "x-destination")
                .unwrap_or("downloads")
                .to_lowercase(),
            destination_path: header(request, "x-destination-path").map(str::to_string),
        };
        let target = match (self.config.create_upload)(&spec) {
            Ok(target) => target,
            Err(e) => return error(&e.message, e.status),
        };
        let UploadTarget {
            path,
            file,
            relative_path,
            lease,
        } = target;
        // The folder lease is held until the reply is built.
        let _lease = lease;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let reply = |size: i64| {
            json_response(
                polter_json::object! {
                    "name" => name.as_str(),
                    "path" => relative_path.as_str(),
                    "destination" => spec.destination.as_str(),
                    "size" => size,
                },
                200,
                &[],
            )
        };
        let file = match file {
            Some(file) if !spec.is_directory => file,
            _ => {
                loop {
                    match request.next_body_chunk() {
                        Ok(Some(_)) => {}
                        Ok(None) => break,
                        Err(e) => return body_error(e),
                    }
                }
                return reply(0);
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
            Ok(size) => reply(size),
            Err(e) => error(&e.message, e.status),
        }
    }

    fn handle_file_download(&self, request: &mut Request<'_>) -> Response {
        let entry = request
            .query
            .get("token")
            .filter(|t| !t.is_empty())
            .and_then(|t| (self.config.download_lookup)(t));
        let Some((path, name)) = entry else {
            return error("File is no longer available.", 404);
        };
        let Ok(body) = FileBody::open(&path) else {
            return error("File is no longer available.", 404);
        };
        let disposition = format!(
            "attachment; filename=\"{}\"; filename*=UTF-8''{}",
            ascii_fallback(&name),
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
pub fn direct_cookie(token: &str) -> String {
    format!("{DIRECT_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/")
}

/// Sets the cookie on the page itself, or redirects to the bare path for anything else.
fn bootstrap_response(base: Response, path: &str, token: &str) -> Response {
    let cookie = direct_cookie(token);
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
        assert_eq!(ascii_fallback("文件 café.png"), "__ caf_.png");
        assert_eq!(ascii_fallback("a\"b"), "a_b");
        assert_eq!(ascii_fallback("e\u{301}x"), "_x");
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
