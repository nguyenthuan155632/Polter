//! Shared test fixtures: a raw HTTP/1.1 client, a server with a fixture handler, and a host
//! wired to test doubles (private pasteboard, fake displays, no Tailscale, fixed permissions).
#![allow(dead_code)]

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use polter_app::host::{Host, HostSystem};
use polter_app::main_thread::{Displays, MainServices, ThreadMain};
use polter_app::server::{ApiCall, HostServer, ServerConfig, UploadSpec};
use polter_app::transports::UnavailableBackend;
use polter_app::web::{WebAssets, WebFile};
use polter_http::{Response, TransferPacer};
use polter_json::Object;
use polter_platform::{DisplayRow, SystemError};
use polter_transfer::{
    ClipboardSync, DropResult, DropTargetResult, PlatformTransfer, UploadRequest,
};

pub const INDEX: &[u8] = b"<!doctype html><title>HTTP contract fixture</title>";
pub const SECRET: &str = "contract-test-passcode";

pub fn payload(size: usize) -> Vec<u8> {
    let pattern: Vec<u8> = (0..65536u32)
        .map(|i| (i.wrapping_mul(31).wrapping_add(i / 251)) as u8)
        .collect();
    let mut data = Vec::with_capacity(size);
    while data.len() < size {
        let take = pattern.len().min(size - data.len());
        data.extend_from_slice(&pattern[..take]);
    }
    data
}

/// FNV-1a digest of a body: a small checksum for comparing what was sent with what arrived.
pub fn digest(data: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

pub fn temp_dir(tag: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "polter-app-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("uploads")).unwrap();
    dir
}

/// A free TCP port (released before returning).
pub fn unused_port() -> u16 {
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// The fixture's static files: one small file per served content type.
pub fn fixture_web() -> WebAssets {
    let mut files = HashMap::new();
    for (name, mime) in [
        ("app.js", "text/javascript"),
        ("style.css", "text/css"),
        ("image.webp", "image/webp"),
        ("icon.png", "image/png"),
        ("icon.svg", "image/svg+xml"),
        ("app.webmanifest", "application/manifest+json"),
    ] {
        files.insert(
            format!("/{name}"),
            WebFile {
                mime,
                bytes: Cow::Owned(format!("fixture:{name}").into_bytes()),
            },
        );
    }
    WebAssets {
        index: Some(Cow::Borrowed(INDEX)),
        files,
        apple_touch_icon: None,
        folder: None,
    }
}

fn json_string(s: &str) -> String {
    let mut out = String::new();
    polter_http::push_json_string(&mut out, s);
    out
}

/// Echoes what the server handed over, so a test can check how a request was routed.
pub fn echo_handler(request: ApiCall) -> Response {
    let body = format!(
        "{{\"method\":{},\"path\":{},\"size\":{},\"sha256\":\"{}\",\"local\":{},\"direct\":{},\"clientIP\":{},\"host\":{},\"token\":{}}}",
        json_string(&request.method),
        json_string(&request.path),
        request.body.len(),
        digest(&request.body),
        request.local,
        request.direct,
        json_string(request.client_ip.as_deref().unwrap_or("")),
        json_string(request.host_header.as_deref().unwrap_or("")),
        json_string(request.gate_token.as_deref().unwrap_or("")),
    );
    Response::with_type(200, "application/json", body.into_bytes(), &[])
}

pub struct ServerFixture {
    pub root: PathBuf,
    pub server: HostServer,
    pub port: u16,
    thread: Option<JoinHandle<()>>,
}

impl ServerFixture {
    /// The default fixture: echo handler, uploads into `uploads/` (except `folder`), and the
    /// `known` download token for `download.bin` named "文件 café.png".
    pub fn start(tag: &str) -> ServerFixture {
        Self::build(tag, None, Arc::new(TransferPacer::new()))
    }

    pub fn build(tag: &str, icon: Option<Vec<u8>>, pacer: Arc<TransferPacer>) -> ServerFixture {
        Self::build_with(tag, icon, pacer, Arc::new(echo_handler))
    }

    /// [`Self::start`] handing API calls to `handler`.
    pub fn serving(tag: &str, handler: polter_app::server::HostHandler) -> ServerFixture {
        Self::build_with(tag, None, Arc::new(TransferPacer::new()), handler)
    }

    pub fn build_with(
        tag: &str,
        icon: Option<Vec<u8>>,
        pacer: Arc<TransferPacer>,
        handler: polter_app::server::HostHandler,
    ) -> ServerFixture {
        let root = temp_dir(tag);
        fs::write(root.join("Info.plist"), b"private parent resource").unwrap();
        let uploads = root.join("uploads");
        let download = root.join("download.bin");
        let transfer = PlatformTransfer::with_clipboard_dir(root.join("clipboard"));
        let server = HostServer::new(ServerConfig {
            port: 0,
            web: Arc::new(fixture_web()),
            handler,
            open_upload: Arc::new(move |spec: &UploadSpec| {
                let mut req = UploadRequest::new(&spec.filename, &spec.destination);
                req.relative_path = spec.subpath.as_deref();
                req.transfer_id = spec.batch.as_deref();
                req.is_directory = spec.folder;
                req.destination_path = spec.target_dir.as_deref();
                if spec.destination != "folder" {
                    req.base_directory_override = Some(&uploads);
                }
                transfer.open_leased_upload(&req)
            }),
            find_download: Arc::new(move |token| {
                (token == "known").then(|| (download.clone(), "文件 café.png".to_string()))
            }),
            apple_touch_icon: icon
                .map(|png| Arc::new(move || Some(png.clone())) as polter_app::server::IconProvider),
            pacer,
        });
        let runner = server.clone();
        let thread = std::thread::spawn(move || {
            let _ = runner.run();
        });
        server.wait_until_ready().unwrap();
        let port = server.bound_port().unwrap();
        ServerFixture {
            root,
            server,
            port,
            thread: Some(thread),
        }
    }

    pub fn authority(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    pub fn origin(&self) -> String {
        format!("http://{}", self.authority())
    }

    pub fn uploads(&self) -> PathBuf {
        self.root.join("uploads")
    }

    pub fn request(
        &self,
        path: &str,
        method: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> WireResponse {
        request_on(self.port, path, method, headers, body).unwrap()
    }

    pub fn get(&self, path: &str) -> WireResponse {
        self.request(path, "GET", &[], b"")
    }

    pub fn direct(&self, port: u16) {
        self.direct_with(port, SECRET).unwrap();
    }

    pub fn direct_with(&self, port: u16, token: &str) -> Result<(), polter_http::ServerError> {
        self.server.apply_gate(&polter_net::LanAccess {
            enabled: true,
            port,
            token: token.to_string(),
        })
    }

    pub fn stop(&mut self) {
        self.server.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for ServerFixture {
    fn drop(&mut self) {
        self.stop();
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub fn request_on(
    port: u16,
    path: &str,
    method: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> io::Result<WireResponse> {
    let mut client = Client::connect(port)?;
    let mut fields: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    if !fields.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
        fields.push(("Host".into(), format!("127.0.0.1:{port}")));
    }
    if !fields
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-length"))
    {
        fields.push(("Content-Length".into(), body.len().to_string()));
    }
    let mut head = format!("{method} {path} HTTP/1.1\r\n");
    for (k, v) in &fields {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    client.write(head.as_bytes())?;
    client.write(body)?;
    client.response(method == "HEAD")
}

#[derive(Debug)]
pub struct WireResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub header_order: Vec<String>,
    pub body: Vec<u8>,
}

impl WireResponse {
    pub fn json(&self) -> Object {
        polter_json::parse_object(&self.body).unwrap_or_default()
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// HTTP client over a plain socket that speaks only HTTP/1.1 wire bytes.
pub struct Client {
    pub stream: TcpStream,
    buffer: Vec<u8>,
}

#[cfg(unix)]
#[repr(C)]
struct Linger {
    l_onoff: i32,
    l_linger: i32,
}

#[cfg(unix)]
extern "C" {
    fn setsockopt(fd: i32, level: i32, name: i32, value: *const Linger, len: u32) -> i32;
}

#[cfg(unix)]
const SOL_SOCKET: i32 = 0xffff;
#[cfg(unix)]
const SO_LINGER: i32 = 0x0080;

impl Client {
    pub fn connect(port: u16) -> io::Result<Client> {
        let stream = TcpStream::connect(("127.0.0.1", port))?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        Ok(Client {
            stream,
            buffer: Vec::new(),
        })
    }

    pub fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.stream.write_all(data)
    }

    pub fn write_str(&mut self, data: &str) -> io::Result<()> {
        self.stream.write_all(data.as_bytes())
    }

    /// Closes the socket; `reset` aborts it with an RST (Unix only).
    pub fn close(self, reset: bool) {
        #[cfg(not(unix))]
        let _ = reset;
        #[cfg(unix)]
        if reset {
            let option = Linger {
                l_onoff: 1,
                l_linger: 0,
            };
            // SAFETY: the fd is open for the lifetime of `self.stream`; `option` outlives the
            // call and its size is passed exactly.
            unsafe {
                setsockopt(
                    self.stream.as_raw_fd(),
                    SOL_SOCKET,
                    SO_LINGER,
                    &option,
                    std::mem::size_of::<Linger>() as u32,
                );
            }
        }
    }

    pub fn readable(&mut self, milliseconds: u64) -> bool {
        if !self.buffer.is_empty() {
            return true;
        }
        let _ = self
            .stream
            .set_read_timeout(Some(Duration::from_millis(milliseconds.max(1))));
        let mut probe = [0u8; 1];
        let ready = self.stream.peek(&mut probe).is_ok();
        let _ = self.stream.set_read_timeout(Some(Duration::from_secs(10)));
        ready
    }

    fn receive(&mut self) -> io::Result<()> {
        let mut bytes = vec![0u8; 64 * 1024];
        let count = self.stream.read(&mut bytes)?;
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connection closed",
            ));
        }
        self.buffer.extend_from_slice(&bytes[..count]);
        Ok(())
    }

    fn take(&mut self, count: usize) -> io::Result<Vec<u8>> {
        while self.buffer.len() < count {
            self.receive()?;
        }
        Ok(self.buffer.drain(..count).collect())
    }

    fn line(&mut self) -> io::Result<String> {
        loop {
            if let Some(i) = self.buffer.windows(2).position(|w| w == b"\r\n") {
                let line = String::from_utf8_lossy(&self.buffer[..i]).into_owned();
                self.buffer.drain(..i + 2);
                return Ok(line);
            }
            self.receive()?;
        }
    }

    pub fn response(&mut self, head: bool) -> io::Result<WireResponse> {
        let status_line = self.line()?;
        let status: u16 = status_line
            .split(' ')
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, status_line.clone()))?;
        let mut headers = HashMap::new();
        let mut header_order = Vec::new();
        loop {
            let line = self.line()?;
            if line.is_empty() {
                break;
            }
            let colon = line
                .find(':')
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid header"))?;
            let name = line[..colon].to_lowercase();
            header_order.push(name.clone());
            headers.insert(name, line[colon + 1..].trim().to_string());
        }
        let mut body = Vec::new();
        if !head && status >= 200 && status != 204 && status != 304 {
            let length: usize = headers
                .get("content-length")
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no framing"))?;
            body = self.take(length)?;
        }
        Ok(WireResponse {
            status,
            headers,
            header_order,
            body,
        })
    }
}

/// Waits up to a second for `f` to hold.
pub fn eventually(mut f: impl FnMut() -> bool) -> bool {
    for _ in 0..100 {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    f()
}

// MARK: Host doubles

/// Displays double: one main display, plus a virtual one once created.
#[derive(Default)]
pub struct FakeDisplays {
    pub virtual_size: Option<(i64, i64, bool)>,
    pub calls: Arc<Mutex<Vec<String>>>,
}

fn row(id: &str, name: &str, w: i64, h: i64, scale: i64, primary: bool, virt: bool) -> DisplayRow {
    DisplayRow {
        id: id.to_string(),
        name: name.to_string(),
        width: w,
        height: h,
        native_width: w * scale,
        native_height: h * scale,
        hz: 60.0,
        primary,
        synthetic: virt,
        restorable: false,
        modes: None,
    }
}

impl Displays for FakeDisplays {
    fn list(&self) -> Vec<DisplayRow> {
        let mut rows = vec![row("main-1", "Built-in Display", 1512, 982, 2, true, false)];
        if let Some((w, h, hi)) = self.virtual_size {
            rows.push(row(
                "virt-9",
                "Virtual Display",
                w,
                h,
                if hi { 2 } else { 1 },
                false,
                true,
            ));
        }
        rows
    }
    fn resolve(&self, id: &str) -> Option<u32> {
        match id {
            "main" | "main-1" | "1" => Some(1),
            "virtual" | "virt-9" | "9" if self.virtual_size.is_some() => Some(9),
            _ => None,
        }
    }
    fn row(&self, id: u32) -> Option<DisplayRow> {
        let wanted = if id == 1 { "main-1" } else { "virt-9" };
        self.list().into_iter().find(|r| r.id == wanted)
    }
    fn ensure_virtual(&mut self, width: i64, height: i64, retina: bool) -> Result<(), SystemError> {
        if width < 640 {
            return Err(SystemError::new("Unsupported virtual display size.", 400));
        }
        self.virtual_size = Some((width, height, retina));
        self.calls
            .lock()
            .unwrap()
            .push(format!("ensure_virtual {width}x{height} {retina}"));
        Ok(())
    }
    fn match_mode(
        &mut self,
        id: u32,
        width: i64,
        height: i64,
        retina: bool,
    ) -> Result<(), SystemError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("match {id} {width}x{height} {retina}"));
        Ok(())
    }
    fn revert_mode(&mut self, id: u32) -> Result<(), SystemError> {
        self.calls.lock().unwrap().push(format!("restore {id}"));
        Ok(())
    }
    fn drop_virtual(&mut self) -> Result<(), SystemError> {
        self.virtual_size = None;
        self.calls.lock().unwrap().push("drop_virtual".into());
        Ok(())
    }
    fn revive_virtual(&mut self) -> Result<(), SystemError> {
        Ok(())
    }
    fn revert_physical(&mut self) {
        self.calls.lock().unwrap().push("restore_physical".into());
    }
}

pub struct HostFixture {
    pub root: PathBuf,
    pub host: Arc<Host>,
    pub display_calls: Arc<Mutex<Vec<String>>>,
    pub probes: Arc<Mutex<Vec<(f64, f64, u32)>>>,
    /// Start at login as the fixture's switch keeps it: on or off, and why it cannot change.
    pub login: Arc<Mutex<(bool, Option<String>)>>,
}

impl Drop for HostFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// A host on test doubles: settings in a temp folder, a private pasteboard on a stand-in main
/// thread, fake displays and drop probe, no Tailscale access, no media backend.
pub fn host_fixture(tag: &str) -> HostFixture {
    host_fixture_with(tag, None)
}

/// [`host_fixture`] sharing windows from `windows`.
pub fn host_fixture_with(
    tag: &str,
    windows: Option<Arc<dyn polter_app::window::WindowSystem>>,
) -> HostFixture {
    host_fixture_stills(tag, windows, None, true)
}

/// [`host_fixture_with`] taking window stills with `stills`, Screen Recording granted or not.
pub fn host_fixture_stills(
    tag: &str,
    windows: Option<Arc<dyn polter_app::window::WindowSystem>>,
    stills: Option<Arc<dyn polter_app::thumbnail::StillCamera>>,
    screen_recording: bool,
) -> HostFixture {
    let fake = |calls| -> Box<dyn Displays> {
        Box::new(FakeDisplays {
            virtual_size: None,
            calls,
        })
    };
    host_fixture_on(
        tag,
        windows,
        stills,
        screen_recording,
        fake,
        Arc::new(UnavailableBackend::new()),
    )
}

/// [`host_fixture_stills`] with the displays `displays` makes (on the stand-in main thread,
/// given the log of display calls) and media sessions from `backend`.
pub fn host_fixture_on(
    tag: &str,
    windows: Option<Arc<dyn polter_app::window::WindowSystem>>,
    stills: Option<Arc<dyn polter_app::thumbnail::StillCamera>>,
    screen_recording: bool,
    displays: impl FnOnce(Arc<Mutex<Vec<String>>>) -> Box<dyn Displays> + Send + 'static,
    backend: Arc<dyn polter_media::MediaTransportBackend>,
) -> HostFixture {
    host_fixture_full(
        tag,
        windows,
        stills,
        screen_recording,
        displays,
        backend,
        None,
    )
}

/// [`host_fixture`] whose privacy screen blacks out `blackout`.
pub fn host_fixture_blackout(
    tag: &str,
    blackout: Arc<dyn polter_app::privacy::Blackout>,
) -> HostFixture {
    let fake = |calls| -> Box<dyn Displays> {
        Box::new(FakeDisplays {
            virtual_size: None,
            calls,
        })
    };
    host_fixture_full(
        tag,
        None,
        None,
        true,
        fake,
        Arc::new(UnavailableBackend::new()),
        Some(blackout),
    )
}

fn host_fixture_full(
    tag: &str,
    windows: Option<Arc<dyn polter_app::window::WindowSystem>>,
    stills: Option<Arc<dyn polter_app::thumbnail::StillCamera>>,
    screen_recording: bool,
    displays: impl FnOnce(Arc<Mutex<Vec<String>>>) -> Box<dyn Displays> + Send + 'static,
    backend: Arc<dyn polter_media::MediaTransportBackend>,
    blackout: Option<Arc<dyn polter_app::privacy::Blackout>>,
) -> HostFixture {
    let root = temp_dir(tag);
    let clipboard_dir = root.join("clipboard");
    let transfer = PlatformTransfer::with_clipboard_dir(clipboard_dir);
    let display_calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let calls = display_calls.clone();
    let main_transfer = transfer.clone();
    let main = ThreadMain::start(move || {
        // A private pasteboard on macOS; on Linux the tests run without a desktop, so the
        // clipboard is simply unavailable.
        #[cfg(target_os = "macos")]
        let clipboard = {
            let pb = polter_transfer::clipboard::unique_pasteboard();
            ClipboardSync::with_pasteboard(main_transfer, pb)
        };
        #[cfg(target_os = "linux")]
        let clipboard = ClipboardSync::new(main_transfer);
        MainServices {
            clipboard,
            displays: RefCell::new(displays(calls)),
        }
    });
    let probes: Arc<Mutex<Vec<(f64, f64, u32)>>> = Arc::default();
    let probe_log = probes.clone();
    let login: Arc<Mutex<(bool, Option<String>)>> = Arc::default();
    let (login_read, login_problem, login_set) = (login.clone(), login.clone(), login.clone());
    let system = HostSystem {
        settings_path: root.join("settings.json"),
        version: "9.9.9".into(),
        mac_name: Arc::new(|| "Test Mac".to_string()),
        mac_kind: "desktop".into(),
        permissions: Arc::new(move || (screen_recording, false)),
        starts_at_login: Arc::new(move || login_read.lock().unwrap().0),
        login_switch: Some(polter_app::host::LoginSwitch {
            problem: Arc::new(move || login_problem.lock().unwrap().1.clone()),
            set: Arc::new(move |on| {
                login_set.lock().unwrap().0 = on;
                Ok(())
            }),
        }),
        unlock_helper: Arc::new(|| false),
        rouse_display: Arc::new(|| {}),
        lan_interfaces: Arc::new(Vec::new),
        gate_addresses: Arc::new(|| {
            vec![polter_net::LanEndpoint {
                name: "en0".into(),
                address: "192.168.1.10".into(),
                label: "Wi-Fi · 192.168.1.10".into(),
            }]
        }),
        main_display_id: Arc::new(|| 1),
        probe: Arc::new(move |x, y, d| {
            probe_log.lock().unwrap().push((x, y, d));
            DropTargetResult::new("desktop", "Desktop")
        }),
        paste_into: Arc::new(|_, _, _| false),
        drop_files: Arc::new(
            |_files: &[PathBuf], _x, _y, _d, _fallback: &mut dyn FnMut() -> bool| {
                DropResult::default()
            },
        ),
        host_report: Arc::new(Object::new),
        windows,
        stills,
        blackout,
    };
    let host = Host::new(
        system,
        main,
        transfer,
        backend,
        Arc::new(polter_app::host::AppEngineHooks),
    );
    HostFixture {
        root,
        host,
        display_calls,
        probes,
        login,
    }
}

pub fn host_request(method: &str, path: &str, body: &str) -> ApiCall {
    ApiCall {
        method: method.to_string(),
        path: path.to_string(),
        body: body.as_bytes().to_vec(),
        local: true,
        direct: false,
        gate_token: None,
        client_ip: None,
        host_header: Some("127.0.0.1:17581".into()),
        query: HashMap::new(),
    }
}

pub fn body_json(response: &Response) -> Object {
    polter_json::parse_object(&response.body).unwrap_or_default()
}
