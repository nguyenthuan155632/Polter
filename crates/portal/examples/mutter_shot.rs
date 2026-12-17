//! Test tool for a GNOME session: saves a screenshot (PPM) taken through mutter's own
//! org.gnome.Mutter.ScreenCast API, bypassing the portal, so tests can see what is on screen
//! (for example the portal's question) independently of the code under test.
//!
//! Usage: mutter_shot OUT.ppm [CURSOR_MODE (0 hidden, 1 embedded, 2 metadata)] [CONNECTOR]
#[cfg(target_os = "linux")]
fn main() {
    use polter_portal::dbus::{Bus, Incoming, Message, Value, CALL_TIMEOUT};
    use polter_portal::{pipewire::Capture, CaptureEvent};
    use std::os::fd::OwnedFd;
    use std::sync::mpsc;
    use std::sync::Mutex;
    use std::time::Duration;

    let out = std::env::args().nth(1).expect("output path");
    let (node_tx, node_rx) = mpsc::channel();
    let node_tx = Mutex::new(node_tx);
    let bus = Bus::session(Box::new(move |m| {
        if let Incoming::Signal(m) = m {
            if m.member.as_deref() == Some("PipeWireStreamAdded") {
                if let Some(n) = m.arg(0).and_then(Value::as_u32) {
                    let _ = node_tx.lock().unwrap().send(n);
                }
            }
        }
    }))
    .expect("session bus");
    let sc = "org.gnome.Mutter.ScreenCast";
    bus.daemon(
        "AddMatch",
        vec![Value::str("type='signal',member='PipeWireStreamAdded'")],
    )
    .expect("match");
    let call = |path: &str, iface: &str, member: &str, body: Vec<Value>| {
        bus.call(Message::call(sc, path, iface, member, body), CALL_TIMEOUT)
            .unwrap_or_else(|e| panic!("{member}: {e}"))
    };
    let empty = || Value::dict(Vec::<(String, Value)>::new());
    let session = call(
        "/org/gnome/Mutter/ScreenCast",
        sc,
        "CreateSession",
        vec![empty()],
    );
    let session = session.arg(0).and_then(Value::as_str).unwrap().to_string();
    let stream = call(
        &session,
        &format!("{sc}.Session"),
        "RecordMonitor",
        vec![
            Value::str(&std::env::args().nth(3).unwrap_or_default()),
            Value::dict([(
                "cursor-mode",
                Value::U32(
                    std::env::args()
                        .nth(2)
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(1),
                ),
            )]),
        ],
    );
    let _ = stream;
    call(&session, &format!("{sc}.Session"), "Start", vec![]);
    let node = node_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("stream node");
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap();
    let sock =
        std::os::unix::net::UnixStream::connect(format!("{dir}/pipewire-0")).expect("pipewire");
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let cap = Capture::start(
        OwnedFd::from(sock),
        node,
        false,
        Box::new(move |e| {
            if let CaptureEvent::Frame(f) = e {
                let _ = tx.lock().unwrap().send(f);
            }
        }),
    )
    .expect("capture");
    let f = rx.recv_timeout(Duration::from_secs(5)).expect("frame");
    drop(cap);
    let mut ppm = format!("P6\n{} {}\n255\n", f.width, f.height).into_bytes();
    for px in f.bytes.as_chunks::<4>().0 {
        ppm.extend_from_slice(&[px[2], px[1], px[0]]);
    }
    std::fs::write(&out, ppm).expect("write");
    let _ = bus.call(
        Message::call(sc, &session, &format!("{sc}.Session"), "Stop", vec![]),
        CALL_TIMEOUT,
    );
    println!("saved {}x{} to {out}", f.width, f.height);
}

#[cfg(not(target_os = "linux"))]
fn main() {}
