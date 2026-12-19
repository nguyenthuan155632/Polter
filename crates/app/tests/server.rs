//! Route-level tests of the host HTTP server, transfers included, on an ephemeral loopback
//! port with a fixture handler.

mod common;

use std::fs;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use polter_http::TransferPacer;

#[test]
fn fragmented_headers_and_sequential_keep_alive() {
    let f = ServerFixture::start("fragmented");
    let mut client = Client::connect(f.port).unwrap();
    let bytes = format!("GET / HTTP/1.1\r\nhost: {}\r\n\r\n", f.authority()).into_bytes();
    let mut offset = 0;
    while offset < bytes.len() {
        let size = (offset % 3 + 1).min(bytes.len() - offset);
        client.write(&bytes[offset..offset + size]).unwrap();
        offset += size;
        std::thread::sleep(Duration::from_millis(1));
    }
    let first = client.response(false).unwrap();
    assert_eq!(first.status, 200);
    assert_eq!(first.body, INDEX);
    let body = br#"{"hello":"keep alive"}"#;
    client
        .write_str(&format!(
            "POST /api/offer HTTP/1.1\r\nhost: {}\r\norigin: {}\r\ncontent-length: {}\r\n\r\n",
            f.authority(),
            f.origin(),
            body.len()
        ))
        .unwrap();
    client.write(body).unwrap();
    let second = client.response(false).unwrap();
    assert_eq!(second.status, 200);
    assert_eq!(second.json().str("sha256"), Some(digest(body).as_str()));
    client
        .write_str(&format!(
            "HEAD /style.css HTTP/1.1\r\nHost: {}\r\n\r\n",
            f.authority()
        ))
        .unwrap();
    let third = client.response(true).unwrap();
    assert_eq!(third.status, 200);
    assert!(third.body.is_empty());
    client
        .write_str(&format!(
            "GET /app.js HTTP/1.1\r\nHost: {}\r\n\r\n",
            f.authority()
        ))
        .unwrap();
    assert_eq!(client.response(false).unwrap().body, b"fixture:app.js");
}

#[test]
fn expect_continue_curl_style_upload() {
    let f = ServerFixture::start("expect");
    let mut client = Client::connect(f.port).unwrap();
    let body = payload(64 * 1024);
    client
        .write_str(&format!(
            "POST /api/files/upload HTTP/1.1\r\nHost: {}\r\nOrigin: {}\r\nX-Filename: expect.bin\r\nContent-Length: {}\r\nExpect: 100-continue\r\n\r\n",
            f.authority(),
            f.origin(),
            body.len()
        ))
        .unwrap();
    assert!(
        client.readable(500),
        "server must send Continue before the client sends its body"
    );
    assert_eq!(client.response(false).unwrap().status, 100);
    client.write(&body).unwrap();
    let response = client.response(false).unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.json().int("size"), Some(body.len() as i64));
    assert_eq!(fs::read(f.uploads().join("expect.bin")).unwrap(), body);
}

#[test]
fn chunked_single_multiple_and_empty_uploads() {
    let f = ServerFixture::start("chunked");
    let cases: [&[&[u8]]; 3] = [&[b"hello"], &[b"one", b"two", b"three"], &[]];
    for chunks in cases {
        let mut client = Client::connect(f.port).unwrap();
        let name = format!("chunk-{}.bin", chunks.len());
        client
            .write_str(&format!(
                "POST /api/files/upload HTTP/1.1\r\nHost: {}\r\nOrigin: {}\r\nX-Filename: {name}\r\nTransfer-Encoding: chunked\r\n\r\n",
                f.authority(),
                f.origin()
            ))
            .unwrap();
        for chunk in chunks {
            client.write_str(&format!("{:x}\r\n", chunk.len())).unwrap();
            client.write(chunk).unwrap();
            client.write(b"\r\n").unwrap();
        }
        client.write(b"0\r\n\r\n").unwrap();
        let response = client.response(false).unwrap();
        let expected: Vec<u8> = chunks.concat();
        assert_eq!(response.status, 200);
        assert_eq!(response.json().int("size"), Some(expected.len() as i64));
        assert_eq!(fs::read(f.uploads().join(&name)).unwrap(), expected);
    }
}

#[test]
fn malformed_chunk_removes_partial_file_and_server_stays_healthy() {
    let f = ServerFixture::start("malformed");
    let mut client = Client::connect(f.port).unwrap();
    client
        .write_str(&format!(
            "POST /api/files/upload HTTP/1.1\r\nHost: {}\r\nOrigin: {}\r\nX-Filename: malformed.bin\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\ninvalid\r\n",
            f.authority(),
            f.origin()
        ))
        .unwrap();
    let response = client.response(false).unwrap();
    assert_eq!(response.status, 400);
    assert_eq!(
        response.json().str("error"),
        Some("Invalid HTTP request body.")
    );
    assert!(!f.uploads().join("malformed.bin").exists());
    assert_eq!(f.get("/").status, 200);
}

#[test]
fn lowercase_upload_headers_preserve_filename_and_body() {
    let f = ServerFixture::start("lowercase");
    let body = b"lowercase headers";
    let len = body.len().to_string();
    let (authority, origin) = (f.authority(), f.origin());
    let response = f.request(
        "/api/files/upload",
        "POST",
        &[
            ("host", &authority),
            ("origin", &origin),
            ("content-length", &len),
            ("x-filename", "lowercase.bin"),
            ("x-destination", "Downloads"),
        ],
        body,
    );
    assert_eq!(response.status, 200);
    let json = response.json();
    assert_eq!(json.str("name"), Some("lowercase.bin"));
    assert_eq!(json.str("destination"), Some("downloads"));
    assert_eq!(json.int("size"), Some(body.len() as i64));
    assert_eq!(
        json.keys().cloned().collect::<Vec<_>>(),
        ["name", "path", "destination", "size", "absolutePath"]
    );
    let saved = f.uploads().join("lowercase.bin");
    assert_eq!(json.str("absolutePath"), saved.to_str());
    assert_eq!(fs::read(saved).unwrap(), body);
}

#[test]
fn an_upload_answers_where_the_file_lasts_without_overwriting() {
    let f = ServerFixture::start("absolute");
    let origin = f.origin();
    let send = |name: &str, body: &[u8]| {
        f.request(
            "/api/files/upload",
            "POST",
            &[
                ("Origin", origin.as_str()),
                ("X-Filename", name),
                ("X-Destination", "downloads"),
            ],
            body,
        )
        .json()
    };
    let first = send("IMG_0001.jpg", b"first photo");
    let second = send("IMG_0001.jpg", b"second photo");
    let first_path = first.str("absolutePath").map(std::path::PathBuf::from);
    let second_path = second.str("absolutePath").map(std::path::PathBuf::from);
    assert_eq!(first_path, Some(f.uploads().join("IMG_0001.jpg")));
    assert_eq!(second_path, Some(f.uploads().join("IMG_0001 (1).jpg")));
    assert_eq!(fs::read(first_path.unwrap()).unwrap(), b"first photo");
    assert_eq!(fs::read(second_path.unwrap()).unwrap(), b"second photo");

    // Names from the phone are untrusted: no way out of the folder, no control characters.
    let sneaky = send("..%2F..%2Fphoto%0A%1B%7F.jpg", b"third photo");
    let saved = sneaky.str("absolutePath").unwrap().to_string();
    assert_eq!(
        std::path::PathBuf::from(&saved),
        f.uploads().join("photo___.jpg")
    );
    assert!(!saved.chars().any(char::is_control));
    assert_eq!(fs::read(&saved).unwrap(), b"third photo");
}

#[test]
fn large_content_length_streaming_upload() {
    let f = ServerFixture::start("large-cl");
    let body = payload(8 * 1024 * 1024 + 73);
    let origin = f.origin();
    let response = f.request(
        "/api/files/upload",
        "POST",
        &[("Origin", &origin), ("x-filename", "large.bin")],
        &body,
    );
    assert_eq!(response.status, 200);
    assert_eq!(response.json().int("size"), Some(body.len() as i64));
    assert_eq!(
        digest(&fs::read(f.uploads().join("large.bin")).unwrap()),
        digest(&body)
    );
}

#[test]
fn large_chunked_streaming_upload() {
    let f = ServerFixture::start("large-chunked");
    let body = payload(8 * 1024 * 1024 + 37);
    let mut client = Client::connect(f.port).unwrap();
    client
        .write_str(&format!(
            "POST /api/files/upload HTTP/1.1\r\nHost: {}\r\nOrigin: {}\r\nX-Filename: large-chunked.bin\r\nTransfer-Encoding: chunked\r\n\r\n",
            f.authority(),
            f.origin()
        ))
        .unwrap();
    for chunk in body.chunks(65536) {
        client.write_str(&format!("{:x}\r\n", chunk.len())).unwrap();
        client.write(chunk).unwrap();
        client.write(b"\r\n").unwrap();
    }
    client.write(b"0\r\n\r\n").unwrap();
    let response = client.response(false).unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.json().int("size"), Some(body.len() as i64));
    assert_eq!(
        digest(&fs::read(f.uploads().join("large-chunked.bin")).unwrap()),
        digest(&body)
    );
}

#[test]
fn disconnect_during_upload_cleans_partial_files() {
    let f = ServerFixture::start("disconnect");
    for reset in [false, true] {
        let mut client = Client::connect(f.port).unwrap();
        let name = format!("interrupted-{reset}.bin");
        let file = f.uploads().join(&name);
        client
            .write_str(&format!(
                "POST /api/files/upload HTTP/1.1\r\nHost: {}\r\nOrigin: {}\r\nX-Filename: {name}\r\nContent-Length: 8388608\r\n\r\n",
                f.authority(),
                f.origin()
            ))
            .unwrap();
        client.write(&payload(64 * 1024)).unwrap();
        assert!(
            eventually(|| fs::metadata(&file).map(|m| m.len() > 0).unwrap_or(false)),
            "upload must write bytes before disconnect"
        );
        client.close(reset);
        assert!(eventually(|| !file.exists()));
        assert_eq!(f.get("/").status, 200);
    }
}

#[test]
fn large_download_digest_utf8_disposition_and_unknown_token() {
    let f = ServerFixture::start("download");
    let body = payload(8 * 1024 * 1024 + 97);
    fs::write(f.root.join("download.bin"), &body).unwrap();
    let response = f.get("/api/files/download?token=known");
    assert_eq!(response.status, 200);
    assert_eq!(
        response.headers.get("content-type").map(String::as_str),
        Some("application/octet-stream")
    );
    let disposition = response
        .headers
        .get("content-disposition")
        .cloned()
        .unwrap();
    assert!(disposition.contains("attachment; filename=\"__ caf_.png\""));
    assert!(disposition.contains("filename*=UTF-8''%E6%96%87%E4%BB%B6%20caf%C3%A9.png"));
    assert_eq!(
        response.headers.get("x-frame-options").map(String::as_str),
        Some("DENY")
    );
    assert!(!response.headers.contains_key("x-content-type-options"));
    assert_eq!(digest(&response.body), digest(&body));
    assert_eq!(f.get("/api/files/download?token=unknown").status, 404);
    let missing = f.get("/api/files/download");
    assert_eq!(missing.status, 404);
    assert_eq!(
        missing.json().str("error"),
        Some("The file has been removed.")
    );
}

#[test]
fn download_rejects_fifo_without_waiting_for_writer() {
    let f = ServerFixture::start("fifo");
    let path = f.root.join("download.bin");
    let status = std::process::Command::new("/usr/bin/mkfifo")
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    let mut client = Client::connect(f.port).unwrap();
    client
        .write_str(&format!(
            "GET /api/files/download?token=known HTTP/1.1\r\nHost: {}\r\n\r\n",
            f.authority()
        ))
        .unwrap();
    assert!(client.readable(2000), "Download waited for a FIFO writer");
    assert_eq!(client.response(false).unwrap().status, 404);
}

#[test]
fn loopback_host_origin_and_funnel_security() {
    let f = ServerFixture::start("loopback");
    f.server
        .set_tailnet_link(Some("https://host.tailnet.test:7443"));
    assert_eq!(
        f.request("/", "GET", &[("Tailscale-Funnel-Request", "true")], b"")
            .status,
        403
    );
    let unknown = f.request("/", "GET", &[("Host", "unknown.test")], b"");
    assert_eq!(unknown.status, 403);
    assert_eq!(unknown.json().str("error"), Some("Unrecognized host name."));
    assert_eq!(
        f.request(
            "/",
            "GET",
            &[("Host", "unknown.test"), ("X-Forwarded-For", "100.64.0.9")],
            b""
        )
        .status,
        403
    );
    assert_eq!(
        f.request("/", "GET", &[("Host", "host.tailnet.test:7443")], b"")
            .status,
        403
    );
    let accepted = f.request(
        "/api/state",
        "GET",
        &[
            ("host", "host.tailnet.test:7443"),
            ("x-forwarded-for", "100.64.0.9"),
        ],
        b"",
    );
    assert_eq!(accepted.status, 200);
    assert_eq!(accepted.json().str("clientIP"), Some("100.64.0.9"));
    assert_eq!(accepted.json().bool("local"), Some(false));
    let last_hop = f.request(
        "/api/state",
        "GET",
        &[
            ("host", "host.tailnet.test:7443"),
            ("x-forwarded-for", "10.0.0.1, 100.64.0.7 ,"),
        ],
        b"",
    );
    assert_eq!(last_hop.json().str("clientIP"), Some("100.64.0.7"));
    assert_eq!(
        f.request(
            "/api/offer",
            "POST",
            &[
                ("Host", "host.tailnet.test:7443"),
                ("X-Forwarded-For", "100.64.0.9"),
                ("Origin", "https://host.tailnet.test:7443"),
            ],
            b"",
        )
        .status,
        200
    );
    assert_eq!(
        f.request(
            "/api/offer",
            "POST",
            &[
                ("Host", "host.tailnet.test:7443"),
                ("X-Forwarded-For", "100.64.0.9")
            ],
            b"",
        )
        .status,
        403
    );
    let bad_origins: [&[(&str, &str)]; 2] = [&[], &[("Origin", "http://attacker.test")]];
    for headers in bad_origins {
        let offer = f.request("/api/offer", "POST", headers, b"");
        assert_eq!(offer.status, 403);
        assert_eq!(
            offer.json().str("error"),
            Some("Open this action from Polter.")
        );
        assert_eq!(
            f.request("/api/files/upload", "POST", headers, b"").status,
            403
        );
    }
    let upper = f.origin().to_uppercase();
    assert_eq!(
        f.request("/api/offer", "POST", &[("origin", &upper)], b"")
            .status,
        200
    );
    // A GET carries no Origin: what a browser says about the page that made it decides.
    for (site, status) in [
        ("cross-site", 403),
        ("same-site", 403),
        ("same-origin", 200),
        ("none", 200),
    ] {
        let headers = [("Sec-Fetch-Site", site)];
        assert_eq!(
            f.request("/api/status", "GET", &headers, b"").status,
            status
        );
        assert_eq!(f.request("/", "GET", &headers, b"").status, 200);
    }
    let mut client = Client::connect(f.port).unwrap();
    client.write(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    let response = client.response(false).unwrap();
    assert_eq!(response.status, 403);
    assert_eq!(
        response.text(),
        r#"{"error":"This needs a private connection."}"#
    );
}

#[test]
fn direct_cookie_bootstrap_authentication_and_spoofed_forwarding() {
    let f = ServerFixture::start("direct-cookie");
    let port = unused_port();
    f.direct(port);
    let bootstrap = request_on(
        port,
        &format!("/?token={SECRET}&other=value"),
        "GET",
        &[],
        b"",
    )
    .unwrap();
    assert_eq!(bootstrap.status, 200);
    assert_eq!(
        bootstrap.headers.get("referrer-policy").map(String::as_str),
        Some("no-referrer")
    );
    assert_eq!(
        bootstrap.headers.get("cache-control").map(String::as_str),
        Some("no-store")
    );
    let cookie = bootstrap.headers.get("set-cookie").cloned().unwrap();
    assert_eq!(
        cookie,
        format!("polter_direct={SECRET}; HttpOnly; SameSite=Lax; Path=/")
    );

    let redirect = request_on(port, &format!("/app.js?token={SECRET}"), "GET", &[], b"").unwrap();
    assert_eq!(redirect.status, 302);
    assert_eq!(
        redirect.headers.get("location").map(String::as_str),
        Some("/app.js")
    );
    assert!(redirect.headers.contains_key("set-cookie"));
    let missing = request_on(
        port,
        &format!("/missing.js?token={SECRET}"),
        "GET",
        &[],
        b"",
    )
    .unwrap();
    assert_eq!(missing.status, 302);
    assert_eq!(
        missing.headers.get("location").map(String::as_str),
        Some("/missing.js")
    );
    assert_eq!(
        missing.headers.get("cache-control").map(String::as_str),
        Some("no-store")
    );

    let denied = request_on(port, "/api/state", "GET", &[], b"").unwrap();
    assert_eq!(denied.status, 401);
    assert_eq!(denied.json().bool("authRequired"), Some(true));
    let cookie_header = format!("other=a; polter_direct={SECRET}");
    let authenticated = request_on(
        port,
        "/api/state",
        "GET",
        &[
            ("cookie", &cookie_header),
            ("x-forwarded-for", "203.0.113.5"),
        ],
        b"",
    )
    .unwrap();
    assert_eq!(authenticated.status, 200);
    let json = authenticated.json();
    assert_eq!(json.bool("direct"), Some(true));
    assert_eq!(json.bool("local"), Some(false));
    assert_eq!(json.str("clientIP"), Some("127.0.0.1"));
    assert_eq!(json.str("token"), Some(SECRET));
    assert_eq!(
        request_on(
            port,
            "/",
            "GET",
            &[("Tailscale-Funnel-Request", "true")],
            b""
        )
        .unwrap()
        .status,
        403
    );
    let direct_origin = format!("http://127.0.0.1:{port}");
    let only_cookie = format!("polter_direct={SECRET}");
    for headers in [
        vec![("Cookie", only_cookie.as_str())],
        vec![
            ("Cookie", only_cookie.as_str()),
            ("Origin", "http://wrong.test"),
        ],
    ] {
        assert_eq!(
            request_on(port, "/api/offer", "POST", &headers, b"")
                .unwrap()
                .status,
            403
        );
    }
    let auth = request_on(
        port,
        "/api/auth",
        "POST",
        &[("origin", &direct_origin)],
        format!("{{\"token\":\"{SECRET}\"}}").as_bytes(),
    )
    .unwrap();
    assert_eq!(auth.status, 200);
    assert_eq!(auth.text(), r#"{"ok":true}"#);
    assert!(auth.headers.contains_key("set-cookie"));
    let wrong_origin = request_on(
        port,
        "/api/auth",
        "POST",
        &[("origin", "http://x.test")],
        b"{}",
    )
    .unwrap();
    assert_eq!(wrong_origin.status, 403);
}

#[test]
fn direct_file_routes_require_cookie_and_matching_origin() {
    let f = ServerFixture::start("direct-files");
    let port = unused_port();
    f.direct(port);
    let direct_origin = format!("http://127.0.0.1:{port}");
    let body = payload(32 * 1024);
    fs::write(f.root.join("download.bin"), &body).unwrap();
    for path in ["/api/files/upload", "/api/files/download?token=known"] {
        let method = if path.contains("upload") {
            "POST"
        } else {
            "GET"
        };
        let response = request_on(port, path, method, &[("Origin", &direct_origin)], b"").unwrap();
        assert_eq!(response.status, 401);
        assert_eq!(response.json().bool("authRequired"), Some(true));
    }
    let cookie = format!("polter_direct={SECRET}");
    assert_eq!(
        request_on(
            port,
            "/api/files/upload",
            "POST",
            &[("Cookie", &cookie)],
            b""
        )
        .unwrap()
        .status,
        403
    );
    let uploaded = request_on(
        port,
        "/api/files/upload",
        "POST",
        &[
            ("cookie", &cookie),
            ("origin", &direct_origin),
            ("x-filename", "direct.bin"),
        ],
        &body,
    )
    .unwrap();
    assert_eq!(uploaded.status, 200);
    assert_eq!(uploaded.json().int("size"), Some(body.len() as i64));
    assert_eq!(fs::read(f.uploads().join("direct.bin")).unwrap(), body);
    let downloaded = request_on(
        port,
        "/api/files/download?token=known",
        "GET",
        &[("Cookie", &cookie)],
        b"",
    )
    .unwrap();
    assert_eq!(downloaded.status, 200);
    assert_eq!(downloaded.body, body);
    assert_eq!(
        request_on(
            port,
            "/api/files/download?token=unknown",
            "GET",
            &[("Cookie", &cookie)],
            b""
        )
        .unwrap()
        .status,
        404
    );
}

#[test]
fn direct_auth_rate_limit_uses_peer_not_spoofed_forwarded_for() {
    let f = ServerFixture::start("rate-limit");
    let port = unused_port();
    f.direct(port);
    let origin = format!("http://127.0.0.1:{port}");
    for attempt in 0..6 {
        let forwarded = format!("203.0.113.{attempt}");
        let response = request_on(
            port,
            "/api/auth",
            "POST",
            &[("Origin", &origin), ("X-Forwarded-For", &forwarded)],
            br#"{"token":"wrong"}"#,
        )
        .unwrap();
        assert_eq!(response.status, if attempt < 5 { 401 } else { 429 });
        assert_eq!(response.json().bool("authRequired"), Some(true));
    }
    let bootstrap = request_on(port, "/?token=wrong", "GET", &[], b"").unwrap();
    assert_eq!(bootstrap.status, 429);
    assert_eq!(
        bootstrap.json().str("error"),
        Some("Too many wrong passcodes. Wait a minute and try again.")
    );
}

#[test]
fn chunked_json_body_limits() {
    let f = ServerFixture::start("chunked-json");
    let gate_port = unused_port();
    f.direct(gate_port);
    let post = |path: &str, port: u16, chunks: &[&str], ending: &str| {
        let mut client = Client::connect(port).unwrap();
        let host = format!("127.0.0.1:{port}");
        client
            .write_str(&format!(
                "POST {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\nTransfer-Encoding: chunked\r\n\r\n"
            ))
            .unwrap();
        for chunk in chunks {
            client
                .write_str(&format!("{:x}\r\n{chunk}\r\n", chunk.len()))
                .unwrap();
        }
        client.write_str(ending).unwrap();
        client.response(false).unwrap()
    };
    let json = format!("{{\"token\":\"{SECRET}\"}}");
    assert_eq!(
        post("/api/auth", gate_port, &[&json], "0\r\n\r\n").status,
        200
    );
    let spaces = " ".repeat(4095);
    assert_eq!(
        post("/api/auth", gate_port, &["{}", &spaces], "").status,
        413
    );
    assert_eq!(
        post("/api/auth", gate_port, &["{"], "0\r\n\r\n").status,
        400
    );
    let response = post("/api/offer", f.port, &["{", "}"], "0\r\n\r\n");
    assert_eq!(response.status, 200);
    assert_eq!(response.json().str("sha256"), Some(digest(b"{}").as_str()));
    assert_eq!(
        post("/api/offer", f.port, &["{}"], "invalid\r\n").status,
        400
    );
}

#[test]
fn api_body_size_limits() {
    let f = ServerFixture::start("limits");
    let origin = f.origin();
    let limit = 512 * 1024;
    assert_eq!(
        f.request(
            "/api/offer",
            "POST",
            &[("Origin", &origin)],
            &payload(limit)
        )
        .status,
        200
    );
    let too_large = f.request(
        "/api/offer",
        "POST",
        &[("Origin", &origin)],
        &payload(limit + 1),
    );
    assert_eq!(too_large.status, 413);
    assert_eq!(
        too_large.json().str("error"),
        Some("The request body is over the size limit.")
    );
    let accepted = f.request(
        "/api/clipboard",
        "POST",
        &[("Origin", &origin)],
        &payload(1024 * 1024),
    );
    assert_eq!(accepted.status, 200);
    assert_eq!(accepted.json().int("size"), Some(1024 * 1024));
    let clipboard_limit = 12 * 1024 * 1024 + 4096;
    assert_eq!(
        f.request(
            "/api/clipboard",
            "POST",
            &[("Origin", &origin)],
            &payload(clipboard_limit)
        )
        .status,
        200
    );
    let declared = (clipboard_limit + 1).to_string();
    assert_eq!(
        f.request(
            "/api/clipboard",
            "POST",
            &[("Origin", &origin), ("Content-Length", &declared)],
            b""
        )
        .status,
        413
    );
}

#[test]
fn static_routes_mime_types_head_and_traversal() {
    let f = ServerFixture::start("static");
    for path in ["/", "/display/1", "/display/1/window/123"] {
        let response = f.get(path);
        assert_eq!(response.status, 200);
        assert_eq!(response.body, INDEX);
        assert_eq!(
            response.headers.get("content-type").map(String::as_str),
            Some("text/html; charset=utf-8")
        );
        assert_eq!(
            response.headers.get("x-frame-options").map(String::as_str),
            Some("DENY")
        );
        assert_eq!(
            response
                .headers
                .get("x-content-type-options")
                .map(String::as_str),
            Some("nosniff")
        );
        assert_eq!(
            response.headers.get("cache-control").map(String::as_str),
            Some("no-store")
        );
    }
    for (file, mime) in [
        ("app.js", "text/javascript"),
        ("style.css", "text/css"),
        ("image.webp", "image/webp"),
        ("icon.png", "image/png"),
        ("icon.svg", "image/svg+xml"),
        ("app.webmanifest", "application/manifest+json"),
    ] {
        let response = f.get(&format!("/{file}"));
        assert_eq!(response.status, 200);
        assert_eq!(
            response.headers.get("content-type").map(String::as_str),
            Some(mime)
        );
        assert_eq!(response.body, format!("fixture:{file}").into_bytes());
        let head = f.request(&format!("/{file}"), "HEAD", &[], b"");
        assert_eq!(head.status, 200);
        assert!(head.body.is_empty());
    }
    for path in [
        "/../Info.plist",
        "/%2e%2e/Info.plist",
        "/sub/file.js",
        "/missing.js",
        "/index.html",
    ] {
        assert_eq!(f.get(path).status, 404, "{path}");
    }
    assert_eq!(f.get("/Info.plist").json().str("error"), Some("Not found."));
    assert_eq!(
        f.get("/missing.js").json().str("error"),
        Some("No such page or file.")
    );
    let post = f.request("/app.js", "POST", &[], b"");
    assert_eq!(post.status, 405);
    assert_eq!(
        post.json().str("error"),
        Some("That HTTP method is not allowed here.")
    );
}

#[test]
fn the_hub_page_is_served_to_this_computer_only() {
    let f = ServerFixture::start("hub");
    f.server
        .set_tailnet_link(Some("https://host.tailnet.test:7443"));
    let local = f.get("/hub");
    assert_eq!(local.status, 200);
    assert_eq!(
        local.headers.get("content-type").map(String::as_str),
        Some("text/html; charset=utf-8")
    );
    assert!(local.text().contains("/src/hub/main.js"));
    let remote = f.request(
        "/hub",
        "GET",
        &[
            ("Host", "host.tailnet.test:7443"),
            ("X-Forwarded-For", "100.64.0.9"),
        ],
        b"",
    );
    assert_eq!(remote.status, 404);
    assert!(!remote.text().contains("<html"));
    assert_eq!(f.request("/hub", "POST", &[], b"").status, 405);
}

#[test]
fn embedded_viewer_is_served_with_nested_paths() {
    let web = polter_app::web::WebAssets::embedded();
    let Some(index) = web.index.as_ref() else {
        return;
    };
    assert!(std::str::from_utf8(index).unwrap().contains("<script"));
    assert_eq!(
        web.files.get("/src/main.js").map(|f| f.mime),
        Some("text/javascript")
    );
    assert_eq!(
        web.files.get("/manifest.webmanifest").map(|f| f.mime),
        Some("application/manifest+json")
    );
    assert_eq!(
        web.apple_touch_icon.as_deref(),
        Some("/assets/polter-icon-180.png")
    );
    let png = web.apple_touch_icon_png().unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 180);
    assert!(web.files.keys().all(|p| !p.starts_with("/tests/")));
}

#[test]
fn direct_hot_port_swap_and_occupied_port_rollback() {
    let f = ServerFixture::start("hot-swap");
    let first = unused_port();
    f.direct(first);
    assert_eq!(request_on(first, "/", "GET", &[], b"").unwrap().status, 200);
    let second = unused_port();
    f.direct(second);
    assert_eq!(
        request_on(second, "/", "GET", &[], b"").unwrap().status,
        200
    );
    assert!(Client::connect(first).is_err());
    assert_eq!(f.server.gate_port(), Some(second));
    let occupied = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let occupied_port = occupied.local_addr().unwrap().port();
    assert!(f.direct_with(occupied_port, "replacement-token").is_err());
    let cookie = format!("polter_direct={SECRET}");
    assert_eq!(
        request_on(second, "/api/state", "GET", &[("Cookie", &cookie)], b"")
            .unwrap()
            .status,
        200
    );
    assert_eq!(
        request_on(
            second,
            "/api/state",
            "GET",
            &[("Cookie", "polter_direct=replacement-token")],
            b""
        )
        .unwrap()
        .status,
        401
    );
    f.server
        .apply_gate(&polter_net::LanAccess::default())
        .unwrap();
    assert!(Client::connect(second).is_err());
    assert_eq!(f.get("/").status, 200);
}

#[test]
fn ambiguous_and_invalid_framing_closes_before_pipelined_sentinel() {
    let f = ServerFixture::start("framing");
    for fields in [
        "Content-Length: 1\r\nContent-Length: 2",
        "Content-Length: 1\r\nTransfer-Encoding: chunked",
        "Content-Length: -1",
        "Content-Length: 18446744073709551616",
        "Content-Length: invalid",
        "Transfer-Encoding: gzip",
    ] {
        let mut client = Client::connect(f.port).unwrap();
        client
            .write_str(&format!(
                "POST /api/files/upload HTTP/1.1\r\nHost: {a}\r\nOrigin: {o}\r\nX-Filename: sentinel.bin\r\n{fields}\r\n\r\nGET /api/status HTTP/1.1\r\nHost: {a}\r\n\r\n",
                a = f.authority(),
                o = f.origin()
            ))
            .unwrap();
        let response = client.response(false).unwrap();
        assert_eq!(response.status, 400, "{fields}");
        assert_eq!(
            response.headers.get("connection").map(String::as_str),
            Some("close")
        );
        assert!(client.response(false).is_err(), "{fields}");
        assert!(!f.uploads().join("sentinel.bin").exists());
    }
    assert_eq!(f.get("/api/status").status, 200);
}

#[test]
fn coalesced_keep_alive_and_rejected_post_closes_with_unread_body() {
    let f = ServerFixture::start("coalesced");
    let mut client = Client::connect(f.port).unwrap();
    client
        .write_str(&format!(
            "GET /app.js HTTP/1.1\r\nHost: {a}\r\n\r\nPOST /api/offer HTTP/1.1\r\nHost: {a}\r\nOrigin: {o}\r\nContent-Length: 3\r\n\r\nabcGET /api/status HTTP/1.1\r\nHost: {a}\r\nConnection: close\r\n\r\n",
            a = f.authority(),
            o = f.origin()
        ))
        .unwrap();
    assert_eq!(client.response(false).unwrap().body, b"fixture:app.js");
    assert_eq!(client.response(false).unwrap().json().int("size"), Some(3));
    assert_eq!(
        client.response(false).unwrap().json().str("path"),
        Some("/api/status")
    );
    assert!(client.response(false).is_err());

    let mut rejected = Client::connect(f.port).unwrap();
    rejected
        .write_str(&format!(
            "POST /api/offer HTTP/1.1\r\nHost: {a}\r\nContent-Length: 3\r\n\r\nabcGET /api/status HTTP/1.1\r\nHost: {a}\r\n\r\n",
            a = f.authority()
        ))
        .unwrap();
    let response = rejected.response(false).unwrap();
    assert_eq!(response.status, 403);
    assert_eq!(
        response.headers.get("connection").map(String::as_str),
        Some("close")
    );
    assert!(rejected.response(false).is_err());
}

#[test]
fn wrong_empty_and_rotated_direct_cookies() {
    let f = ServerFixture::start("cookies");
    let port = unused_port();
    f.direct(port);
    for cookie in ["polter_direct=wrong", "polter_direct="] {
        assert_eq!(
            request_on(port, "/api/state", "GET", &[("Cookie", cookie)], b"")
                .unwrap()
                .status,
            401
        );
    }
    f.direct_with(port, "rotated-token").unwrap();
    let old = format!("polter_direct={SECRET}");
    assert_eq!(
        request_on(port, "/api/state", "GET", &[("Cookie", &old)], b"")
            .unwrap()
            .status,
        401
    );
    let response = request_on(
        port,
        "/api/state",
        "GET",
        &[("Cookie", "polter_direct=rotated-token")],
        b"",
    )
    .unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.json().str("token"), Some("rotated-token"));
}

#[test]
fn disabled_direct_listener_answers_disabled() {
    let f = ServerFixture::start("disabled");
    let port = unused_port();
    f.direct_with(port, "").unwrap();
    let response = request_on(port, "/", "GET", &[], b"").unwrap();
    assert_eq!(response.status, 403);
    assert_eq!(
        response.json().str("error"),
        Some("Direct Network is turned off.")
    );
}

#[test]
fn chunked_premature_eof_cleans_partial_file() {
    let f = ServerFixture::start("premature");
    let mut client = Client::connect(f.port).unwrap();
    let file = f.uploads().join("unterminated.bin");
    client
        .write_str(&format!(
            "POST /api/files/upload HTTP/1.1\r\nHost: {}\r\nOrigin: {}\r\nX-Filename: unterminated.bin\r\nTransfer-Encoding: chunked\r\n\r\n10000\r\n",
            f.authority(),
            f.origin()
        ))
        .unwrap();
    client.write(&payload(65536)).unwrap();
    client.write(b"\r\n").unwrap();
    assert!(eventually(|| fs::metadata(&file)
        .map(|m| m.len() == 65536)
        .unwrap_or(false)));
    client.close(false);
    assert!(eventually(|| !file.exists()));
    assert_eq!(f.get("/api/status").status, 200);
}

#[test]
fn oversized_header_closes_and_fresh_connection_works() {
    let f = ServerFixture::start("oversized");
    let mut client = Client::connect(f.port).unwrap();
    client
        .write_str(&format!(
            "GET / HTTP/1.1\r\nHost: {}\r\nX-Large: {}\r\n\r\n",
            f.authority(),
            "a".repeat(33000)
        ))
        .unwrap();
    let response = client.response(false).unwrap();
    assert_eq!(response.status, 431);
    assert_eq!(
        response.headers.get("connection").map(String::as_str),
        Some("close")
    );
    assert!(client.response(false).is_err());
    assert_eq!(f.get("/api/status").status, 200);
}

/// Descriptors of this process open on `path` (through `/dev/fd`, so Unix only).
#[cfg(unix)]
fn open_descriptors_for(path: &std::path::Path) -> usize {
    let Ok(expected) = fs::metadata(path) else {
        return 0;
    };
    let Ok(entries) = fs::read_dir("/dev/fd") else {
        return 0;
    };
    entries
        .flatten()
        .filter(|e| {
            fs::metadata(e.path())
                .map(|m| m.ino() == expected.ino() && m.len() == expected.len())
                .unwrap_or(false)
        })
        .count()
}

#[cfg(unix)]
#[test]
fn stalled_download_allows_other_connections_and_releases_file() {
    let f = ServerFixture::start("stalled");
    let file = f.root.join("download.bin");
    let handle = fs::File::create(&file).unwrap();
    handle.set_len(64 * 1024 * 1024).unwrap();
    drop(handle);
    let mut client = Client::connect(f.port).unwrap();
    client
        .write_str(&format!(
            "GET /api/files/download?token=known HTTP/1.1\r\nHost: {}\r\n\r\n",
            f.authority()
        ))
        .unwrap();
    assert!(client.readable(1000));
    assert_eq!(client.response(true).unwrap().status, 200);
    assert!(eventually(|| open_descriptors_for(&file) > 0));
    assert_eq!(open_descriptors_for(&file), 1);
    let start = Instant::now();
    assert_eq!(f.get("/api/status").status, 200);
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(
        open_descriptors_for(&file),
        1,
        "download must remain stalled while status completes"
    );
    client.close(true);
    assert!(eventually(|| open_descriptors_for(&file) == 0));
    assert_eq!(f.get("/api/status").status, 200);
}

#[test]
fn twenty_concurrent_mixed_requests() {
    let f = ServerFixture::start("concurrent");
    let port = f.port;
    let origin = f.origin();
    let uploads = f.uploads();
    let threads: Vec<_> = (0..20)
        .map(|i| {
            let origin = origin.clone();
            let uploads = uploads.clone();
            std::thread::spawn(move || {
                let upload = i % 3 == 2;
                if upload {
                    let body = payload(128 * 1024 + i);
                    let name = format!("concurrent-{i}.bin");
                    let response = request_on(
                        port,
                        "/api/files/upload",
                        "POST",
                        &[("Origin", &origin), ("X-Filename", &name)],
                        &body,
                    )
                    .unwrap();
                    assert_eq!(response.status, 200);
                    assert_eq!(response.json().int("size"), Some(body.len() as i64));
                    assert_eq!(
                        digest(&fs::read(uploads.join(&name)).unwrap()),
                        digest(&body)
                    );
                } else if i % 3 == 0 {
                    let response = request_on(port, "/style.css", "GET", &[], b"").unwrap();
                    assert_eq!(response.status, 200);
                    assert_eq!(response.body, b"fixture:style.css");
                } else {
                    let response = request_on(port, "/api/state", "GET", &[], b"").unwrap();
                    assert_eq!(response.status, 200);
                    assert_eq!(response.json().str("path"), Some("/api/state"));
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
}

#[test]
fn apple_touch_icon_served_from_provider_with_cache_header() {
    let png = b"\x89PNG\r\n\x1a\nfixture".to_vec();
    let f = ServerFixture::build("icon", Some(png.clone()), Arc::new(TransferPacer::new()));
    let response = f.get("/icon-180.png");
    assert_eq!(response.status, 200);
    assert_eq!(
        response.headers.get("content-type").map(String::as_str),
        Some("image/png")
    );
    assert_eq!(
        response.headers.get("cache-control").map(String::as_str),
        Some("public, max-age=86400")
    );
    assert_eq!(response.body, png);
    let plain = ServerFixture::start("no-icon");
    assert_eq!(plain.get("/icon-180.png").status, 404);
}

#[test]
fn stop_unblocks_congested_paced_transfer() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let offset = Arc::new(AtomicU64::new(0));
    let clock = offset.clone();
    let pacer = Arc::new(TransferPacer::with_clock(move || {
        polter_http::pacer::uptime_ns().wrapping_add(clock.load(Ordering::SeqCst))
    }));
    pacer.session_started();
    pacer.note_congestion();
    for _ in 0..2 {
        offset.fetch_add(TransferPacer::CUT_HOLD_NS, Ordering::SeqCst);
        pacer.note_congestion();
    }
    assert_eq!(pacer.ceiling(), TransferPacer::LOWEST_CEILING_BPS);
    let delay = pacer.wait_for(3 * 1024 * 1024);
    assert!(delay > 4_000_000_000, "pacer must be in debt: {delay}");
    let mut f = ServerFixture::build("stop-paced", None, pacer.clone());
    fs::write(f.root.join("download.bin"), payload(256 * 1024)).unwrap();
    let mut client = Client::connect(f.port).unwrap();
    client
        .write_str(&format!(
            "GET /api/files/download?token=known HTTP/1.1\r\nHost: {}\r\n\r\n",
            f.authority()
        ))
        .unwrap();
    assert!(client.readable(1000));
    assert_eq!(client.response(true).unwrap().status, 200);
    std::thread::sleep(Duration::from_millis(30));
    let start = Instant::now();
    f.stop();
    assert!(start.elapsed() < Duration::from_millis(500));
}

#[test]
fn relative_path_and_transfer_id_upload_headers() {
    let f = ServerFixture::start("relative");
    let origin = f.origin();
    let body = b"nested folder payload";
    let response = f.request(
        "/api/files/upload",
        "POST",
        &[
            ("Origin", &origin),
            ("X-Filename", "file.txt"),
            ("X-Relative-Path", "My%20Folder/sub/file.txt"),
            ("X-Transfer-Id", "job_42-abc"),
            ("X-Destination", "clipboard"),
        ],
        body,
    );
    assert_eq!(response.status, 200);
    let json = response.json();
    assert_eq!(json.str("name"), Some("file.txt"));
    assert_eq!(json.str("path"), Some("job_42-abc/My Folder/sub/file.txt"));
    assert_eq!(json.str("destination"), Some("clipboard"));
    // Clipboard staging is swept: there is no lasting place to give.
    assert!(!json.contains_key("absolutePath"));
    assert_eq!(json.int("size"), Some(body.len() as i64));
    assert_eq!(
        fs::read(f.uploads().join("job_42-abc/My Folder/sub/file.txt")).unwrap(),
        body
    );
    let bad = f.request(
        "/api/files/upload",
        "POST",
        &[
            ("Origin", &origin),
            ("X-Filename", "evil.txt"),
            ("X-Relative-Path", "../evil.txt"),
            ("X-Destination", "downloads"),
        ],
        body,
    );
    assert_eq!(bad.status, 400);
}

#[test]
fn directory_entry_upload_and_folder_collision_reservation() {
    let f = ServerFixture::start("collision");
    let origin = f.origin();
    let upload = |name: &str, kind: Option<&str>, rel: &str, id: &str, body: &[u8]| {
        let mut headers = vec![
            ("Origin", origin.as_str()),
            ("X-Filename", name),
            ("X-Relative-Path", rel),
            ("X-Transfer-Id", id),
            ("X-Destination", "downloads"),
        ];
        if let Some(kind) = kind {
            headers.push(("X-Entry-Type", kind));
        }
        f.request("/api/files/upload", "POST", &headers, body)
    };
    let r1 = upload("a.txt", None, "Project/a.txt", "drop-1", b"drop 1 file");
    assert_eq!(r1.status, 200);
    assert_eq!(r1.json().str("path"), Some("Project/a.txt"));
    let r1_empty = upload("empty", Some("directory"), "Project/empty", "drop-1", b"");
    assert_eq!(r1_empty.status, 200);
    assert_eq!(r1_empty.json().str("name"), Some("empty"));
    assert_eq!(r1_empty.json().str("path"), Some("Project/empty"));
    assert_eq!(r1_empty.json().int("size"), Some(0));
    assert!(f.uploads().join("Project/empty").is_dir());
    let r2 = upload("a.txt", None, "Project/a.txt", "drop-2", b"drop 2 file");
    assert_eq!(r2.status, 200);
    assert_eq!(r2.json().str("path"), Some("Project (1)/a.txt"));
    let r2_empty = upload("empty", Some("Directory"), "Project/empty", "drop-2", b"");
    assert_eq!(r2_empty.status, 200);
    assert_eq!(r2_empty.json().str("path"), Some("Project (1)/empty"));
    assert!(f.uploads().join("Project (1)/empty").is_dir());
    assert_eq!(
        fs::read(f.uploads().join("Project/a.txt")).unwrap(),
        b"drop 1 file"
    );
    assert_eq!(
        fs::read(f.uploads().join("Project (1)/a.txt")).unwrap(),
        b"drop 2 file"
    );
}

#[test]
fn window_stills_pass_the_same_access_checks_as_the_window_list() {
    struct Still;
    impl polter_app::thumbnail::StillCamera for Still {
        fn capture(
            &self,
            _window: u32,
            _width: u32,
        ) -> Result<Vec<u8>, polter_app::thumbnail::StillError> {
            Ok(vec![0xFF, 0xD8, 0xFF, 0xD9])
        }
    }
    let host = host_fixture_stills(
        "stills-access",
        Some(Arc::new(OneWindow)),
        Some(Arc::new(Still)),
        true,
    );
    let handler = host.host.clone();
    let f = ServerFixture::serving("stills-access", Arc::new(move |call| handler.handle(call)));
    let path = "/api/windows/42/thumbnail?width=200";
    let ok = f.get(path);
    assert_eq!(ok.status, 200);
    assert_eq!(ok.body, [0xFF, 0xD8, 0xFF, 0xD9]);
    assert_eq!(
        ok.headers.get("cache-control").map(String::as_str),
        Some("no-store")
    );
    assert_eq!(f.get("/api/windows").status, 200);
    for headers in [
        vec![("Host", "evil.example")],
        vec![("Tailscale-Funnel-Request", "true")],
        vec![("X-Forwarded-For", "203.0.113.5")],
    ] {
        assert_eq!(f.request(path, "GET", &headers, b"").status, 403);
        assert_eq!(f.request("/api/windows", "GET", &headers, b"").status, 403);
    }
}

/// One shareable window, 42.
struct OneWindow;

impl polter_app::window::WindowSystem for OneWindow {
    fn list(&self) -> Vec<polter_app::window::WindowInfo> {
        vec![polter_app::window::WindowInfo {
            id: 42,
            pid: 4242,
            app: "Ghostty".into(),
            title: "~".into(),
            frame: polter_app::window::Rect::new(0.0, 0.0, 800.0, 600.0),
            display: 1,
            on_screen: true,
        }]
    }
    fn window(&self, id: u32) -> Option<polter_app::window::WindowInfo> {
        self.list().into_iter().find(|w| w.id == id)
    }
    fn visible_area(&self, _display: u32) -> Option<polter_app::window::Rect> {
        None
    }
    fn display_bounds(&self, _display: u32) -> Option<polter_app::window::Rect> {
        None
    }
    fn can_arrange(&self) -> bool {
        false
    }
    fn is_full_screen(&self, _window: &polter_app::window::WindowInfo) -> bool {
        false
    }
    fn set_frame(
        &self,
        _window: &polter_app::window::WindowInfo,
        _frame: polter_app::window::Rect,
    ) -> Option<polter_app::window::Rect> {
        None
    }
    fn front_window(&self) -> Option<(u32, i32, polter_app::window::Rect)> {
        None
    }
    fn raise(&self, _window: &polter_app::window::WindowInfo) -> bool {
        false
    }
}
