//! One client connection: a pull-based reader whose buffered bytes survive request
//! boundaries, the request body stream, and the response writer.

use std::collections::HashMap;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::pacer::TransferPacer;
use crate::parse::{parse_chunk_size, parse_request_head, wants_close, RequestHead};
use crate::response::{format_header, Response};

/// Request handler: called once per request on the connection's thread.
pub type Handler = dyn Fn(&mut Request<'_>) -> Response + Send + Sync;

const CRLF: &[u8] = b"\r\n";
const HEADER_END: &[u8] = b"\r\n\r\n";
const CONTINUE_RESPONSE: &[u8] = b"HTTP/1.1 100 Continue\r\n\r\n";

/// Largest request head, terminating blank line included; larger heads get 431.
pub const MAX_HEADER_BYTES: usize = 32768;
/// Largest chunk-size line, CRLF included.
pub const MAX_CHUNK_LINE_BYTES: usize = 256;
/// Largest chunked trailer section, CRLFs included.
pub const MAX_TRAILER_BYTES: usize = 8192;
/// Largest single socket read.
pub const RECEIVE_BYTES: usize = 65536;
/// Size of one file-body read and send.
pub const FILE_CHUNK_BYTES: usize = 65536;
/// Time allowed for the lingering close after a response that left the body unread.
pub const LINGER_TIMEOUT: Duration = Duration::from_secs(2);
/// Most unread request bytes drained during a lingering close.
pub const LINGER_MAX_DRAIN: usize = 2 * 1024 * 1024;

/// Failure while reading a request body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BodyError {
    /// The body exceeds the caller's limit.
    PayloadTooLarge,
    /// The body is malformed or ended early; answer with this status.
    Framing(u16),
    /// The connection failed, timed out or was cancelled.
    Io(io::ErrorKind),
}

impl fmt::Display for BodyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BodyError::PayloadTooLarge => f.write_str("Request body too large."),
            BodyError::Framing(status) => write!(f, "Invalid HTTP request body ({status})."),
            BodyError::Io(kind) => write!(f, "Connection failed: {kind}."),
        }
    }
}

impl std::error::Error for BodyError {}

enum ConnError {
    Framing(u16),
    Io(io::ErrorKind),
}

impl From<ConnError> for BodyError {
    fn from(e: ConnError) -> Self {
        match e {
            ConnError::Framing(status) => BodyError::Framing(status),
            ConnError::Io(kind) => BodyError::Io(kind),
        }
    }
}

/// A parsed request handed to the handler; the body is pulled with [`Request::next_body_chunk`].
pub struct Request<'c> {
    /// Request method, as sent.
    pub method: String,
    /// Percent-decoded path.
    pub path: String,
    /// Query items; the last of a repeated name wins.
    pub query: HashMap<String, String>,
    /// Header fields with lowercased names.
    pub headers: HashMap<String, String>,
    /// Peer IP address, or "unknown".
    pub client_ip: String,
    /// Declared body length; `None` for a chunked body.
    pub content_length: Option<u64>,
    connection: &'c mut Connection,
}

impl Request<'_> {
    /// Next piece of the body, `None` at its end; sends `100 Continue` first when asked for.
    pub fn next_body_chunk(&mut self) -> Result<Option<Vec<u8>>, BodyError> {
        self.connection.next_body_chunk().map_err(BodyError::from)
    }

    /// Reads the whole body, failing with `PayloadTooLarge` past `max_bytes`.
    pub fn read_body_data(&mut self, max_bytes: usize) -> Result<Vec<u8>, BodyError> {
        if let Some(count) = self.content_length {
            if count > max_bytes as u64 {
                return Err(BodyError::PayloadTooLarge);
            }
        }
        let mut data = Vec::new();
        while let Some(chunk) = self.next_body_chunk()? {
            if chunk.len() > max_bytes - data.len() {
                return Err(BodyError::PayloadTooLarge);
            }
            data.extend_from_slice(&chunk);
        }
        Ok(data)
    }

    /// Flag raised when the server stops and cancels this connection.
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.connection.cancelled.clone()
    }
}

pub(crate) struct Connection {
    stream: TcpStream,
    timeout: Duration,
    pacer: Arc<TransferPacer>,
    cancelled: Arc<AtomicBool>,
    dead: bool,
    buffer: Vec<u8>,
    start: usize,
    eof: bool,
    remaining: usize,
    chunked: bool,
    chunk_remaining: usize,
    body_complete: bool,
    body_failed: bool,
    expect_continue: bool,
}

impl Connection {
    pub(crate) fn new(
        stream: TcpStream,
        timeout: Duration,
        pacer: Arc<TransferPacer>,
        cancelled: Arc<AtomicBool>,
    ) -> Connection {
        Connection {
            stream,
            timeout,
            pacer,
            cancelled,
            dead: false,
            buffer: Vec::new(),
            start: 0,
            eof: false,
            remaining: 0,
            chunked: false,
            chunk_remaining: 0,
            body_complete: true,
            body_failed: false,
            expect_continue: false,
        }
    }

    fn buffered(&self) -> &[u8] {
        &self.buffer[self.start..]
    }

    fn buffered_len(&self) -> usize {
        self.buffer.len() - self.start
    }

    /// Fails the connection the way a cancelled transport does: both directions shut.
    fn kill(&mut self) {
        if !self.dead {
            self.dead = true;
            let _ = self.stream.shutdown(Shutdown::Both);
        }
    }

    fn io_timeout(&self) -> Option<Duration> {
        if self.timeout.is_zero() {
            None
        } else {
            Some(self.timeout)
        }
    }

    fn receive(&mut self) -> Result<(), ConnError> {
        if self.eof {
            return Err(ConnError::Framing(400));
        }
        if self.dead || self.cancelled.load(Ordering::Acquire) {
            self.kill();
            return Err(ConnError::Io(io::ErrorKind::NotConnected));
        }
        let _ = self.stream.set_read_timeout(self.io_timeout());
        let mut chunk = [0u8; RECEIVE_BYTES];
        let count = loop {
            match self.stream.read(&mut chunk) {
                Ok(n) => break n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    self.kill();
                    return Err(ConnError::Io(e.kind()));
                }
            }
        };
        if count > 0 {
            if self.start == self.buffer.len() {
                self.buffer.clear();
                self.start = 0;
            }
            self.buffer.extend_from_slice(&chunk[..count]);
        } else {
            self.eof = true;
        }
        if self.buffered_len() == 0 && self.eof {
            return Err(ConnError::Framing(400));
        }
        Ok(())
    }

    fn consume(&mut self, count: usize) -> Vec<u8> {
        let result = self.buffer[self.start..self.start + count].to_vec();
        self.discard(count);
        result
    }

    fn discard(&mut self, count: usize) {
        self.start += count;
        if self.start == self.buffer.len() {
            self.buffer.clear();
            self.start = 0;
        } else if self.start >= RECEIVE_BYTES {
            self.buffer.drain(..self.start);
            self.start = 0;
        }
    }

    fn block_until(
        &mut self,
        delimiter: &[u8],
        limit: usize,
        status: u16,
    ) -> Result<Vec<u8>, ConnError> {
        loop {
            if let Some(index) = find(self.buffered(), delimiter) {
                let upper = index + delimiter.len();
                if upper > limit {
                    return Err(ConnError::Framing(status));
                }
                let result = self.buffered()[..index].to_vec();
                self.discard(upper);
                return Ok(result);
            }
            if self.buffered_len() >= limit {
                return Err(ConnError::Framing(status));
            }
            self.receive()?;
        }
    }

    fn next_body_chunk(&mut self) -> Result<Option<Vec<u8>>, ConnError> {
        let result = self.next_body_chunk_inner();
        if result.is_err() {
            self.body_failed = true;
        }
        result
    }

    fn next_body_chunk_inner(&mut self) -> Result<Option<Vec<u8>>, ConnError> {
        if self.expect_continue {
            self.expect_continue = false;
            self.send(CONTINUE_RESPONSE)?;
        }
        if self.body_complete {
            return Ok(None);
        }
        if self.chunked && self.chunk_remaining == 0 {
            let line = self.block_until(CRLF, MAX_CHUNK_LINE_BYTES, 400)?;
            let count = parse_chunk_size(&line).map_err(ConnError::Framing)?;
            self.chunk_remaining = count;
            if count == 0 {
                let mut trailer_bytes = 0;
                loop {
                    let trailer = self.block_until(CRLF, MAX_TRAILER_BYTES, 400)?;
                    trailer_bytes += trailer.len() + 2;
                    if trailer_bytes > MAX_TRAILER_BYTES {
                        return Err(ConnError::Framing(400));
                    }
                    if trailer.is_empty() {
                        break;
                    }
                }
                self.body_complete = true;
                return Ok(None);
            }
        }
        while self.buffered_len() == 0 {
            self.receive()?;
        }
        let wanted = if self.chunked {
            self.chunk_remaining
        } else {
            self.remaining
        };
        let size = wanted.min(self.buffered_len());
        let data = self.consume(size);
        if self.chunked {
            self.chunk_remaining -= size;
            if self.chunk_remaining == 0 {
                while self.buffered_len() < 2 {
                    self.receive()?;
                }
                if self.consume(2) != CRLF {
                    return Err(ConnError::Framing(400));
                }
            }
        } else {
            self.remaining -= size;
            self.body_complete = self.remaining == 0;
        }
        Ok(Some(data))
    }

    fn send(&mut self, data: &[u8]) -> Result<(), ConnError> {
        if self.dead || self.cancelled.load(Ordering::Acquire) {
            self.kill();
            return Err(ConnError::Io(io::ErrorKind::NotConnected));
        }
        let _ = self.stream.set_write_timeout(self.io_timeout());
        if let Err(e) = self.stream.write_all(data) {
            self.kill();
            return Err(ConnError::Io(e.kind()));
        }
        Ok(())
    }

    /// RFC 9112 §9.6: send FIN, then drain unread request bytes for a short while.
    fn linger_close(&mut self) {
        let deadline = Instant::now() + LINGER_TIMEOUT;
        if self.dead || self.stream.shutdown(Shutdown::Write).is_err() || self.eof {
            return;
        }
        let mut drained = 0;
        let mut chunk = [0u8; RECEIVE_BYTES];
        while drained < LINGER_MAX_DRAIN {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || self.cancelled.load(Ordering::Acquire) {
                break;
            }
            let _ = self.stream.set_read_timeout(Some(left));
            match self.stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => drained += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    }

    fn send_response(
        &mut self,
        response: &mut Response,
        head: bool,
        close: bool,
    ) -> Result<(), ConnError> {
        self.send(&format_header(response, close))?;
        if head {
            return Ok(());
        }
        if let Some(file) = response.file.as_mut() {
            let mut remaining = file.count();
            while remaining > 0 {
                let count = FILE_CHUNK_BYTES.min(remaining);
                let data = file
                    .read_up_to(count)
                    .map_err(|_| ConnError::Framing(500))?;
                if data.is_empty() {
                    return Err(ConnError::Framing(500));
                }
                self.pacer
                    .pace(data.len(), Some(&self.cancelled))
                    .map_err(|_| ConnError::Io(io::ErrorKind::Interrupted))?;
                self.send(&data)?;
                remaining = remaining.saturating_sub(data.len());
            }
        } else if !response.body.is_empty() {
            let body = std::mem::take(&mut response.body);
            let result = self.send(&body);
            response.body = body;
            result?;
        }
        Ok(())
    }

    /// Parses a request head and resets the body state for it.
    fn prepare(&mut self, raw_head: &[u8]) -> Result<(RequestHead, String), ConnError> {
        let head = parse_request_head(raw_head).map_err(ConnError::Framing)?;
        self.remaining = head.content_length;
        self.chunked = head.chunked;
        self.chunk_remaining = 0;
        self.body_complete = !self.chunked && self.remaining == 0;
        self.body_failed = false;
        self.expect_continue = head.expect_continue;
        let client_ip = match self.stream.peer_addr() {
            Ok(addr) => addr.ip().to_string(),
            Err(_) => "unknown".to_string(),
        };
        Ok((head, client_ip))
    }

    /// Serves requests until the client closes, a framing error, or `Connection: close`.
    pub(crate) fn serve(&mut self, handler: &Handler) {
        loop {
            let parsed = self
                .block_until(HEADER_END, MAX_HEADER_BYTES, 431)
                .and_then(|raw| self.prepare(&raw));
            let (head, client_ip) = match parsed {
                Ok(parsed) => parsed,
                Err(error) => {
                    if self.buffered_len() != 0 || !self.eof {
                        let status = match error {
                            ConnError::Framing(status) => status,
                            ConnError::Io(_) => 400,
                        };
                        let mut response = Response::error("Invalid HTTP request.", status);
                        let _ = self.send_response(&mut response, false, true);
                    }
                    return;
                }
            };
            let is_head = head.method == "HEAD";
            let client_close = wants_close(&head.headers);
            let mut request = Request {
                method: head.method,
                path: head.path,
                query: head.query,
                headers: head.headers,
                client_ip,
                content_length: if head.chunked {
                    None
                } else {
                    Some(head.content_length as u64)
                },
                connection: self,
            };
            let mut response = handler(&mut request);
            drop(request);
            let close = !self.body_complete || self.body_failed || client_close;
            let sent = self.send_response(&mut response, is_head, close).is_ok();
            drop(response.file.take());
            if close || !sent {
                if sent && !self.body_complete {
                    self.linger_close();
                }
                return;
            }
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}
