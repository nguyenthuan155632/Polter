//! Handshakes against `openssl s_server` / `s_client` over local UDP.
//!
//! Run with `cargo test -- --ignored`. The binary is taken from `OPENSSL_BIN`, else Homebrew's
//! openssl@3, else `openssl` on the PATH.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use polter_dtls::{Dtls, FeedResult, SrtpKeys};

fn openssl_bin() -> String {
    if let Ok(b) = std::env::var("OPENSSL_BIN") {
        return b;
    }
    for p in [
        "/opt/homebrew/opt/openssl@3/bin/openssl",
        "/usr/local/opt/openssl@3/bin/openssl",
    ] {
        if Path::new(p).exists() {
            return p.to_owned();
        }
    }
    "openssl".to_owned()
}

fn work_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("polter-dtls-{}-{}", tag, std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Creates a self-signed P-256 certificate; returns (cert, key, SHA-256 fingerprint).
fn make_cert(dir: &Path) -> (PathBuf, PathBuf, String) {
    let cert = dir.join("cert.pem");
    let key = dir.join("key.pem");
    let st = Command::new(openssl_bin())
        .args(["req", "-x509", "-newkey", "ec", "-pkeyopt"])
        .arg("ec_paramgen_curve:prime256v1")
        .args(["-nodes", "-days", "2", "-subj", "/CN=interop", "-keyout"])
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(st.success());
    let out = Command::new(openssl_bin())
        .args(["x509", "-noout", "-fingerprint", "-sha256", "-in"])
        .arg(&cert)
        .output()
        .unwrap();
    let s = String::from_utf8_lossy(&out.stdout).into_owned();
    let fp = s.trim().rsplit('=').next().unwrap().trim().to_owned();
    assert_eq!(fp.len(), 95, "fingerprint line: {s}");
    (cert, key, fp)
}

/// A child process whose stdout and stderr are collected in the background.
struct Peer {
    child: Child,
    stdin: ChildStdin,
    out: Arc<Mutex<String>>,
}

impl Peer {
    fn spawn(cmd: &mut Command) -> Peer {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let out = Arc::new(Mutex::new(String::new()));
        let stdin = child.stdin.take().unwrap();
        collect(child.stdout.take().unwrap(), out.clone());
        collect(child.stderr.take().unwrap(), out.clone());
        Peer { child, stdin, out }
    }

    fn output(&self) -> String {
        self.out.lock().unwrap().clone()
    }

    fn wait_for(&self, needle: &str, timeout: Duration) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if self.output().contains(needle) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn collect<R: Read + Send + 'static>(r: R, out: Arc<Mutex<String>>) {
    std::thread::spawn(move || {
        let mut br = BufReader::new(r);
        let mut line = String::new();
        while br.read_line(&mut line).unwrap_or(0) > 0 {
            out.lock().unwrap().push_str(&line);
            line.clear();
        }
    });
}

/// Parses the "Keying material: <hex>" line printed by s_server / s_client.
fn keying_material(out: &str) -> Option<Vec<u8>> {
    let idx = out.find("Keying material:")?;
    let hex: String = out[idx + "Keying material:".len()..]
        .lines()
        .next()?
        .trim()
        .to_owned();
    if hex.len() != 120 {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
        .collect()
}

/// Checks the exported keys against OpenSSL's RFC 5705 export with label EXTRACTOR-dtls_srtp.
fn check_keys(km: &[u8], keys: &SrtpKeys, is_server: bool) {
    let client: Vec<u8> = [&km[0..16], &km[32..46]].concat();
    let server: Vec<u8> = [&km[16..32], &km[46..60]].concat();
    let (local, remote) = if is_server {
        (server, client)
    } else {
        (client, server)
    };
    assert_eq!(keys.local_key[..30], local[..]);
    assert_eq!(keys.remote_key[..30], remote[..]);
}

/// Runs one I/O round: timers, outgoing datagrams, at most one incoming datagram.
fn pump(
    dtls: &mut Dtls,
    sock: &UdpSocket,
    peer: &mut Option<SocketAddr>,
    start: Instant,
    received: &mut Vec<Vec<u8>>,
) -> Option<SrtpKeys> {
    let now = start.elapsed().as_millis() as u64;
    dtls.tick(now).unwrap();
    let mut keys = None;
    let mut buf = [0u8; 4096];
    if let Ok((n, from)) = sock.recv_from(&mut buf) {
        if peer.is_none() {
            *peer = Some(from);
        }
        let now = start.elapsed().as_millis() as u64;
        match dtls.feed_packet(&buf[..n], now).unwrap() {
            FeedResult::Connected(k) => keys = Some(k),
            FeedResult::AppData => {
                let mut app = [0u8; 2048];
                loop {
                    let m = dtls.read_app_data(&mut app).unwrap();
                    if m == 0 {
                        break;
                    }
                    received.push(app[..m].to_vec());
                }
            }
            FeedResult::Pending => {}
        }
    }
    if let Some(p) = peer {
        while let Some(d) = dtls.poll_transmit() {
            sock.send_to(&d, *p).unwrap();
        }
    }
    keys
}

fn free_udp_port() -> u16 {
    UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[test]
#[ignore]
fn client_against_openssl_s_server() {
    let dir = work_dir("s_server");
    let (cert, key, fp) = make_cert(&dir);
    let port = free_udp_port();
    let mut server = Peer::spawn(
        Command::new(openssl_bin())
            .args(["s_server", "-dtls1_2", "-accept"])
            .arg(format!("127.0.0.1:{port}"))
            .arg("-cert")
            .arg(&cert)
            .arg("-key")
            .arg(&key)
            .args(["-use_srtp", "SRTP_AES128_CM_SHA1_80"])
            .args([
                "-keymatexport",
                "EXTRACTOR-dtls_srtp",
                "-keymatexportlen",
                "60",
            ])
            .args(["-verify", "1", "-naccept", "1"]),
    );
    assert!(
        server.wait_for("ACCEPT", Duration::from_secs(5)),
        "s_server did not start: {}",
        server.output()
    );

    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    sock.set_read_timeout(Some(Duration::from_millis(10)))
        .unwrap();
    let mut peer = Some(SocketAddr::from(([127, 0, 0, 1], port)));
    let mut dtls = Dtls::create().unwrap();
    dtls.start(false, &fp).unwrap();
    let start = Instant::now();
    let mut received = Vec::new();
    let mut keys = None;
    while keys.is_none() && start.elapsed() < Duration::from_secs(10) {
        keys = pump(&mut dtls, &sock, &mut peer, start, &mut received);
    }
    let keys = keys.unwrap_or_else(|| panic!("no handshake; s_server said:\n{}", server.output()));
    assert!(dtls.is_connected());

    assert!(server.wait_for("Keying material:", Duration::from_secs(5)));
    let km = keying_material(&server.output()).unwrap();
    check_keys(&km, &keys, false);

    dtls.write_app_data(b"hello from polter\n").unwrap();
    pump(&mut dtls, &sock, &mut peer, start, &mut received);
    assert!(
        server.wait_for("hello from polter", Duration::from_secs(5)),
        "s_server output:\n{}",
        server.output()
    );

    server.stdin.write_all(b"hello from openssl\n").unwrap();
    server.stdin.flush().unwrap();
    let t = Instant::now();
    while received.is_empty() && t.elapsed() < Duration::from_secs(5) {
        pump(&mut dtls, &sock, &mut peer, start, &mut received);
    }
    assert_eq!(received.concat(), b"hello from openssl\n");

    dtls.send_close_notify().unwrap();
    pump(&mut dtls, &sock, &mut peer, start, &mut received);
    eprintln!("s_server output:\n{}", server.output());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore]
fn server_against_openssl_s_client() {
    let dir = work_dir("s_client");
    let (cert, key, fp) = make_cert(&dir);
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    sock.set_read_timeout(Some(Duration::from_millis(10)))
        .unwrap();
    let port = sock.local_addr().unwrap().port();
    let mut dtls = Dtls::create().unwrap();
    dtls.start(true, &fp).unwrap();

    let mut client = Peer::spawn(
        Command::new(openssl_bin())
            .args(["s_client", "-dtls1_2", "-connect"])
            .arg(format!("127.0.0.1:{port}"))
            .arg("-cert")
            .arg(&cert)
            .arg("-key")
            .arg(&key)
            .args(["-use_srtp", "SRTP_AES128_CM_SHA1_80"])
            .args([
                "-keymatexport",
                "EXTRACTOR-dtls_srtp",
                "-keymatexportlen",
                "60",
            ]),
    );

    let start = Instant::now();
    let mut peer = None;
    let mut received = Vec::new();
    let mut keys = None;
    while keys.is_none() && start.elapsed() < Duration::from_secs(10) {
        keys = pump(&mut dtls, &sock, &mut peer, start, &mut received);
    }
    let keys = keys.unwrap_or_else(|| panic!("no handshake; s_client said:\n{}", client.output()));

    let t = Instant::now();
    while !client.output().contains("Keying material:") && t.elapsed() < Duration::from_secs(5) {
        pump(&mut dtls, &sock, &mut peer, start, &mut received);
    }
    let km = keying_material(&client.output())
        .unwrap_or_else(|| panic!("no keying material; s_client said:\n{}", client.output()));
    check_keys(&km, &keys, true);

    client.stdin.write_all(b"hello from openssl\n").unwrap();
    client.stdin.flush().unwrap();
    let t = Instant::now();
    while received.is_empty() && t.elapsed() < Duration::from_secs(5) {
        pump(&mut dtls, &sock, &mut peer, start, &mut received);
    }
    assert_eq!(received.concat(), b"hello from openssl\n");

    dtls.write_app_data(b"hello from polter\n").unwrap();
    pump(&mut dtls, &sock, &mut peer, start, &mut received);
    assert!(
        client.wait_for("hello from polter", Duration::from_secs(5)),
        "s_client output:\n{}",
        client.output()
    );
    eprintln!("s_client output:\n{}", client.output());
    let _ = std::fs::remove_dir_all(&dir);
}
