//! Test tool for a GNOME session: captures the monitor through mutter's own ScreenCast API
//! offering GPU buffers (DMA-BUF, linear and implicit modifiers), then switches to shared
//! memory and back, printing every picture that arrives, to see what mutter answers.
//!
//! Usage: gpu_offer
#[cfg(target_os = "linux")]
fn main() {
    use polter_portal::dbus::{Bus, Incoming, Message, Value, CALL_TIMEOUT};
    use polter_portal::pod::{DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_XRGB8888};
    use polter_portal::{pipewire::Capture, CaptureEvent, GpuOffer};
    use std::os::fd::OwnedFd;
    use std::sync::mpsc;
    use std::sync::Mutex;
    use std::time::Duration;
    use std::time::Instant;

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
            Value::str(""),
            Value::dict([("cursor-mode", Value::U32(2))]),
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
    let started = Instant::now();
    let cap = Capture::start_gpu(
        OwnedFd::from(sock),
        node,
        true,
        None,
        GpuOffer {
            formats: vec![
                (DRM_FORMAT_XRGB8888, vec![0, DRM_FORMAT_MOD_INVALID]),
                (DRM_FORMAT_ARGB8888, vec![0]),
            ],
        },
        Box::new(move |e| {
            let t = started.elapsed().as_millis();
            match e {
                CaptureEvent::Frame(f) => {
                    println!("{t} ms: Frame (shared memory) {}x{}", f.width, f.height)
                }
                CaptureEvent::GpuFrame(f) => println!(
                    "{t} ms: GpuFrame {}x{} fourcc {:08x} modifier {:#x} planes {:?}",
                    f.width,
                    f.height,
                    f.fourcc,
                    f.modifier,
                    f.planes
                        .iter()
                        .map(|p| (p.offset, p.stride))
                        .collect::<Vec<_>>()
                ),
                CaptureEvent::Cursor(_) => {}
                other => println!("{t} ms: {other:?}"),
            }
        }),
    )
    .expect("capture");
    let phase = |name: &str, secs: u64| {
        println!("{} ms: -- {name}", started.elapsed().as_millis());
        std::thread::sleep(Duration::from_secs(secs));
    };
    phase("offered GPU buffers", 4);
    cap.use_memory();
    phase("asked for shared memory (idle screen)", 4);
    cap.use_gpu();
    phase("asked for GPU buffers again (idle screen)", 4);
    drop(cap);
    let _ = bus.call(
        Message::call(sc, &session, &format!("{sc}.Session"), "Stop", vec![]),
        CALL_TIMEOUT,
    );
    println!("done");
}

#[cfg(not(target_os = "linux"))]
fn main() {}
