//! The curl transport against a local one-shot HTTP server, and live interface listing.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

use polter_net::{direct, wol, CurlClient, HttpClient, LoopbackRequest};

#[test]
fn curl_client_round_trip() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") || !buf.ends_with(b"}") {
            let n = s.read(&mut chunk).unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        let body = b"{\"via\":\"peer\"}\n";
        write!(
            s,
            "HTTP/1.1 418 Teapot\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .unwrap();
        s.write_all(body).unwrap();
        String::from_utf8_lossy(&buf).into_owned()
    });
    let req = LoopbackRequest {
        method: "POST".to_owned(),
        url: format!("http://127.0.0.1:{port}/api/wake"),
        headers: vec![("Origin".to_owned(), "https://x".to_owned())],
        body: Some(b"{\"mac\":\"AA\"}".to_vec()),
        timeout: Duration::from_secs(5),
    };
    let resp = CurlClient::default().send(&req).unwrap();
    assert_eq!(resp.status, 418);
    assert_eq!(resp.body, b"{\"via\":\"peer\"}\n");
    assert!(resp.elapsed.is_some());
    let seen = server.join().unwrap();
    assert!(seen.starts_with("POST /api/wake HTTP/1.1\r\n"));
    assert!(seen.contains("Origin: https://x\r\n"));
    assert!(seen.ends_with("{\"mac\":\"AA\"}"));

    let down = LoopbackRequest::get(format!("http://127.0.0.1:{port}/"), Duration::from_secs(2));
    assert!(CurlClient::default().send(&down).is_err());
}

#[test]
fn live_interfaces_are_listed_without_failing() {
    for i in direct::interfaces() {
        assert!(!direct::ipv4_is_unroutable(&i.address));
    }
    for l in wol::lan_segments() {
        assert!(wol::canonical_mac(&l.mac).is_some());
    }
}
