//! Test fixture: a server with a test router, and a raw HTTP/1.1 wire client.
#![allow(dead_code)]

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Write};
use std::net::TcpStream;
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use polter_http::{BodyError, FileBody, Request, Response, Router, Server, TransferPacer};

pub const INDEX: &[u8] = b"<!doctype html><title>HTTP contract fixture</title>";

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

pub fn make_payload(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i % 256) as u8).collect()
}

pub fn temp_dir(tag: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "polter-http-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("uploads")).unwrap();
    fs::create_dir_all(dir.join("web")).unwrap();
    dir
}

fn json(status: u16, body: String) -> Response {
    Response::with_type(status, "application/json", body.into_bytes(), &[])
}

fn json_string(s: &str) -> String {
    let mut out = String::new();
    polter_http::push_json_string(&mut out, s);
    out
}

fn body_error(error: BodyError, too_large: &str) -> Response {
    match error {
        BodyError::PayloadTooLarge => Response::error(too_large, 413),
        BodyError::Framing(status) => Response::error("Invalid HTTP request body.", status),
        BodyError::Io(_) => Response::error("connection failed", 400),
    }
}

fn upload(request: &mut Request<'_>, uploads: &Path, pacer: &TransferPacer) -> Response {
    let name = request
        .headers
        .get("x-filename")
        .cloned()
        .unwrap_or_else(|| "file".to_string());
    let destination = request
        .headers
        .get("x-destination")
        .cloned()
        .unwrap_or_else(|| "downloads".to_string())
        .to_lowercase();
    let path = uploads.join(&name);
    let mut file = match fs::File::create(&path) {
        Ok(file) => file,
        Err(e) => return Response::error(&e.to_string(), 500),
    };
    let cancel = request.cancel_flag();
    let mut written = 0usize;
    let result: Result<(), Response> = (|| {
        while let Some(chunk) = request
            .next_body_chunk()
            .map_err(|e| body_error(e, "The request body is over the size limit."))?
        {
            pacer
                .pace(chunk.len(), Some(&cancel))
                .map_err(|_| Response::error("cancelled", 500))?;
            file.write_all(&chunk)
                .map_err(|e| Response::error(&e.to_string(), 500))?;
            written += chunk.len();
        }
        Ok(())
    })();
    drop(file);
    if let Err(response) = result {
        let _ = fs::remove_file(&path);
        return response;
    }
    json(
        200,
        format!(
            "{{\"name\":{},\"destination\":{},\"size\":{written}}}",
            json_string(&name),
            json_string(&destination)
        ),
    )
}

fn api(request: &mut Request<'_>, max_bytes: usize) -> Response {
    match request.read_body_data(max_bytes) {
        Ok(body) => json(
            200,
            format!(
                "{{\"method\":{},\"path\":{},\"size\":{},\"hash\":\"{:016x}\"}}",
                json_string(&request.method),
                json_string(&request.path),
                body.len(),
                fnv(&body)
            ),
        ),
        Err(BodyError::PayloadTooLarge) => {
            Response::error("The request body is over the size limit.", 413)
        }
        Err(_) => Response::error("bad body", 400),
    }
}

pub fn fnv(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn static_file(request: &mut Request<'_>, web: &Path) -> Response {
    if request.method != "GET" && request.method != "HEAD" {
        return Response::error("That HTTP method is not allowed here.", 405);
    }
    let (file, mime) = if request.path == "/" {
        ("index.html".to_string(), "text/html; charset=utf-8")
    } else {
        let file = request.path[1..].to_string();
        if file.contains('/') {
            return Response::error("Not found.", 404);
        }
        let mime = if file.ends_with(".js") {
            "text/javascript"
        } else if file.ends_with(".css") {
            "text/css"
        } else {
            return Response::error("Not found.", 404);
        };
        (file, mime)
    };
    match fs::read(web.join(file)) {
        Ok(body) => Response::with_type(200, mime, body, &[]),
        Err(_) => Response::error("No such page or file.", 404),
    }
}

/// Router covering the request shapes the host routes exercise.
pub fn test_router(root: &Path, pacer: Arc<TransferPacer>) -> Router {
    let uploads = root.join("uploads");
    let web = root.join("web");
    let download = root.join("download.bin");
    let up = pacer.clone();
    Router::new(move |request| {
        if request.path.starts_with("/api/") {
            let max = if request.path == "/api/clipboard" {
                12 * 1024 * 1024 + 4096
            } else {
                512 * 1024
            };
            return api(request, max);
        }
        static_file(request, &web)
    })
    .route("POST", "/api/files/upload", move |request| {
        upload(request, &uploads, &up)
    })
    .route("POST", "/api/upload", {
        let uploads = root.join("uploads");
        let pacer = pacer.clone();
        move |request| upload(request, &uploads, &pacer)
    })
    .route("GET", "/api/files/download", move |request| {
        if request.query.get("token").map(String::as_str) != Some("known") {
            return Response::error("The file has been removed.", 404);
        }
        match FileBody::open(&download) {
            Ok(body) => Response::new(
                200,
                vec![(
                    "content-type".to_string(),
                    "application/octet-stream".to_string(),
                )],
                Vec::new(),
                Some(body),
            ),
            Err(_) => Response::error("The file has been removed.", 404),
        }
    })
    .route("GET", "/api/ping", |_request| {
        json(200, "{\"ok\":true}".to_string())
    })
    .route("GET", "/api/query", |request| {
        let cookie = request.headers.get("cookie").cloned().unwrap_or_default();
        let c = cookie
            .split(';')
            .filter_map(|part| part.trim().strip_prefix("c="))
            .next()
            .unwrap_or("")
            .to_string();
        let k = request.query.get("k").cloned().unwrap_or_default();
        json(
            200,
            format!("{{\"k\":{},\"c\":{}}}", json_string(&k), json_string(&c)),
        )
    })
    .route("POST", "/api/echo", |request| {
        match request.read_body_data(4 * 1024 * 1024) {
            Ok(body) => {
                let len = body.len().to_string();
                Response::new(
                    200,
                    vec![
                        (
                            "content-type".to_string(),
                            "application/octet-stream".to_string(),
                        ),
                        ("x-body-len".to_string(), len),
                    ],
                    body,
                    None,
                )
            }
            Err(e) => body_error(e, "The request body is over the size limit."),
        }
    })
}

pub struct Fixture {
    pub root: PathBuf,
    pub server: Server,
    pub port: u16,
    thread: Option<JoinHandle<()>>,
}

impl Fixture {
    pub fn start(tag: &str) -> Fixture {
        Self::with_pacer(tag, Arc::new(TransferPacer::new()))
    }

    pub fn with_pacer(tag: &str, pacer: Arc<TransferPacer>) -> Fixture {
        let root = temp_dir(tag);
        fs::write(root.join("web/index.html"), INDEX).unwrap();
        for file in ["app.js", "style.css"] {
            fs::write(root.join("web").join(file), format!("fixture:{file}")).unwrap();
        }
        let server = Server::new("127.0.0.1", 0, false, pacer.clone());
        let handler = test_router(&root, pacer).into_handler();
        let runner = server.clone();
        let thread = std::thread::spawn(move || {
            let _ = runner.run(handler);
        });
        server.wait_until_listening().unwrap();
        let port = server.listening_port().unwrap();
        Fixture {
            root,
            server,
            port,
            thread: Some(thread),
        }
    }

    pub fn authority(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    pub fn uploads(&self) -> PathBuf {
        self.root.join("uploads")
    }

    pub fn client(&self) -> Client {
        Client::connect(self.port).unwrap()
    }

    pub fn request(
        &self,
        path: &str,
        method: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> io::Result<WireResponse> {
        request_on(self.port, path, method, headers, body)
    }

    pub fn get(&self, path: &str) -> WireResponse {
        self.request(path, "GET", &[], b"").unwrap()
    }

    pub fn stop(&mut self) {
        self.server.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Fixture {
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
    pub raw_head: String,
    pub body: Vec<u8>,
}

impl WireResponse {
    pub fn json_field(&self, name: &str) -> Option<String> {
        let text = String::from_utf8_lossy(&self.body);
        let key = format!("\"{name}\":");
        let start = text.find(&key)? + key.len();
        let rest = &text[start..];
        if let Some(stripped) = rest.strip_prefix('"') {
            let end = stripped.find('"')?;
            Some(stripped[..end].replace("\\/", "/"))
        } else {
            let end = rest.find([',', '}']).unwrap_or(rest.len());
            Some(rest[..end].to_string())
        }
    }

    pub fn size(&self) -> Option<usize> {
        self.json_field("size").and_then(|s| s.parse().ok())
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

#[cfg(target_os = "macos")]
const SOL_SOCKET: i32 = 0xffff;
#[cfg(target_os = "macos")]
const SO_LINGER: i32 = 0x0080;
#[cfg(target_os = "linux")]
const SOL_SOCKET: i32 = 1;
#[cfg(target_os = "linux")]
const SO_LINGER: i32 = 13;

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

    /// Closes the socket; `reset` aborts it with an RST (on Unix; Windows closes normally).
    pub fn close(self, reset: bool) {
        #[cfg(not(unix))]
        let _ = reset;
        #[cfg(unix)]
        if reset {
            let option = Linger {
                l_onoff: 1,
                l_linger: 0,
            };
            // SAFETY: the fd is open for the lifetime of `self.stream`; `option` outlives the call
            // and its size is passed exactly.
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
        let mut raw_head = status_line.clone();
        let mut headers = HashMap::new();
        loop {
            let line = self.line()?;
            if line.is_empty() {
                break;
            }
            raw_head.push_str("\r\n");
            raw_head.push_str(&line);
            let colon = line
                .find(':')
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid header"))?;
            headers.insert(
                line[..colon].to_lowercase(),
                line[colon + 1..].trim().to_string(),
            );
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
            raw_head,
            body,
        })
    }
}

/// Number of open descriptors of this process.
pub fn fd_count() -> usize {
    fs::read_dir("/dev/fd").map(|d| d.count()).unwrap_or(0)
}

pub fn wait_for(mut predicate: impl FnMut() -> bool, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if predicate() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    predicate()
}
