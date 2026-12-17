//! The server against an independent client: the system `curl`, over loopback and over a
//! wildcard listener reached through the machine's own network address.

mod common;

#[cfg(target_os = "linux")]
use std::net::{IpAddr, UdpSocket};
use std::process::Command;
#[cfg(target_os = "linux")]
use std::sync::Arc;

use common::*;
#[cfg(target_os = "linux")]
use polter_http::{Server, TransferPacer};

fn curl(args: &[&str]) -> (String, Vec<u8>) {
    let out = Command::new("curl")
        .args([
            "--silent",
            "--show-error",
            "--noproxy",
            "*",
            "--max-time",
            "20",
        ])
        .args(["--write-out", "\n%{http_code}"])
        .args(args)
        .output()
        .expect("curl runs");
    assert!(
        out.status.success(),
        "curl {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let split = out.stdout.iter().rposition(|&b| b == b'\n').unwrap();
    let status = String::from_utf8_lossy(&out.stdout[split + 1..]).into_owned();
    (status, out.stdout[..split].to_vec())
}

#[test]
fn curl_gets_posts_and_uploads_chunked() {
    let fx = Fixture::start("curl");
    let base = format!("http://{}", fx.authority());

    let (status, body) = curl(&[&format!("{base}/api/ping")]);
    assert_eq!(
        (status.as_str(), body.as_slice()),
        ("200", &b"{\"ok\":true}"[..])
    );

    let (status, _) = curl(&[&format!("{base}/no/such/file")]);
    assert_eq!(status, "404");

    let data = make_payload(3 * 1024 * 1024 + 17);
    let file = fx.root.join("payload.bin");
    std::fs::write(&file, &data).unwrap();
    let at_file = format!("@{}", file.display());

    let (status, echoed) = curl(&[
        "--data-binary",
        &at_file,
        "-H",
        "Content-Type: application/octet-stream",
        &format!("{base}/api/echo"),
    ]);
    assert_eq!(status, "200");
    assert!(echoed == data, "echo differs: {} bytes", echoed.len());

    let (status, reply) = curl(&[
        "--data-binary",
        &at_file,
        "-H",
        "Transfer-Encoding: chunked",
        "-H",
        "X-Filename: chunked.bin",
        &format!("{base}/api/upload"),
    ]);
    assert_eq!(status, "200", "{}", String::from_utf8_lossy(&reply));
    let stored = std::fs::read(fx.uploads().join("chunked.bin")).unwrap();
    assert_eq!((stored.len(), fnv(&stored)), (data.len(), fnv(&data)));
}

/// Address this machine uses toward the outside (no packet is sent), if it has one.
#[cfg(target_os = "linux")]
fn own_address() -> Option<IpAddr> {
    let probe = UdpSocket::bind("0.0.0.0:0").ok()?;
    probe.connect("192.0.2.1:9").ok()?;
    let ip = probe.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

/// Linux only: on macOS the application firewall may ask the user about a test binary that
/// accepts connections on a network address.
#[cfg(target_os = "linux")]
#[test]
fn wildcard_listener_answers_on_the_network_address() {
    let Some(ip) = own_address() else {
        eprintln!("skipped: no network address");
        return;
    };
    let server = Server::new("0.0.0.0", 0, true, Arc::new(TransferPacer::new()));
    let runner = server.clone();
    let thread = std::thread::spawn(move || {
        let _ = runner.run(|request| {
            let peer = request.headers.get("host").cloned().unwrap_or_default();
            polter_http::Response::new(
                200,
                vec![("content-type".to_string(), "text/plain".to_string())],
                peer.into_bytes(),
                None,
            )
        });
    });
    server.wait_until_listening().unwrap();
    let port = server.listening_port().unwrap();
    let authority = format!("{ip}:{port}");
    let (status, body) = curl(&[&format!("http://{authority}/")]);
    assert_eq!(status, "200");
    assert_eq!(String::from_utf8_lossy(&body), authority);
    server.stop();
    thread.join().unwrap();
    assert!(server.listening_port().is_none());
}
