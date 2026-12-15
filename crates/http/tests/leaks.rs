//! Aborted clients and a mixed chaos load must leave no descriptor or partial file behind.
//! Runs as one test so nothing else in the process opens descriptors meanwhile.

mod common;

use std::time::Duration;

use common::*;

fn head(port: u16, path: &str, method: &str, extra: &str) -> Vec<u8> {
    format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra}\r\n").into_bytes()
}

#[test]
fn aborts_and_chaos_leave_no_descriptors() {
    let fx = Fixture::start("leaks");
    let port = fx.port;
    assert_eq!(fx.get("/api/ping").status, 200);
    std::thread::sleep(Duration::from_millis(100));
    let fd_before = fd_count();

    for reset in [false, true] {
        let mut w = Client::connect(port).unwrap();
        w.write(b"GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Half: ")
            .unwrap();
        std::thread::sleep(Duration::from_millis(20));
        w.close(reset);

        let mut w2 = Client::connect(port).unwrap();
        w2.write(b"GE").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        w2.close(reset);

        let name = format!("abort-{}.bin", if reset { "rst" } else { "fin" });
        let mut w3 = Client::connect(port).unwrap();
        w3.write(&head(
            port,
            "/api/upload",
            "POST",
            &format!("X-Filename: {name}\r\nTransfer-Encoding: chunked\r\n"),
        ))
        .unwrap();
        let mut body = b"10000\r\n".to_vec();
        body.extend(make_payload(16384));
        w3.write(&body).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        w3.close(reset);
        let file = fx.uploads().join(&name);
        assert!(
            wait_for(|| !file.exists(), Duration::from_secs(3)),
            "partial file {name} was not cleaned up"
        );
    }

    let bursts: Vec<_> = (0..20)
        .map(|i| {
            std::thread::spawn(move || {
                let mut w = Client::connect(port).unwrap();
                if i % 2 == 0 {
                    let _ = w.write(b"GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\n");
                } else {
                    let _ = w.write(&head(
                        port,
                        "/api/echo",
                        "POST",
                        "Content-Length: 1048576\r\n",
                    ));
                    let _ = w.write(&[b'x'; 512]);
                }
                w.close(true);
            })
        })
        .collect();
    for b in bursts {
        b.join().unwrap();
    }
    assert_eq!(fx.get("/api/ping").status, 200);
    assert!(
        wait_for(|| fd_count() == fd_before, Duration::from_secs(3)),
        "FD count did not return to baseline {fd_before} (got {})",
        fd_count()
    );

    let ops: Vec<_> = (0..240)
        .map(|i| {
            std::thread::spawn(move || match i % 6 {
                0 => assert_eq!(
                    request_on(port, "/api/ping", "GET", &[], b"")
                        .unwrap()
                        .status,
                    200
                ),
                1 => {
                    let r = request_on(port, "/style.css", "GET", &[], b"").unwrap();
                    assert_eq!(r.status, 200);
                    assert_eq!(r.body, b"fixture:style.css");
                }
                2 => {
                    let data = make_payload(8192 + i % 13);
                    let r = request_on(port, "/api/echo", "POST", &[], &data).unwrap();
                    assert_eq!(r.status, 200);
                    assert!(r.body == data);
                }
                3 => assert_eq!(
                    request_on(port, "/missing", "GET", &[], b"")
                        .unwrap()
                        .status,
                    404
                ),
                4 => {
                    let mut w = Client::connect(port).unwrap();
                    let _ = w.write(b"GET /api/ping HTTP/1.1\r\nX-Drop: 1");
                    w.close(i % 2 == 0);
                }
                _ => {
                    let mut w = Client::connect(port).unwrap();
                    w.write(b"BADLINE\r\n\r\n").unwrap();
                    assert_eq!(w.response(false).unwrap().status, 400);
                }
            })
        })
        .collect();
    for op in ops {
        op.join().unwrap();
    }
    assert!(
        wait_for(|| fd_count() == fd_before, Duration::from_secs(3)),
        "FD leak detected: before={fd_before}, after={}",
        fd_count()
    );
}
