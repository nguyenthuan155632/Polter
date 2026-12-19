//! Black-box wire contract shared with the sister implementations: malformed request lines,
//! header limits, framing conflicts, oversized bodies, chunked edge cases.

mod common;

use std::fs;

use common::*;

fn build_head(
    port: u16,
    path: &str,
    method: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Vec<u8> {
    let mut fields: Vec<(String, String)> = vec![("Host".into(), format!("127.0.0.1:{port}"))];
    for (k, v) in headers {
        fields.push((k.to_string(), v.to_string()));
    }
    let has_framing = fields.iter().any(|(k, _)| {
        k.eq_ignore_ascii_case("content-length") || k.eq_ignore_ascii_case("transfer-encoding")
    });
    if !has_framing && !body.is_empty() {
        fields.push(("Content-Length".into(), body.len().to_string()));
    }
    let mut out = format!("{method} {path} HTTP/1.1\r\n");
    for (k, v) in fields {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    out.into_bytes()
}

fn exchange(port: u16, raw: &[&[u8]]) -> WireResponse {
    let mut client = Client::connect(port).unwrap();
    for part in raw {
        let _ = client.write(part);
    }
    client.response(false).unwrap()
}

/// Status of the response, or `None` when the server's close reset the connection first.
fn status_or_reset(port: u16, raw: &[&[u8]]) -> Option<u16> {
    let mut client = Client::connect(port).unwrap();
    for part in raw {
        let _ = client.write(part);
    }
    match client.response(false) {
        Ok(response) => Some(response.status),
        Err(e) => {
            assert_eq!(e.kind(), std::io::ErrorKind::ConnectionReset, "{e}");
            None
        }
    }
}

fn chunked_encode(chunks: &[&[u8]], ext: &str, trailers: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, c) in chunks.iter().enumerate() {
        let suffix = if !ext.is_empty() && i == 0 {
            format!(";{ext}")
        } else {
            String::new()
        };
        out.extend_from_slice(format!("{:x}{suffix}\r\n", c.len()).as_bytes());
        out.extend_from_slice(c);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"0\r\n");
    for (k, v) in trailers {
        out.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out
}

#[test]
fn basic_routes_query_and_cookie() {
    let fx = Fixture::start("c01");
    let response = fx.get("/api/ping");
    assert_eq!(response.status, 200);
    assert!(response.headers["content-type"].contains("application/json"));
    assert_eq!(response.json_field("ok").as_deref(), Some("true"));

    let response = fx
        .request(
            "/api/query?k=hello%20world+1",
            "GET",
            &[("Cookie", "a=1"), ("cookie", "c=tok_99")],
            b"",
        )
        .unwrap();
    assert_eq!(response.status, 200);
    // '+' stays literal: only percent escapes are decoded.
    assert_eq!(response.json_field("k").as_deref(), Some("hello world+1"));
    assert_eq!(response.json_field("c").as_deref(), Some("tok_99"));

    let response = fx
        .request("/api/echo", "POST", &[], b"ping-pong-123")
        .unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"ping-pong-123");
    assert_eq!(response.headers["x-body-len"], "13");

    assert_eq!(fx.get("/unhandled").status, 404);
    let response = fx.get("/");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, INDEX);
    assert!(response.headers["content-type"].contains("text/html"));
}

#[test]
fn concurrent_mixed_requests() {
    let fx = std::sync::Arc::new(Fixture::start("c02"));
    let workers: Vec<_> = (0..36)
        .map(|i| {
            let fx = fx.clone();
            std::thread::spawn(move || match i % 5 {
                0 => assert_eq!(fx.get("/api/ping").status, 200),
                1 => {
                    let r = fx.get("/app.js");
                    assert_eq!(r.status, 200);
                    assert_eq!(r.body, b"fixture:app.js");
                }
                2 => {
                    let data = make_payload(32768 + i * 17);
                    let r = fx.request("/api/echo", "POST", &[], &data).unwrap();
                    assert_eq!(r.status, 200);
                    assert!(r.body == data);
                }
                3 => assert_eq!(fx.get(&format!("/does-not-exist-{i}")).status, 404),
                _ => {
                    let data = make_payload(131072 + i * 31);
                    let name = format!("conc-{i}.bin");
                    let chunks: Vec<&[u8]> = data.chunks(16384).collect();
                    let encoded = chunked_encode(&chunks, "", &[]);
                    let head = build_head(
                        fx.port,
                        "/api/upload",
                        "POST",
                        &[("X-Filename", &name), ("Transfer-Encoding", "chunked")],
                        &encoded,
                    );
                    let r = exchange(fx.port, &[&head, &encoded]);
                    assert_eq!(r.status, 200);
                    assert_eq!(r.size(), Some(data.len()));
                    assert!(fs::read(fx.uploads().join(&name)).unwrap() == data);
                }
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
}

#[test]
fn chunked_streaming_upload_large_and_varying_chunks() {
    let fx = Fixture::start("c03");
    let port = fx.port;
    let p17 = make_payload(17);
    let p4099 = make_payload(4099);
    let p65537 = make_payload(65537);
    let varying: Vec<&[u8]> = vec![b"a", b"bc", &p17, &p4099, &p65537, b"z"];
    let expected: Vec<u8> = varying.concat();
    let encoded = chunked_encode(&varying, "foo=bar", &[("X-Checksum", "deadbeef")]);
    let head = build_head(
        port,
        "/api/upload",
        "POST",
        &[
            ("X-Filename", "varying.bin"),
            ("Transfer-Encoding", "chunked"),
        ],
        &encoded,
    );
    let r = exchange(port, &[&head, &encoded]);
    assert_eq!(r.status, 200);
    assert_eq!(r.size(), Some(expected.len()));
    assert_eq!(
        fs::read(fx.uploads().join("varying.bin")).unwrap(),
        expected
    );

    let head = build_head(
        port,
        "/api/upload",
        "POST",
        &[
            ("X-Filename", "empty.bin"),
            ("Transfer-Encoding", "chunked"),
        ],
        b"0\r\n\r\n",
    );
    let r = exchange(port, &[&head, b"0\r\n\r\n"]);
    assert_eq!(r.status, 200);
    assert_eq!(r.size(), Some(0));
    assert_eq!(fs::read(fx.uploads().join("empty.bin")).unwrap(), b"");

    let large = make_payload(6 * 1024 * 1024 + 137);
    let sizes = [1usize, 7, 511, 4096, 65536, 131072, 262144];
    let mut chunks: Vec<&[u8]> = Vec::new();
    let mut off = 0;
    let mut ci = 0;
    while off < large.len() {
        let end = (off + sizes[ci % sizes.len()]).min(large.len());
        chunks.push(&large[off..end]);
        off = end;
        ci += 1;
    }
    let encoded = chunked_encode(&chunks, "", &[]);
    let head = build_head(
        port,
        "/api/upload",
        "POST",
        &[
            ("X-Filename", "large-chunked.bin"),
            ("Transfer-Encoding", "chunked"),
        ],
        &encoded,
    );
    let r = exchange(port, &[&head, &encoded]);
    assert_eq!(r.status, 200);
    assert_eq!(r.size(), Some(large.len()));
    assert!(fs::read(fx.uploads().join("large-chunked.bin")).unwrap() == large);

    let large_cl = make_payload(5 * 1024 * 1024 + 73);
    let head = build_head(
        port,
        "/api/upload",
        "POST",
        &[("X-Filename", "large-cl.bin")],
        &large_cl,
    );
    let r = exchange(port, &[&head, &large_cl]);
    assert_eq!(r.status, 200);
    assert_eq!(r.size(), Some(large_cl.len()));
    assert!(fs::read(fx.uploads().join("large-cl.bin")).unwrap() == large_cl);
}

#[test]
fn oversized_headers_and_oversized_non_streaming_body() {
    let fx = Fixture::start("c05");
    let port = fx.port;
    let huge = "A".repeat(70000);
    // The server answers 431 and closes with the rest of the head unread, so the client
    // may see the reset before the response.
    let head = build_head(port, "/api/ping", "GET", &[("X-Huge", &huge)], b"");
    assert!(matches!(status_or_reset(port, &[&head]), Some(431) | None));

    let names: Vec<String> = (0..40).map(|i| format!("X-Hdr-{i:03}")).collect();
    let value = "B".repeat(2048);
    let many: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), value.as_str())).collect();
    let head = build_head(port, "/api/ping", "GET", &many, b"");
    assert!(matches!(status_or_reset(port, &[&head]), Some(431) | None));

    let declared = (4 * 1024 * 1024 + 1).to_string();
    let head = build_head(
        port,
        "/api/echo",
        "POST",
        &[("Content-Length", &declared)],
        b"",
    );
    assert_eq!(exchange(port, &[&head]).status, 413);

    let over = make_payload(4 * 1024 * 1024 + 4096);
    let chunks: Vec<&[u8]> = over.chunks(65536).collect();
    let encoded = chunked_encode(&chunks, "", &[]);
    let head = build_head(
        port,
        "/api/echo",
        "POST",
        &[("Transfer-Encoding", "chunked")],
        &encoded,
    );
    assert_eq!(exchange(port, &[&head, &encoded]).status, 413);

    assert_eq!(fx.get("/api/ping").status, 200);
}

#[test]
fn malformed_http_content_length_and_invalid_hex_chunk() {
    let fx = Fixture::start("c07");
    let port = fx.port;
    for raw in [
        &b"BADREQUESTLINE\r\n\r\n"[..],
        b"GET /missing-version\r\n\r\n",
        b"GET / HTTP/9.9\r\nHost: 127.0.0.1\r\n\r\n",
        b"GET / HTTP/1.1\r\nMalformedHeaderWithoutColon\r\n\r\n",
    ] {
        assert_eq!(exchange(port, &[raw]).status, 400, "{raw:?}");
    }
    // The method token is not validated: a long method reaches the handler.
    let r = exchange(
        port,
        &[b"AAAAAAAAAAAAAAAAAAAA / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"],
    );
    assert_eq!(r.status, 405);

    for bad in ["invalid", "-1", "12abc", "99999999999999999999999999", ""] {
        let head = build_head(port, "/api/echo", "POST", &[("Content-Length", bad)], b"");
        assert_eq!(exchange(port, &[&head]).status, 400, "{bad:?}");
    }
    assert_eq!(
        exchange(port, &[b"POST /api/echo HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 3\r\nContent-Length: 9\r\n\r\nabc"]).status,
        400
    );
    assert_eq!(
        exchange(port, &[b"POST /api/upload HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Filename: tecl.bin\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\n0\r\n\r\n"]).status,
        400
    );
    assert!(!fx.uploads().join("tecl.bin").exists());

    let bad_chunks: [&[u8]; 4] = [
        b"zzzz\r\n",
        b"3xyz\r\nabc\r\n0\r\n\r\n",
        b"-1\r\n",
        b"3\r\nabcXX0\r\n\r\n",
    ];
    for (idx, chunk) in bad_chunks.iter().enumerate() {
        let name = format!("badchunk-{idx}.bin");
        let head = build_head(
            port,
            "/api/upload",
            "POST",
            &[("X-Filename", &name), ("Transfer-Encoding", "chunked")],
            b"",
        );
        assert_eq!(exchange(port, &[&head, chunk]).status, 400, "{idx}");
        assert!(!fx.uploads().join(&name).exists());
        let head = build_head(
            port,
            "/api/echo",
            "POST",
            &[("Transfer-Encoding", "chunked")],
            b"",
        );
        assert_eq!(exchange(port, &[&head, chunk]).status, 400, "{idx}");
    }
    assert_eq!(fx.get("/api/ping").status, 200);
}

#[test]
fn strict_transfer_encoding_and_nul_ctl_hardening() {
    let fx = Fixture::start("c08");
    let port = fx.port;
    for bad in [
        "gzip, chunked",
        "chunked, gzip",
        "chunked, chunked",
        "gzip",
        "",
    ] {
        let head = build_head(
            port,
            "/api/upload",
            "POST",
            &[("X-Filename", "badte.bin"), ("Transfer-Encoding", bad)],
            b"",
        );
        // The body is not read once the head is refused, so the close may reset the
        // connection before the answer is read.
        assert!(
            matches!(
                status_or_reset(port, &[&head, b"0\r\n\r\n"]),
                Some(400) | None
            ),
            "{bad:?}"
        );
        assert!(!fx.uploads().join("badte.bin").exists());
    }
    assert!(matches!(
        status_or_reset(port, &[b"POST /api/upload HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Filename: dupte.bin\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"]),
        Some(400) | None
    ));
    assert!(!fx.uploads().join("dupte.bin").exists());

    let body = b"3\r\nabc\r\n0\r\n\r\n";
    let head = build_head(
        port,
        "/api/echo",
        "POST",
        &[("Transfer-Encoding", "  CHUNKED  ")],
        body,
    );
    let r = exchange(port, &[&head, body]);
    assert_eq!(r.status, 200);
    assert_eq!(r.body, b"abc");

    // Only a NUL inside a header name is a framing error here; NUL in the target and control
    // bytes in values or in punctuation names are passed to the handler.
    assert_eq!(
        exchange(
            port,
            &[b"GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Fo\x00o: bar\r\n\r\n"]
        )
        .status,
        400
    );
    for raw in [
        &b"GET /api/ping\x00 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"[..],
        b"GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Foo: a\x00b\r\n\r\n",
        b"GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Ctl: a\x01b\r\n\r\n",
        b"GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Del: a\x7fb\r\n\r\n",
        b"GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nX(Bad): 1\r\n\r\n",
        b"GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nX/Bad: 1\r\n\r\n",
    ] {
        let status = exchange(port, &[raw]).status;
        assert!(status == 200 || status == 404, "{raw:?} -> {status}");
    }

    for (path, extra) in [
        ("/api/upload", Some(("X-Filename", "nulchunk.bin"))),
        ("/api/echo", None),
    ] {
        let mut headers = vec![("Transfer-Encoding", "chunked")];
        headers.extend(extra);
        let head = build_head(port, path, "POST", &headers, b"");
        assert_eq!(
            exchange(port, &[&head, b"3\x00\r\nabc\r\n0\r\n\r\n"]).status,
            400
        );
    }
    assert!(!fx.uploads().join("nulchunk.bin").exists());
}

#[test]
fn chunk_line_and_trailer_limits() {
    let fx = Fixture::start("limits");
    let port = fx.port;
    let head = build_head(
        port,
        "/api/echo",
        "POST",
        &[("Transfer-Encoding", "chunked")],
        b"",
    );
    let long_ext = format!("3;{}\r\nabc\r\n0\r\n\r\n", "e".repeat(300));
    assert_eq!(exchange(port, &[&head, long_ext.as_bytes()]).status, 400);
    let ok_ext = format!("3;{}\r\nabc\r\n0\r\n\r\n", "e".repeat(250));
    assert_eq!(exchange(port, &[&head, ok_ext.as_bytes()]).status, 200);
    let one_long = format!("0\r\nX: {}\r\n\r\n", "t".repeat(9000));
    assert_eq!(exchange(port, &[&head, one_long.as_bytes()]).status, 400);
    let many = format!(
        "0\r\n{}\r\n",
        format!("X: {}\r\n", "t".repeat(4000)).repeat(3)
    );
    assert_eq!(exchange(port, &[&head, many.as_bytes()]).status, 400);
    let fits = format!(
        "0\r\n{}\r\n",
        format!("X: {}\r\n", "t".repeat(4000)).repeat(2)
    );
    assert_eq!(exchange(port, &[&head, fits.as_bytes()]).status, 200);
}
