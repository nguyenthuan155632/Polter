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
    assert_eq!(h.declared_len, 5);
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
    assert_eq!(max.declared_len, 9_223_372_036_854_775_807);
    let te = head("POST / HTTP/1.1\r\nTransfer-Encoding:   CHUNKED  ").unwrap();
    assert!(te.chunked);
    let kelvin = head("POST / HTTP/1.1\r\nTransfer-Encoding: chun\u{212A}ed").unwrap();
    assert!(kelvin.chunked);
    assert!(
        head("POST / HTTP/1.1\r\nExpect: 100-Continue")
            .unwrap()
            .awaits_go_ahead
    );
    assert!(
        !head("PUT / HTTP/1.1\r\nExpect: 100-continue")
            .unwrap()
            .awaits_go_ahead
    );
}

#[test]
fn chunk_sizes() {
    assert_eq!(chunk_len_from_line(b"10000"), Ok(65536));
    assert_eq!(chunk_len_from_line(b"aF"), Ok(175));
    assert_eq!(chunk_len_from_line(b"3;foo=bar"), Ok(3));
    assert_eq!(chunk_len_from_line(b"3 \t;x"), Ok(3));
    assert_eq!(
        chunk_len_from_line(b"7fffffffffffffff"),
        Ok(i64::MAX as usize)
    );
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
        assert_eq!(chunk_len_from_line(bad), Err(400), "{bad:?}");
    }
}

#[test]
fn connection_close_option() {
    let mut h = HashMap::new();
    assert!(!asks_to_close(&h));
    for (value, expected) in [
        ("close", true),
        ("Keep-Alive, CLOSE", true),
        (" \u{3000}close\t", true),
        ("closed", false),
        ("keep-alive", false),
        (",,close,,", true),
    ] {
        h.insert("connection".to_string(), value.to_string());
        assert_eq!(asks_to_close(&h), expected, "{value:?}");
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
