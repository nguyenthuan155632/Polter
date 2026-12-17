//! Server-level tests carried over from the host's HTTP server suite, run against a test router.

mod common;

use std::fs;
use std::net::TcpListener;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use polter_http::{Server, ServerError, TransferPacer};

#[test]
fn fragmented_headers_and_sequential_keep_alive() {
    let fx = Fixture::start("fragmented");
    let authority = fx.authority();
    let mut client = fx.client();
    let bytes = format!("GET / HTTP/1.1\r\nhost: {authority}\r\n\r\n").into_bytes();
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
    let body = b"{\"hello\":\"keep alive\"}";
    client
        .write_str(&format!(
            "POST /api/offer HTTP/1.1\r\nhost: {authority}\r\ncontent-length: {}\r\n\r\n",
            body.len()
        ))
        .unwrap();
    client.write(body).unwrap();
    let second = client.response(false).unwrap();
    assert_eq!(second.status, 200);
    assert_eq!(
        second.json_field("hash"),
        Some(format!("{:016x}", fnv(body)))
    );
    client
        .write_str(&format!(
            "HEAD /style.css HTTP/1.1\r\nHost: {authority}\r\n\r\n"
        ))
        .unwrap();
    let third = client.response(true).unwrap();
    assert_eq!(third.status, 200);
    assert!(third.body.is_empty());
    assert_eq!(third.headers["content-length"], "17");
    client
        .write_str(&format!(
            "GET /app.js HTTP/1.1\r\nHost: {authority}\r\n\r\n"
        ))
        .unwrap();
    assert_eq!(client.response(false).unwrap().body, b"fixture:app.js");
}

#[test]
fn expect_continue_curl_style_upload() {
    let fx = Fixture::start("expect");
    let mut client = fx.client();
    let body = payload(64 * 1024);
    client
        .write_str(&format!(
            "POST /api/files/upload HTTP/1.1\r\nHost: {}\r\nX-Filename: expect.bin\r\nContent-Length: {}\r\nExpect: 100-continue\r\n\r\n",
            fx.authority(),
            body.len()
        ))
        .unwrap();
    assert!(
        client.readable(500),
        "server must send Continue before the client sends its body"
    );
    let interim = client.response(false).unwrap();
    assert_eq!(interim.status, 100);
    assert_eq!(interim.raw_head, "HTTP/1.1 100 Continue");
    client.write(&body).unwrap();
    let response = client.response(false).unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.size(), Some(body.len()));
    assert_eq!(fs::read(fx.uploads().join("expect.bin")).unwrap(), body);
}

#[test]
fn chunked_single_multiple_and_empty_uploads() {
    let fx = Fixture::start("chunked");
    let sets: [&[&[u8]]; 3] = [&[b"hello"], &[b"one", b"two", b"three"], &[]];
    for chunks in sets {
        let mut client = fx.client();
        let name = format!("chunk-{}.bin", chunks.len());
        client
            .write_str(&format!(
                "POST /api/files/upload HTTP/1.1\r\nHost: {}\r\nX-Filename: {name}\r\nTransfer-Encoding: chunked\r\n\r\n",
                fx.authority()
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
        assert_eq!(response.size(), Some(expected.len()));
        assert_eq!(fs::read(fx.uploads().join(&name)).unwrap(), expected);
    }
}

#[test]
fn malformed_chunk_removes_partial_file_and_server_stays_healthy() {
    let fx = Fixture::start("malformed-chunk");
    let mut client = fx.client();
    client
        .write_str(&format!(
            "POST /api/files/upload HTTP/1.1\r\nHost: {}\r\nX-Filename: malformed.bin\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\ninvalid\r\n",
            fx.authority()
        ))
        .unwrap();
    let response = client.response(false).unwrap();
    assert_eq!(response.status, 400);
    assert!(response.json_field("error").is_some());
    assert_eq!(response.headers["connection"], "close");
    assert!(!fx.uploads().join("malformed.bin").exists());
    assert_eq!(fx.get("/").status, 200);
}

#[test]
fn lowercase_upload_headers_preserve_filename_and_body() {
    let fx = Fixture::start("lowercase");
    let body = b"lowercase headers";
    let authority = fx.authority();
    let length = body.len().to_string();
    let response = fx
        .request(
            "/api/files/upload",
            "POST",
            &[
                ("host", &authority),
                ("content-length", &length),
                ("x-filename", "lowercase.bin"),
                ("x-destination", "Downloads"),
            ],
            body,
        )
        .unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(
        response.json_field("name").as_deref(),
        Some("lowercase.bin")
    );
    assert_eq!(
        response.json_field("destination").as_deref(),
        Some("downloads")
    );
    assert_eq!(response.size(), Some(body.len()));
    assert_eq!(fs::read(fx.uploads().join("lowercase.bin")).unwrap(), body);
}

#[test]
fn large_content_length_streaming_upload() {
    let fx = Fixture::start("large-cl");
    let body = payload(8 * 1024 * 1024 + 73);
    let response = fx
        .request(
            "/api/files/upload",
            "POST",
            &[("x-filename", "large.bin")],
            &body,
        )
        .unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.size(), Some(body.len()));
    assert!(fs::read(fx.uploads().join("large.bin")).unwrap() == body);
}

#[test]
fn large_chunked_streaming_upload() {
    let fx = Fixture::start("large-chunked");
    let body = payload(8 * 1024 * 1024 + 37);
    let mut client = fx.client();
    client
        .write_str(&format!(
            "POST /api/files/upload HTTP/1.1\r\nHost: {}\r\nX-Filename: large-chunked.bin\r\nTransfer-Encoding: chunked\r\n\r\n",
            fx.authority()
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
    assert_eq!(response.size(), Some(body.len()));
    assert!(fs::read(fx.uploads().join("large-chunked.bin")).unwrap() == body);
}

#[test]
fn disconnect_during_upload_cleans_partial_files() {
    let fx = Fixture::start("disconnect");
    for reset in [false, true] {
        let mut client = fx.client();
        let name = format!("interrupted-{reset}.bin");
        let file = fx.uploads().join(&name);
        client
            .write_str(&format!(
                "POST /api/files/upload HTTP/1.1\r\nHost: {}\r\nX-Filename: {name}\r\nContent-Length: 8388608\r\n\r\n",
                fx.authority()
            ))
            .unwrap();
        client.write(&payload(64 * 1024)).unwrap();
        assert!(
            wait_for(
                || fs::metadata(&file).map(|m| m.len() > 0).unwrap_or(false),
                Duration::from_secs(1)
            ),
            "upload must write bytes before disconnect"
        );
        client.close(reset);
        assert!(wait_for(|| !file.exists(), Duration::from_secs(1)));
        assert_eq!(fx.get("/").status, 200);
    }
}

#[test]
fn large_download_streams_file_and_unknown_token_is_404() {
    let fx = Fixture::start("download");
    let body = payload(8 * 1024 * 1024 + 97);
    fs::write(fx.root.join("download.bin"), &body).unwrap();
    let response = fx.get("/api/files/download?token=known");
    assert_eq!(response.status, 200);
    assert_eq!(response.headers["content-type"], "application/octet-stream");
    assert_eq!(response.headers["content-length"], body.len().to_string());
    assert!(response.body == body);
    assert_eq!(fx.get("/api/files/download?token=unknown").status, 404);
    assert_eq!(fx.get("/api/files/download").status, 404);
}

#[test]
fn download_rejects_fifo_without_waiting_for_writer() {
    let fx = Fixture::start("fifo");
    let path = fx.root.join("download.bin");
    let status = std::process::Command::new("/usr/bin/mkfifo")
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    let mut client = fx.client();
    client
        .write_str(&format!(
            "GET /api/files/download?token=known HTTP/1.1\r\nHost: {}\r\n\r\n",
            fx.authority()
        ))
        .unwrap();
    assert!(client.readable(2000), "Download waited for a FIFO writer");
    assert_eq!(client.response(false).unwrap().status, 404);
}

#[test]
fn chunked_body_limits() {
    let fx = Fixture::start("chunked-limits");
    let post = |path: &str, chunks: &[&str], ending: &str| {
        let mut client = fx.client();
        client
            .write_str(&format!(
                "POST {path} HTTP/1.1\r\nHost: {}\r\nTransfer-Encoding: chunked\r\n\r\n",
                fx.authority()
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
    let big = " ".repeat(512 * 1024);
    assert_eq!(post("/api/offer", &["{}", &big], "").status, 413);
    let response = post("/api/offer", &["{", "}"], "0\r\n\r\n");
    assert_eq!(response.status, 200);
    assert_eq!(
        response.json_field("hash"),
        Some(format!("{:016x}", fnv(b"{}")))
    );
    assert_eq!(post("/api/offer", &["{}"], "invalid\r\n").status, 400);
}

#[test]
fn api_body_size_limits() {
    let fx = Fixture::start("limits");
    let limit = 512 * 1024;
    assert_eq!(
        fx.request("/api/offer", "POST", &[], &payload(limit))
            .unwrap()
            .status,
        200
    );
    assert_eq!(
        fx.request("/api/offer", "POST", &[], &payload(limit + 1))
            .unwrap()
            .status,
        413
    );
    let accepted = fx
        .request("/api/clipboard", "POST", &[], &payload(1024 * 1024))
        .unwrap();
    assert_eq!(accepted.status, 200);
    assert_eq!(accepted.size(), Some(1024 * 1024));
    let clipboard_limit = 12 * 1024 * 1024 + 4096;
    assert_eq!(
        fx.request("/api/clipboard", "POST", &[], &payload(clipboard_limit))
            .unwrap()
            .status,
        200
    );
    let declared = (clipboard_limit + 1).to_string();
    assert_eq!(
        fx.request(
            "/api/clipboard",
            "POST",
            &[("Content-Length", &declared)],
            b""
        )
        .unwrap()
        .status,
        413
    );
}

#[test]
fn head_sends_headers_without_body() {
    let fx = Fixture::start("head");
    for (file, mime) in [("app.js", "text/javascript"), ("style.css", "text/css")] {
        let response = fx.get(&format!("/{file}"));
        assert_eq!(response.status, 200);
        assert_eq!(response.headers["content-type"], mime);
        assert_eq!(response.body, format!("fixture:{file}").into_bytes());
        let head = fx.request(&format!("/{file}"), "HEAD", &[], b"").unwrap();
        assert_eq!(head.status, 200);
        assert!(head.body.is_empty());
    }
    for path in ["/%2e%2e/index.html", "/sub/file.js", "/missing.js"] {
        assert_eq!(fx.get(path).status, 404, "{path}");
    }
}

#[test]
fn occupied_port_fails_and_stopped_listener_releases_port() {
    let held = TcpListener::bind("0.0.0.0:0").unwrap();
    let occupied = held.local_addr().unwrap().port();
    let server = Server::new("0.0.0.0", occupied, true, Arc::new(TransferPacer::new()));
    let result = server.run(|_| polter_http::Response::error("x", 500));
    assert!(matches!(result, Err(ServerError::Io { .. })));
    assert!(matches!(
        server.wait_until_listening(),
        Err(ServerError::Io { .. })
    ));
    drop(held);

    let mut fx = Fixture::start("swap");
    let port = fx.port;
    assert_eq!(fx.get("/").status, 200);
    fx.stop();
    assert!(Client::connect(port).is_err());
    assert_eq!(fx.server.listening_port(), None);
    assert_eq!(
        fx.server.wait_until_listening(),
        Ok(()),
        "startup result stays the first one"
    );
}

#[test]
fn stop_before_listening_reports_cancelled() {
    let server = Server::new("127.0.0.1", 0, false, Arc::new(TransferPacer::new()));
    server.stop();
    assert_eq!(server.wait_until_listening(), Err(ServerError::Cancelled));
}

#[test]
fn ambiguous_and_invalid_framing_closes_before_pipelined_sentinel() {
    let fx = Fixture::start("framing");
    let invalid = [
        "Content-Length: 1\r\nContent-Length: 2",
        "Content-Length: 1\r\nTransfer-Encoding: chunked",
        "Content-Length: -1",
        "Content-Length: 18446744073709551616",
        "Content-Length: invalid",
        "Transfer-Encoding: gzip",
    ];
    let authority = fx.authority();
    for fields in invalid {
        let mut client = fx.client();
        client
            .write_str(&format!(
                "POST /api/files/upload HTTP/1.1\r\nHost: {authority}\r\nX-Filename: sentinel.bin\r\n{fields}\r\n\r\nGET /api/status HTTP/1.1\r\nHost: {authority}\r\n\r\n"
            ))
            .unwrap();
        let response = client.response(false).unwrap();
        assert_eq!(response.status, 400, "{fields}");
        assert_eq!(response.headers["connection"], "close");
        assert_eq!(
            response.raw_head.lines().next(),
            Some("HTTP/1.1 400 bad request")
        );
        assert_eq!(response.body, b"{\"error\":\"Malformed HTTP request.\"}");
        assert!(client.response(false).is_err(), "{fields}");
        assert!(!fx.uploads().join("sentinel.bin").exists());
    }
    assert_eq!(fx.get("/api/status").status, 200);
}

#[test]
fn coalesced_keep_alive_and_rejected_post_closes_with_unread_body() {
    let fx = Fixture::start("coalesced");
    let authority = fx.authority();
    let mut client = fx.client();
    client
        .write_str(&format!(
            "GET /app.js HTTP/1.1\r\nHost: {authority}\r\n\r\nPOST /api/offer HTTP/1.1\r\nHost: {authority}\r\nContent-Length: 3\r\n\r\nabcGET /api/status HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n"
        ))
        .unwrap();
    assert_eq!(client.response(false).unwrap().body, b"fixture:app.js");
    assert_eq!(client.response(false).unwrap().size(), Some(3));
    let last = client.response(false).unwrap();
    assert_eq!(last.json_field("path").as_deref(), Some("/api/status"));
    assert_eq!(last.headers["connection"], "close");
    assert!(client.response(false).is_err());

    // A handler that ignores the body forces close after its response.
    let mut rejected = fx.client();
    rejected
        .write_str(&format!(
            "POST /style.css HTTP/1.1\r\nHost: {authority}\r\nContent-Length: 3\r\n\r\nabcGET /api/status HTTP/1.1\r\nHost: {authority}\r\n\r\n"
        ))
        .unwrap();
    let response = rejected.response(false).unwrap();
    assert_eq!(response.status, 405);
    assert_eq!(response.headers["connection"], "close");
    assert!(rejected.response(false).is_err());
}

#[test]
fn chunked_premature_eof_cleans_partial_file() {
    let fx = Fixture::start("premature");
    let mut client = fx.client();
    let file = fx.uploads().join("unterminated.bin");
    client
        .write_str(&format!(
            "POST /api/files/upload HTTP/1.1\r\nHost: {}\r\nX-Filename: unterminated.bin\r\nTransfer-Encoding: chunked\r\n\r\n10000\r\n",
            fx.authority()
        ))
        .unwrap();
    client.write(&payload(65536)).unwrap();
    client.write(b"\r\n").unwrap();
    assert!(wait_for(
        || fs::metadata(&file)
            .map(|m| m.len() == 65536)
            .unwrap_or(false),
        Duration::from_secs(1)
    ));
    client.close(false);
    assert!(wait_for(|| !file.exists(), Duration::from_secs(1)));
    assert_eq!(fx.get("/api/status").status, 200);
}

#[test]
fn oversized_header_closes_and_fresh_connection_works() {
    let fx = Fixture::start("oversized");
    let mut client = fx.client();
    client
        .write_str(&format!(
            "GET / HTTP/1.1\r\nHost: {}\r\nX-Large: {}\r\n\r\n",
            fx.authority(),
            "a".repeat(33000)
        ))
        .unwrap();
    let response = client.response(false).unwrap();
    assert_eq!(response.status, 431);
    assert_eq!(response.headers["connection"], "close");
    assert!(client.response(false).is_err());
    assert_eq!(fx.get("/api/status").status, 200);
}

// Counts open handles through /dev/fd, which only Unix has.
#[cfg(unix)]
#[test]
fn stalled_download_allows_other_connections_and_releases_file() {
    let fx = Fixture::start("stalled");
    let file = fx.root.join("download.bin");
    let handle = fs::File::create(&file).unwrap();
    handle.set_len(64 * 1024 * 1024).unwrap();
    drop(handle);
    let expected = fs::metadata(&file).unwrap();
    let open_transfers = || {
        fs::read_dir("/dev/fd")
            .map(|entries| {
                entries
                    .filter_map(|e| e.ok())
                    .filter_map(|e| fs::metadata(e.path()).ok())
                    .filter(|m| m.ino() == expected.ino() && m.len() == expected.len())
                    .count()
            })
            .unwrap_or(0)
    };
    let mut client = fx.client();
    client
        .write_str(&format!(
            "GET /api/files/download?token=known HTTP/1.1\r\nHost: {}\r\n\r\n",
            fx.authority()
        ))
        .unwrap();
    assert!(client.readable(1000));
    assert_eq!(client.response(true).unwrap().status, 200);
    assert!(wait_for(|| open_transfers() > 0, Duration::from_secs(1)));
    assert_eq!(open_transfers(), 1);
    let start = Instant::now();
    assert_eq!(fx.get("/api/status").status, 200);
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(
        open_transfers(),
        1,
        "download must remain stalled while status completes"
    );
    client.close(true);
    assert!(wait_for(|| open_transfers() == 0, Duration::from_secs(1)));
    assert_eq!(fx.get("/api/status").status, 200);
}

#[test]
fn twenty_concurrent_mixed_requests() {
    let fx = Arc::new(Fixture::start("concurrent"));
    let workers: Vec<_> = (0..20)
        .map(|i| {
            let fx = fx.clone();
            std::thread::spawn(move || {
                let upload = i % 3 == 2;
                if upload {
                    let body = payload(128 * 1024 + i);
                    let name = format!("concurrent-{i}.bin");
                    let response = fx
                        .request("/api/files/upload", "POST", &[("X-Filename", &name)], &body)
                        .unwrap();
                    assert_eq!(response.status, 200);
                    assert_eq!(response.size(), Some(body.len()));
                    assert!(fs::read(fx.uploads().join(&name)).unwrap() == body);
                } else if i % 3 == 0 {
                    let response = fx.get("/style.css");
                    assert_eq!(response.status, 200);
                    assert_eq!(response.body, b"fixture:style.css");
                } else {
                    let response = fx.get("/api/state");
                    assert_eq!(response.status, 200);
                    assert_eq!(response.json_field("path").as_deref(), Some("/api/state"));
                }
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
}

#[test]
fn stop_unblocks_congested_paced_transfer() {
    let offset = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let o = offset.clone();
    let pacer = Arc::new(TransferPacer::with_clock(move || {
        polter_http::pacer::uptime_ns().wrapping_add(o.load(std::sync::atomic::Ordering::SeqCst))
    }));
    pacer.session_started();
    pacer.note_congestion();
    offset.fetch_add(
        TransferPacer::CUT_HOLD_NS,
        std::sync::atomic::Ordering::SeqCst,
    );
    pacer.note_congestion();
    offset.fetch_add(
        TransferPacer::CUT_HOLD_NS,
        std::sync::atomic::Ordering::SeqCst,
    );
    pacer.note_congestion();
    assert_eq!(pacer.ceiling(), TransferPacer::LOWEST_CEILING_BPS);
    let seeded_delay = pacer.wait_for(3 * 1024 * 1024);
    assert!(seeded_delay > 4_000_000_000);

    let mut fx = Fixture::with_pacer("stop-paced", pacer);
    fs::write(fx.root.join("download.bin"), payload(256 * 1024)).unwrap();
    let mut client = fx.client();
    client
        .write_str(&format!(
            "GET /api/files/download?token=known HTTP/1.1\r\nHost: {}\r\n\r\n",
            fx.authority()
        ))
        .unwrap();
    assert!(client.readable(1000));
    assert_eq!(client.response(true).unwrap().status, 200);
    std::thread::sleep(Duration::from_millis(30));
    let start = Instant::now();
    fx.stop();
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "stop must cancel sleeping pacer waits, took {:?}",
        start.elapsed()
    );
}

#[test]
fn error_response_bytes_are_exact() {
    let fx = Fixture::start("exact");
    let mut client = fx.client();
    client.write(b"BADREQUESTLINE\r\n\r\n").unwrap();
    let mut raw = Vec::new();
    use std::io::Read;
    client.stream.read_to_end(&mut raw).unwrap();
    let text = String::from_utf8(raw).unwrap();
    assert_eq!(
        text,
        "HTTP/1.1 400 bad request\r\ncontent-length: 35\r\nconnection: close\r\ncontent-type: application/json\r\ncache-control: no-store\r\nx-frame-options: DENY\r\nx-content-type-options: nosniff\r\n\r\n{\"error\":\"Malformed HTTP request.\"}"
    );
}

#[test]
fn idle_timeout_drops_connection_without_response() {
    let server = Server::with_timeout(
        "127.0.0.1",
        0,
        false,
        Duration::from_millis(300),
        Arc::new(TransferPacer::new()),
    );
    let runner = server.clone();
    let thread = std::thread::spawn(move || {
        let _ = runner.run(|_| polter_http::Response::error("x", 200));
    });
    server.wait_until_listening().unwrap();
    let port = server.listening_port().unwrap();
    let mut client = Client::connect(port).unwrap();
    client.write(b"GET / HTTP/1.1\r\nHo").unwrap();
    let start = Instant::now();
    let mut raw = Vec::new();
    use std::io::Read;
    let _ = client.stream.read_to_end(&mut raw);
    assert!(raw.is_empty());
    assert!(start.elapsed() >= Duration::from_millis(250));
    server.stop();
    thread.join().unwrap();
}
