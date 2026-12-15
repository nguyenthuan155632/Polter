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
    pub content_length: usize,
    /// True when the body uses chunked transfer coding.
    pub chunked: bool,
    /// True for a POST that sent `Expect: 100-continue`.
    pub expect_continue: bool,
}

fn is_ows(b: u8) -> bool {
    b == b' ' || b == b'\t'
}

fn trim_ows(bytes: &[u8], start: usize, end: usize) -> (usize, usize) {
    let mut s = start;
    let mut e = end;
    while s < e && is_ows(bytes[s]) {
        s += 1;
    }
    while e > s && is_ows(bytes[e - 1]) {
        e -= 1;
    }
    (s, e)
}

fn ascii_lowercased(bytes: &[u8]) -> String {
    let lowered: Vec<u8> = bytes.iter().map(|b| b.to_ascii_lowercase()).collect();
    String::from_utf8_lossy(&lowered).into_owned()
}

fn utf8_string(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Parses a request head (the bytes before the blank line) or returns the status to reject it with.
pub fn parse_request_head(data: &[u8]) -> Result<RequestHead, u16> {
    if std::str::from_utf8(data).is_err() {
        return Err(400);
    }
    let mut method = String::new();
    let mut target = String::new();
    let mut headers: HashMap<String, String> = HashMap::new();
    let count = data.len();
    let mut pos = 0;
    let mut is_first = true;
    while pos <= count {
        let mut line_end = pos;
        while line_end < count {
            let b = data[line_end];
            if b == b'\r' {
                if !(line_end + 1 < count && data[line_end + 1] == b'\n') {
                    return Err(400);
                }
                break;
            }
            if b == b'\n' {
                return Err(400);
            }
            line_end += 1;
        }
        if is_first {
            is_first = false;
            let mut sp1 = pos;
            while sp1 < line_end && data[sp1] != b' ' {
                sp1 += 1;
            }
            let mut sp2 = sp1 + 1;
            while sp2 < line_end && data[sp2] != b' ' {
                sp2 += 1;
            }
            if !(sp1 > pos
                && sp1 < line_end
                && sp2 < line_end
                && sp1 + 1 < sp2
                && data[sp1 + 1] == b'/')
            {
                return Err(400);
            }
            if &data[sp2 + 1..line_end] != b"HTTP/1.1" {
                return Err(400);
            }
            method = utf8_string(&data[pos..sp1]);
            target = utf8_string(&data[sp1 + 1..sp2]);
        } else {
            let mut colon = pos;
            while colon < line_end && data[colon] != b':' {
                colon += 1;
            }
            if !(colon < line_end && colon > pos) {
                return Err(400);
            }
            if data[pos..colon]
                .iter()
                .any(|&b| !(b > 32 && b < 127 && b != b':'))
            {
                return Err(400);
            }
            let name = ascii_lowercased(&data[pos..colon]);
            let (vs, ve) = trim_ows(data, colon + 1, line_end);
            let value = utf8_string(&data[vs..ve]);
            if let Some(previous) = headers.get(&name) {
                if name == "content-length" {
                    if *previous != value {
                        return Err(400);
                    }
                } else if name == "host" || name == "transfer-encoding" {
                    return Err(400);
                } else {
                    let separator = if name == "cookie" { "; " } else { ", " };
                    let joined = format!("{previous}{separator}{value}");
                    headers.insert(name, joined);
                }
            } else {
                headers.insert(name, value);
            }
        }
        if line_end == count {
            break;
        }
        pos = line_end + 2;
    }
    let length = headers.get("content-length");
    let encoding = headers.get("transfer-encoding");
    if length.is_some() && encoding.is_some() {
        return Err(400);
    }
    if let Some(encoding) = encoding {
        if encoding.to_lowercase() != "chunked" {
            return Err(400);
        }
    }
    let mut content_length = 0usize;
    if let Some(length) = length {
        if length.is_empty() || !length.bytes().all(|b| b.is_ascii_digit()) {
            return Err(400);
        }
        let parsed: i64 = length.parse().map_err(|_| 400u16)?;
        content_length = usize::try_from(parsed).map_err(|_| 400u16)?;
    }
    let chunked = encoding.is_some();
    let expect_continue = headers
        .get("expect")
        .is_some_and(|v| v.to_lowercase() == "100-continue")
        && method == "POST";
    let (path, query) = split_target(&target);
    Ok(RequestHead {
        method,
        target,
        path,
        query,
        headers,
        content_length,
        chunked,
        expect_continue,
    })
}

/// Parses a chunk-size line (extensions and trailing OWS ignored) or returns the status 400.
pub fn parse_chunk_size(line: &[u8]) -> Result<usize, u16> {
    let mut end = line.len();
    if let Some(i) = line.iter().position(|&b| b == b';') {
        end = i;
    }
    while end > 0 && is_ows(line[end - 1]) {
        end -= 1;
    }
    if end == 0 {
        return Err(400);
    }
    let mut value: i64 = 0;
    for &b in &line[..end] {
        let digit = match b {
            b'0'..=b'9' => b - b'0',
            b'A'..=b'F' => b - b'A' + 10,
            b'a'..=b'f' => b - b'a' + 10,
            _ => return Err(400),
        };
        value = value
            .checked_mul(16)
            .and_then(|v| v.checked_add(i64::from(digit)))
            .ok_or(400u16)?;
    }
    usize::try_from(value).map_err(|_| 400)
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
pub fn wants_close(headers: &HashMap<String, String>) -> bool {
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
fn percent_decode(s: &str) -> Option<String> {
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
        percent_decode(raw)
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
    let (raw_path, raw_query) = match before_fragment.find('?') {
        Some(i) => (&before_fragment[..i], Some(&before_fragment[i + 1..])),
        None => (before_fragment, None),
    };
    let path_valid = component_is_valid(raw_path.as_bytes(), false);
    let path = decode_component(raw_path, path_valid).unwrap_or_default();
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
mod tests {
    use super::*;

    fn head(raw: &str) -> Result<RequestHead, u16> {
        parse_request_head(raw.as_bytes())
    }

    #[test]
    fn request_line_rules() {
        let ok = head("GET /a?x=1 HTTP/1.1\r\nHost: h").unwrap();
        assert_eq!(ok.method, "GET");
        assert_eq!(ok.target, "/a?x=1");
        assert_eq!(ok.path, "/a");
        assert_eq!(ok.query.get("x").map(String::as_str), Some("1"));
        for bad in [
            "",
            "BADREQUESTLINE",
            "GET /missing-version",
            "GET / HTTP/9.9",
            "GET / HTTP/1.0",
            "GET  / HTTP/1.1",
            "GET x HTTP/1.1",
            " / HTTP/1.1",
            "GET / HTTP/1.1 ",
            "GET / HTTP/1.1\r\nMalformedHeaderWithoutColon",
            "GET / HTTP/1.1\r\n: empty-name",
            "GET / HTTP/1.1\r\n folded: x",
            "GET / HTTP/1.1\nHost: x",
            "GET / HTTP/1.1\r\nHost: x\ry",
            "GET / HTTP/1.1\r\nX-Fo\u{0}o: bar",
            "GET / HTTP/1.1\r\nX Bad: 1",
        ] {
            assert_eq!(head(bad), Err(400), "{bad:?}");
        }
        assert_eq!(parse_request_head(b"GET /\xff HTTP/1.1"), Err(400));
        // Accepted here although some sister implementations reject them.
        for accepted in [
            "AAAAAAAAAAAAAAAAAAAA / HTTP/1.1\r\nHost: 127.0.0.1",
            "GET /api/ping\u{0} HTTP/1.1\r\nHost: 127.0.0.1",
            "GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Foo: a\u{0}b",
            "GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Ctl: a\u{1}b",
            "GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Del: a\u{7f}b",
            "GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nX(Bad): 1",
            "GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nX/Bad: 1",
        ] {
            assert!(head(accepted).is_ok(), "{accepted:?}");
        }
    }

    #[test]
    fn header_fields_and_framing() {
        let h = head("GET / HTTP/1.1\r\nHOST:  h \t\r\nCookie: a=1\r\ncookie: c=2\r\nX-A: 1\r\nx-a: 2\r\nContent-Length: 5\r\ncontent-length: 5").unwrap();
        assert_eq!(h.headers["host"], "h");
        assert_eq!(h.headers["cookie"], "a=1; c=2");
        assert_eq!(h.headers["x-a"], "1, 2");
        assert_eq!(h.content_length, 5);
        assert!(!h.chunked);
        for bad in [
            "Content-Length: 1\r\nContent-Length: 2",
            "Content-Length: 5\r\nContent-Length: 05",
            "Content-Length: 1\r\nTransfer-Encoding: chunked",
            "Content-Length: -1",
            "Content-Length: +1",
            "Content-Length: 18446744073709551616",
            "Content-Length: 9223372036854775808",
            "Content-Length: 99999999999999999999999999",
            "Content-Length: invalid",
            "Content-Length: 12abc",
            "Content-Length: ",
            "Transfer-Encoding: gzip",
            "Transfer-Encoding: gzip, chunked",
            "Transfer-Encoding: chunked, gzip",
            "Transfer-Encoding: chunked, chunked",
            "Transfer-Encoding: ",
            "Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked",
            "Host: a\r\nHost: a",
        ] {
            assert_eq!(
                head(&format!("POST / HTTP/1.1\r\n{bad}")),
                Err(400),
                "{bad:?}"
            );
        }
        let max = head("POST / HTTP/1.1\r\nContent-Length: 9223372036854775807").unwrap();
        assert_eq!(max.content_length, 9_223_372_036_854_775_807);
        let te = head("POST / HTTP/1.1\r\nTransfer-Encoding:   CHUNKED  ").unwrap();
        assert!(te.chunked);
        let kelvin = head("POST / HTTP/1.1\r\nTransfer-Encoding: chun\u{212A}ed").unwrap();
        assert!(kelvin.chunked);
        assert!(
            head("POST / HTTP/1.1\r\nExpect: 100-Continue")
                .unwrap()
                .expect_continue
        );
        assert!(
            !head("PUT / HTTP/1.1\r\nExpect: 100-continue")
                .unwrap()
                .expect_continue
        );
    }

    #[test]
    fn chunk_sizes() {
        assert_eq!(parse_chunk_size(b"10000"), Ok(65536));
        assert_eq!(parse_chunk_size(b"aF"), Ok(175));
        assert_eq!(parse_chunk_size(b"3;foo=bar"), Ok(3));
        assert_eq!(parse_chunk_size(b"3 \t;x"), Ok(3));
        assert_eq!(parse_chunk_size(b"7fffffffffffffff"), Ok(i64::MAX as usize));
        for bad in [
            &b""[..],
            b";x",
            b" 3",
            b"zzzz",
            b"3xyz",
            b"-1",
            b"3\x00",
            b"invalid",
            b"8000000000000000",
            b"abcXX0",
        ] {
            assert_eq!(parse_chunk_size(bad), Err(400), "{bad:?}");
        }
    }

    #[test]
    fn connection_close_option() {
        let mut h = HashMap::new();
        assert!(!wants_close(&h));
        for (value, expected) in [
            ("close", true),
            ("Keep-Alive, CLOSE", true),
            (" \u{3000}close\t", true),
            ("closed", false),
            ("keep-alive", false),
            (",,close,,", true),
        ] {
            h.insert("connection".to_string(), value.to_string());
            assert_eq!(wants_close(&h), expected, "{value:?}");
        }
    }

    type TargetCase = (
        &'static str,
        &'static str,
        &'static [(&'static str, &'static str)],
    );

    /// Expected values recorded from `URLComponents(string: "http://localhost" + target)`
    /// on macOS 26.
    #[test]
    fn target_splitting_matches_url_components() {
        let cases: &[TargetCase] = &[
            ("/", "/", &[]),
            ("/a?b=1&c", "/a", &[("b", "1"), ("c", "")]),
            ("/a?b=1&b=2", "/a", &[("b", "2")]),
            ("/%2e%2e/x", "/../x", &[]),
            (
                "/a%20b?k=hello%20world+1",
                "/a b",
                &[("k", "hello world+1")],
            ),
            ("/a?=v&k=", "/a", &[("", "v"), ("k", "")]),
            ("/a?&&x=1", "/a", &[("", ""), ("x", "1")]),
            ("/a#frag?x", "/a", &[]),
            ("/a?x=1#f", "/a", &[("x", "1")]),
            ("/a\"b", "/a\"b", &[]),
            ("/a\u{0}b", "/a\u{0}b", &[]),
            ("/é", "/é", &[]),
            ("/a?q=é", "/a", &[("q", "é")]),
            ("/%ZZ", "/%ZZ", &[]),
            ("/a?q=%ZZ", "/a", &[("q", "%ZZ")]),
            ("/a?q=%", "/a", &[("q", "%")]),
            ("/a%", "/a%", &[]),
            ("//evil/x", "//evil/x", &[]),
            ("/a?x=a=b", "/a", &[("x", "a=b")]),
            ("/a|b", "/a|b", &[]),
            ("/a?x=[1]", "/a", &[("x", "[1]")]),
            ("/@:!$&'()*+,;=", "/@:!$&'()*+,;=", &[]),
            ("/a?q=/?:@", "/a", &[("q", "/?:@")]),
            ("/%00x", "/\u{0}x", &[]),
            ("/a?k%20=v%3D", "/a", &[("k ", "v=")]),
            ("/a??x", "/a", &[("?x", "")]),
            ("/%C3%A9", "/é", &[]),
            ("/%FF", "", &[]),
            ("/a?q=%FF", "/a", &[("q", "")]),
            ("/a%2Fb", "/a/b", &[]),
            ("/a?x=%2", "/a", &[("x", "%2")]),
            ("/%C3", "", &[]),
            ("/a?%FF=1", "/a", &[("", "1")]),
            ("/%2", "/%2", &[]),
            ("/a%2x%41", "/a%2x%41", &[]),
            ("/a?x=%41%4", "/a", &[("x", "%41%4")]),
            ("/a?", "/a", &[]),
            ("/a?#", "/a", &[]),
            ("/%25", "/%", &[]),
            ("/%25FF", "/%FF", &[]),
            ("/a?x=%2541", "/a", &[("x", "%41")]),
            ("/a?x=1&", "/a", &[("x", "1"), ("", "")]),
            ("/a?x=%00", "/a", &[("x", "\u{0}")]),
            ("/a?x=a%20b%FFc", "/a", &[("x", "")]),
            ("/%ED%A0%80", "", &[]),
            ("/a b%41", "/a b%41", &[]),
            ("/a%41?x=%2", "/aA", &[("x", "%2")]),
            ("/a%2?x=%41", "/a%2", &[("x", "A")]),
            ("/a?x=%41&y=%2", "/a", &[("x", "%41"), ("y", "%2")]),
            ("/a?x=%41&y=[", "/a", &[("x", "%41"), ("y", "[")]),
            ("/a?x=%41&y=%20+", "/a", &[("x", "A"), ("y", " +")]),
            ("/a[?x=%41", "/a[", &[("x", "A")]),
            ("/a?x=%41#%2", "/a", &[("x", "A")]),
            ("/a%41#[", "/aA", &[]),
            ("/é%41", "/é%41", &[]),
            ("/a?x=é%41", "/a", &[("x", "é%41")]),
            ("/a?x=%FF&y=%41", "/a", &[("x", ""), ("y", "A")]),
            ("/a?x=?%41", "/a", &[("x", "?A")]),
        ];
        for (target, path, query) in cases {
            let (got_path, got_query) = split_target(target);
            assert_eq!(got_path, *path, "{target:?}");
            let expected: HashMap<String, String> = query
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            assert_eq!(got_query, expected, "{target:?}");
        }
        let path_allowed =
            "!$&'()*+,-./0123456789:;=@ABCDEFGHIJKLMNOPQRSTUVWXYZ_abcdefghijklmnopqrstuvwxyz~";
        for b in 0x20u8..=0x7e {
            if b == b'#' || b == b'?' {
                continue;
            }
            let c = b as char;
            let (path, query) = split_target(&format!("/a{c}%41?x={c}%41"));
            assert_eq!(path.ends_with('A'), path_allowed.contains(c), "{c:?}");
            if c != '&' && c != '=' {
                let value = query.get("x").cloned().unwrap_or_default();
                assert_eq!(value.ends_with('A'), path_allowed.contains(c), "{c:?}");
            }
        }
    }
}
