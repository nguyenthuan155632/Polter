//! Request-head parsing (RFC 9112 subset), chunk-size lines and request-target splitting.
//!
//! Pure functions over bytes; every rejection carries the HTTP status to answer with.

use std::collections::HashMap;

/// Parsed request head: request line, header fields and body framing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestHead {
    /// Request method, as sent.
    pub method: String,
    /// Raw request target.
    pub target: String,
    /// Percent-decoded path of the target.
    pub path: String,
    /// Query items of the target; the last of a repeated name wins.
    pub query: HashMap<String, String>,
    /// Header fields with lowercased names; repeats joined with ", " (cookie: "; ").
    pub headers: HashMap<String, String>,
    /// Declared Content-Length (0 when absent).
    pub declared_len: usize,
    /// True when the body uses chunked transfer coding.
    pub chunked: bool,
    /// True for a POST that sent `Expect: 100-continue`.
    pub awaits_go_ahead: bool,
}

/// Status that answers every malformed request head.
const BAD_REQUEST: u16 = 400;

/// Optional whitespace around field values and chunk sizes: space and tab.
const BLANKS: [char; 2] = [' ', '\t'];

/// Splits `METHOD SP /target SP HTTP/1.1`; exactly one space separates the parts.
fn request_line(line: &str) -> Option<(&str, &str)> {
    let (method, rest) = line.split_once(' ')?;
    let (target, version) = rest.split_once(' ')?;
    (!method.is_empty() && target.starts_with('/') && version == "HTTP/1.1")
        .then_some((method, target))
}

/// Splits `name: value` into the lowercased name and the value without surrounding blanks.
/// The name must be non-empty, visible ASCII.
fn field_line(line: &str) -> Option<(String, &str)> {
    let (name, value) = line.split_once(':')?;
    (!name.is_empty() && name.bytes().all(|b| b.is_ascii_graphic()))
        .then(|| (name.to_ascii_lowercase(), value.trim_matches(BLANKS)))
}

/// Header fields gathered so far, with the rules for names that occur more than once.
#[derive(Default)]
struct FieldSet(HashMap<String, String>);

impl FieldSet {
    fn add(&mut self, name: String, value: &str) -> Result<(), u16> {
        let Some(held) = self.0.get_mut(&name) else {
            self.0.insert(name, value.to_owned());
            return Ok(());
        };
        match name.as_str() {
            // A repeated length is tolerated only when it says the same thing.
            "content-length" if held == value => Ok(()),
            "content-length" | "host" | "transfer-encoding" => Err(BAD_REQUEST),
            _ => {
                held.push_str(if name == "cookie" { "; " } else { ", " });
                held.push_str(value);
                Ok(())
            }
        }
    }

    /// Body framing as `(declared length, chunked)`; a request may not use both.
    fn framing(&self) -> Result<(usize, bool), u16> {
        match (
            self.0.get("content-length"),
            self.0.get("transfer-encoding"),
        ) {
            (Some(_), Some(_)) => Err(BAD_REQUEST),
            (None, None) => Ok((0, false)),
            (None, Some(coding)) if coding.to_lowercase() == "chunked" => Ok((0, true)),
            (None, Some(_)) => Err(BAD_REQUEST),
            (Some(length), None) => {
                if length.is_empty() || !length.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(BAD_REQUEST);
                }
                let length: i64 = length.parse().map_err(|_| BAD_REQUEST)?;
                let length = usize::try_from(length).map_err(|_| BAD_REQUEST)?;
                Ok((length, false))
            }
        }
    }

    fn wants_interim_response(&self) -> bool {
        self.0
            .get("expect")
            .is_some_and(|value| value.to_lowercase() == "100-continue")
    }
}

/// Parses a request head (the bytes before the blank line) or returns the status to reject it with.
///
/// Lines end in CRLF; a lone CR or LF anywhere, or a CRLF after the last field, is rejected.
pub fn parse_request_head(data: &[u8]) -> Result<RequestHead, u16> {
    let text = std::str::from_utf8(data).map_err(|_| BAD_REQUEST)?;
    let mut lines = text.split("\r\n");
    if lines.clone().any(|line| line.contains(['\r', '\n'])) {
        return Err(BAD_REQUEST);
    }
    let (method, target) = lines.next().and_then(request_line).ok_or(BAD_REQUEST)?;
    let mut fields = FieldSet::default();
    for line in lines {
        let (name, value) = field_line(line).ok_or(BAD_REQUEST)?;
        fields.add(name, value)?;
    }
    let (declared_len, chunked) = fields.framing()?;
    let awaits_go_ahead = method == "POST" && fields.wants_interim_response();
    let (path, query) = split_target(target);
    Ok(RequestHead {
        method: method.to_owned(),
        target: target.to_owned(),
        path,
        query,
        headers: fields.0,
        declared_len,
        chunked,
        awaits_go_ahead,
    })
}

/// Parses a chunk-size line (extensions and trailing OWS ignored) or returns the status 400.
pub fn chunk_len_from_line(line: &[u8]) -> Result<usize, u16> {
    let size_field = line.split(|&b| b == b';').next().unwrap_or_default();
    let digits = match size_field.iter().rposition(|b| !b" \t".contains(b)) {
        Some(last) => &size_field[..=last],
        None => return Err(BAD_REQUEST),
    };
    let size = digits.iter().try_fold(0i64, |size, &b| {
        let digit = char::from(b).to_digit(16)?;
        size.checked_mul(16)?.checked_add(i64::from(digit))
    });
    size.and_then(|size| usize::try_from(size).ok())
        .ok_or(BAD_REQUEST)
}

/// Horizontal whitespace: tab and the Unicode space separators (Zs).
fn is_horizontal_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | ' ' | '\u{00A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}

/// True when a `Connection` header value lists the `close` option.
pub fn asks_to_close(headers: &HashMap<String, String>) -> bool {
    let Some(conn) = headers.get("connection") else {
        return false;
    };
    conn.to_lowercase()
        .split(',')
        .filter(|part| !part.is_empty())
        .any(|part| part.trim_matches(is_horizontal_whitespace) == "close")
}

fn is_unreserved_or_sub_delim(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/".contains(&b)
}

/// True when every byte is allowed in the component or starts a valid `%HH` escape.
fn component_is_valid(s: &[u8], allow_question: bool) -> bool {
    let mut i = 0;
    while i < s.len() {
        let b = s[i];
        if b == b'%' {
            if i + 2 >= s.len() {
                return false;
            }
            if !(s[i + 1].is_ascii_hexdigit() && s[i + 2].is_ascii_hexdigit()) {
                return false;
            }
            i += 3;
            continue;
        }
        if !(is_unreserved_or_sub_delim(b) || (allow_question && b == b'?')) {
            return false;
        }
        i += 1;
    }
    true
}

fn hex_value(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        _ => b - b'A' + 10,
    }
}

/// Percent-decodes a component already known to be valid; `None` if the result is not UTF-8.
fn unescape_percent(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            out.push(hex_value(bytes[i + 1]) << 4 | hex_value(bytes[i + 2]));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Decodes one component the way `URLComponents(string:)` does: an invalid component is
/// percent-encoded whole on parse, so it decodes back to its raw text.
fn decode_component(raw: &str, valid: bool) -> Option<String> {
    if valid {
        unescape_percent(raw)
    } else {
        Some(raw.to_string())
    }
}

/// Splits a request target into its decoded path and query items, as `URLComponents` does
/// for `"http://localhost" + target`.
pub fn split_target(target: &str) -> (String, HashMap<String, String>) {
    let before_fragment = match target.find('#') {
        Some(i) => &target[..i],
        None => target,
    };
    let (given_path, raw_query) = match before_fragment.find('?') {
        Some(i) => (&before_fragment[..i], Some(&before_fragment[i + 1..])),
        None => (before_fragment, None),
    };
    let path_valid = component_is_valid(given_path.as_bytes(), false);
    let path = decode_component(given_path, path_valid).unwrap_or_default();
    let mut query = HashMap::new();
    if let Some(raw_query) = raw_query {
        if !raw_query.is_empty() {
            let valid = component_is_valid(raw_query.as_bytes(), true);
            for item in raw_query.split('&') {
                let (name, value) = match item.find('=') {
                    Some(i) => (&item[..i], Some(&item[i + 1..])),
                    None => (item, None),
                };
                let name = decode_component(name, valid).unwrap_or_default();
                let value = value
                    .and_then(|v| decode_component(v, valid))
                    .unwrap_or_default();
                query.insert(name, value);
            }
        }
    }
    (path, query)
}

#[cfg(test)]
#[path = "parse_tests.rs"]
mod tests;
