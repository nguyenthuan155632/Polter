//! Handler results and their wire header.

use std::fs::{File, OpenOptions};
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

#[cfg(target_os = "macos")]
const O_NONBLOCK: i32 = 0x0004;
#[cfg(target_os = "linux")]
const O_NONBLOCK: i32 = 0o4000;

/// A regular file streamed as a response body.
#[derive(Debug)]
pub struct FileBody {
    file: File,
    count: usize,
}

impl FileBody {
    /// Opens `path` without blocking (a FIFO fails instead of waiting) and requires a regular file.
    pub fn open(path: impl AsRef<Path>) -> io::Result<FileBody> {
        let mut options = OpenOptions::new();
        options.read(true);
        // Windows has no FIFOs in the file system; the regular-file check below is enough.
        #[cfg(unix)]
        options.custom_flags(O_NONBLOCK);
        let file = options.open(path)?;
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
        let count = usize::try_from(meta.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "file too large"))?;
        Ok(FileBody { file, count })
    }

    /// Size in bytes taken when the file was opened; sent as Content-Length.
    pub fn count(&self) -> usize {
        self.count
    }

    /// Reads up to `count` bytes, stopping early only at end of file.
    pub(crate) fn read_up_to(&mut self, count: usize) -> io::Result<Vec<u8>> {
        let mut data = vec![0u8; count];
        let mut filled = 0;
        while filled < count {
            match self.file.read(&mut data[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        data.truncate(filled);
        Ok(data)
    }
}

/// A handler's result: status, header fields in send order, and a body or a file.
#[derive(Debug)]
pub struct Response {
    /// Status code.
    pub status: u16,
    /// Header fields, written in this order; keep names unique.
    pub headers: Vec<(String, String)>,
    /// Body bytes, used when `file` is `None`.
    pub body: Vec<u8>,
    /// File streamed as the body instead of `body`.
    pub file: Option<FileBody>,
}

impl Response {
    /// Response with the given fields, body and optional file.
    pub fn new(
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        file: Option<FileBody>,
    ) -> Response {
        Response {
            status,
            headers,
            body,
            file,
        }
    }

    /// Response with a content type and the standard no-store / DENY / nosniff fields;
    /// `added_fields` are lowercased and replace or extend them.
    pub fn with_type(
        status: u16,
        media_type: &str,
        body: Vec<u8>,
        added_fields: &[(&str, &str)],
    ) -> Response {
        let mut response = Response {
            status,
            headers: vec![
                ("content-type".to_string(), media_type.to_string()),
                ("cache-control".to_string(), "no-store".to_string()),
                ("x-frame-options".to_string(), "DENY".to_string()),
                ("x-content-type-options".to_string(), "nosniff".to_string()),
            ],
            body,
            file: None,
        };
        for (key, value) in added_fields {
            response.set_header(&key.to_lowercase(), value);
        }
        response
    }

    /// JSON error `{"error": message}` with the given status.
    pub fn error(message: &str, status: u16) -> Response {
        Self::error_with(message, status, None, false)
    }

    /// JSON error with an optional `code` and an `authRequired: true` flag.
    pub fn error_with(
        message: &str,
        status: u16,
        code: Option<&str>,
        login_missing: bool,
    ) -> Response {
        let mut body = String::from("{\"error\":");
        push_json_string(&mut body, message);
        if let Some(code) = code {
            body.push_str(",\"code\":");
            push_json_string(&mut body, code);
        }
        if login_missing {
            body.push_str(",\"authRequired\":true");
        }
        body.push('}');
        Self::with_type(status, "application/json", body.into_bytes(), &[])
    }

    /// Sets a header field, replacing the value of an identical name in place.
    pub fn set_header(&mut self, name: &str, value: &str) {
        if let Some(entry) = self.headers.iter_mut().find(|(k, _)| k == name) {
            entry.1 = value.to_string();
        } else {
            self.headers.push((name.to_string(), value.to_string()));
        }
    }

    /// Value of the header field with exactly this name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Appends `s` as a JSON string literal, escaping quotes, backslashes, `/` and control
/// characters.
pub fn push_json_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '/' => out.push_str("\\/"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Lowercase reason phrase written on the status line for a status code.
pub fn reason_phrase(status: u16) -> &'static str {
    match status {
        100 => "continue",
        101 => "switching protocols",
        102..=199 => "informational",
        200 => "no error",
        201 => "created",
        202 => "accepted",
        203 => "non-authoritative information",
        204 => "no content",
        205 => "reset content",
        206 => "partial content",
        207..=299 => "success",
        300 => "multiple choices",
        301 => "moved permanently",
        302 => "found",
        303 => "see other",
        304 => "not modified",
        305 => "needs proxy",
        306 => "redirected",
        307 => "temporarily redirected",
        308..=399 => "redirected",
        400 => "bad request",
        401 => "unauthorized",
        402 => "payment required",
        403 => "forbidden",
        404 => "not found",
        405 => "method not allowed",
        406 => "unacceptable",
        407 => "proxy authentication required",
        408 => "request timed out",
        409 => "conflict",
        410 => "no longer exists",
        411 => "length required",
        412 => "precondition failed",
        413 => "request too large",
        414 => "requested URL too long",
        415 => "unsupported media type",
        416 => "requested range not satisfiable",
        417 => "expectation failed",
        418..=499 => "client error",
        500 => "internal server error",
        501 => "unimplemented",
        502 => "bad gateway",
        503 => "service unavailable",
        504 => "gateway timed out",
        505 => "unsupported version",
        600 => "",
        _ => "server error",
    }
}

fn push_scrubbed(s: &str, out: &mut Vec<u8>) {
    out.extend(s.bytes().filter(|&b| b != b'\r' && b != b'\n'));
}

/// Status line and header block for `response`; `close` adds `connection: close`.
pub fn render_field(response: &Response, close: bool) -> Vec<u8> {
    let length = match &response.file {
        Some(file) => file.count,
        None => response.body.len(),
    };
    let mut out = format!(
        "HTTP/1.1 {} {}\r\ncontent-length: {}\r\n",
        response.status,
        reason_phrase(response.status),
        length
    )
    .into_bytes();
    if close {
        out.extend_from_slice(b"connection: close\r\n");
    }
    for (key, value) in &response.headers {
        let lower = key.to_lowercase();
        if lower == "content-length" || (close && lower == "connection") {
            continue;
        }
        push_scrubbed(key, &mut out);
        out.extend_from_slice(b": ");
        push_scrubbed(value, &mut out);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\r\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_escaping_matches_foundation() {
        let mut input: String = (0u8..0x20).map(char::from).collect();
        input.push_str("\"\\/\u{7f}\u{2028}\u{2029}é😀<>&");
        let mut out = String::new();
        push_json_string(&mut out, &input);
        assert_eq!(
            out,
            "\"\\u0000\\u0001\\u0002\\u0003\\u0004\\u0005\\u0006\\u0007\\b\\t\\n\\u000b\\f\\r\\u000e\\u000f\\u0010\\u0011\\u0012\\u0013\\u0014\\u0015\\u0016\\u0017\\u0018\\u0019\\u001a\\u001b\\u001c\\u001d\\u001e\\u001f\\\"\\\\\\/\u{7f}\u{2028}\u{2029}é😀<>&\""
        );
    }

    #[test]
    fn error_body_and_header_bytes() {
        let response = Response::error("Malformed HTTP request.", 431);
        assert_eq!(response.body, b"{\"error\":\"Malformed HTTP request.\"}");
        let wire = render_field(&response, true);
        assert_eq!(
            String::from_utf8(wire).unwrap(),
            "HTTP/1.1 431 client error\r\ncontent-length: 35\r\nconnection: close\r\ncontent-type: application/json\r\ncache-control: no-store\r\nx-frame-options: DENY\r\nx-content-type-options: nosniff\r\n\r\n"
        );
        let flagged = Response::error_with("x", 401, Some("c"), true);
        assert_eq!(
            flagged.body,
            b"{\"error\":\"x\",\"code\":\"c\",\"authRequired\":true}"
        );
    }

    #[test]
    fn header_filtering_and_sanitizing() {
        let response = Response::new(
            200,
            vec![
                ("Content-Length".into(), "99".into()),
                ("Connection".into(), "keep-alive".into()),
                ("X-Evil\r\n".into(), "a\r\nb".into()),
            ],
            b"hi".to_vec(),
            None,
        );
        assert_eq!(
            render_field(&response, false),
            b"HTTP/1.1 200 no error\r\ncontent-length: 2\r\nConnection: keep-alive\r\nX-Evil: ab\r\n\r\n"
        );
        assert_eq!(
            render_field(&response, true),
            b"HTTP/1.1 200 no error\r\ncontent-length: 2\r\nconnection: close\r\nX-Evil: ab\r\n\r\n"
        );
    }

    #[test]
    fn with_type_overrides_lowercased() {
        let r = Response::with_type(
            200,
            "text/html",
            vec![],
            &[("Cache-Control", "public"), ("Set-Cookie", "a=b")],
        );
        assert_eq!(r.header("cache-control"), Some("public"));
        assert_eq!(r.header("set-cookie"), Some("a=b"));
        assert_eq!(r.headers.len(), 5);
    }

    #[test]
    fn phrases() {
        assert_eq!(reason_phrase(0), "server error");
        assert_eq!(reason_phrase(99), "server error");
        assert_eq!(reason_phrase(102), "informational");
        assert_eq!(reason_phrase(302), "found");
        assert_eq!(reason_phrase(413), "request too large");
        assert_eq!(reason_phrase(429), "client error");
        assert_eq!(reason_phrase(431), "client error");
        assert_eq!(reason_phrase(599), "server error");
        assert_eq!(reason_phrase(600), "");
        assert_eq!(reason_phrase(1000), "server error");
    }
}
