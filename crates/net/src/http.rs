//! Minimal blocking HTTP(S) client used to talk to peer hosts.
//!
//! Requests go through a replaceable [`HttpClient`]; the default runs the system
//! `curl` with no proxy and no cache, so requests reach peers directly and never
//! return a stored response.

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

/// An HTTP request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackRequest {
    /// Method, e.g. `GET` or `POST`.
    pub method: String,
    /// Absolute URL.
    pub url: String,
    /// Extra headers in order.
    pub headers: Vec<(String, String)>,
    /// Body, if any.
    pub body: Option<Vec<u8>>,
    /// Time limit for the whole request.
    pub timeout: Duration,
}

impl LoopbackRequest {
    /// GET request to `url` with `timeout`.
    pub fn get(url: impl Into<String>, timeout: Duration) -> Self {
        LoopbackRequest {
            method: "GET".to_owned(),
            url: url.into(),
            headers: Vec::new(),
            body: None,
            timeout,
        }
    }
}

/// An HTTP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackReply {
    /// Status code.
    pub status: u16,
    /// Body bytes.
    pub body: Vec<u8>,
    /// Network time of the request as measured by the transport, if it measures it.
    pub elapsed: Option<Duration>,
}

/// Blocking HTTP transport.
pub trait HttpClient: Send + Sync {
    /// Performs `request`; transport failures return a description.
    fn send(&self, request: &LoopbackRequest) -> Result<LoopbackReply, String>;
}

/// [`HttpClient`] that runs `/usr/bin/curl`.
#[derive(Debug, Clone)]
pub struct CurlClient {
    /// Path of the curl executable.
    pub program: String,
}

impl Default for CurlClient {
    fn default() -> Self {
        CurlClient {
            program: "/usr/bin/curl".to_owned(),
        }
    }
}

const STATUS_MARKER: &str = "\n\u{1}http-status:";

impl HttpClient for CurlClient {
    fn send(&self, request: &LoopbackRequest) -> Result<LoopbackReply, String> {
        let mut cmd = Command::new(&self.program);
        let secs = request.timeout.as_secs_f64().max(0.001);
        cmd.arg("--silent")
            .arg("--show-error")
            .arg("--noproxy")
            .arg("*")
            .arg("--max-time")
            .arg(format!("{secs:.3}"))
            .arg("--request")
            .arg(&request.method)
            .arg("--output")
            .arg("-")
            .arg("--write-out")
            .arg(format!("{STATUS_MARKER}%{{http_code}} %{{time_total}}"));
        for (name, value) in &request.headers {
            cmd.arg("--header").arg(format!("{name}: {value}"));
        }
        if request.body.is_some() {
            cmd.arg("--data-binary").arg("@-");
        } else if request.method != "GET" {
            cmd.arg("--header").arg("Content-Length: 0");
        }
        cmd.arg("--url").arg(&request.url);
        cmd.stdin(if request.body.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        if let (Some(body), Some(mut stdin)) = (&request.body, child.stdin.take()) {
            stdin.write_all(body).map_err(|e| e.to_string())?;
        }
        let output = child.wait_with_output().map_err(|e| e.to_string())?;
        if !output.status.success() {
            let msg = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(if msg.is_empty() {
                format!("HTTP request failed ({})", output.status)
            } else {
                msg
            });
        }
        let out = output.stdout;
        let marker = STATUS_MARKER.as_bytes();
        let pos = out
            .windows(marker.len())
            .rposition(|w| w == marker)
            .ok_or_else(|| "Malformed HTTP response.".to_owned())?;
        let tail = String::from_utf8_lossy(&out[pos + marker.len()..]).into_owned();
        let mut parts = tail.split_whitespace();
        let status: u16 = parts
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| "Malformed HTTP response.".to_owned())?;
        let elapsed = parts
            .next()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|t| t.is_finite() && *t >= 0.0)
            .map(Duration::from_secs_f64);
        if status == 0 {
            return Err("Could not connect to the server.".to_owned());
        }
        Ok(LoopbackReply {
            status,
            body: out[..pos].to_vec(),
            elapsed,
        })
    }
}

fn slot() -> &'static RwLock<Option<Arc<dyn HttpClient>>> {
    static CLIENT: RwLock<Option<Arc<dyn HttpClient>>> = RwLock::new(None);
    &CLIENT
}

/// Replaces the transport used by peer probes and Wake-on-LAN relays.
pub fn set_http_client(client: Arc<dyn HttpClient>) {
    let mut guard = slot().write().unwrap_or_else(|e| e.into_inner());
    *guard = Some(client);
}

/// The current transport (a [`CurlClient`] unless replaced).
pub fn http_client() -> Arc<dyn HttpClient> {
    let guard = slot().read().unwrap_or_else(|e| e.into_inner());
    match guard.as_ref() {
        Some(c) => c.clone(),
        None => Arc::new(CurlClient::default()),
    }
}

/// Sends with the current transport, filling `elapsed` with wall time if the transport did not.
pub(crate) fn send(request: &LoopbackRequest) -> Result<LoopbackReply, String> {
    let started = Instant::now();
    let mut resp = http_client().send(request)?;
    if resp.elapsed.is_none() {
        resp.elapsed = Some(started.elapsed());
    }
    Ok(resp)
}

/// Appends a path component like `URL.appendingPathComponent` (one `/` between).
pub fn append_path_component(url: &str, component: &str) -> String {
    if url.ends_with('/') {
        format!("{url}{component}")
    } else {
        format!("{url}/{component}")
    }
}

/// Host part of an absolute URL (`URL.host`), without brackets or port.
pub fn url_host(url: &str) -> Option<String> {
    let rest = &url[url.find("://")? + 3..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(stripped) = authority.strip_prefix('[') {
        stripped.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        None
    } else {
        Some(host.to_owned())
    }
}
