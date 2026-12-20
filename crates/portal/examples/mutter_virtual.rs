//! Test tool for a GNOME session: lists the monitors and modes Mutter reports, makes a virtual
//! monitor, saves a picture of it, resizes it and removes it, printing the layout at each step.
//!
//! Usage: mutter_virtual [W H [W2 H2 [OUT_DIR [HOLD_SECONDS]]]]
#[cfg(target_os = "linux")]
fn main() {
    use polter_portal::mutter::{self, VirtualMonitor};
    use polter_portal::CaptureEvent;
    use std::sync::{mpsc, Mutex};
    use std::time::Duration;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let num = |i: usize, d: u32| args.get(i).and_then(|v| v.parse().ok()).unwrap_or(d);
    let (w, h, w2, h2) = (num(0, 1170), num(1, 2532), num(2, 1280), num(3, 800));
    let out = args.get(4).cloned().unwrap_or_else(|| "/tmp".into());
    let hold = num(5, 0);
    let show = |what: &str| match mutter::display_state() {
        Ok(s) => {
            println!("{what}: layout-mode {} serial {}", s.layout_mode, s.serial);
            for m in &s.monitors {
                let modes: Vec<String> = m
                    .modes
                    .iter()
                    .map(|x| format!("{}{}", x.id, if x.current { "*" } else { "" }))
                    .collect();
                println!("  monitor {} modes {}", m.connector, modes.join(" "));
            }
            for l in &s.logical {
                println!(
                    "  logical {:?} at {},{} scale {} primary {}",
                    l.monitors, l.x, l.y, l.scale, l.primary
                );
            }
        }
        Err(e) => println!("{what}: {e}"),
    };
    println!(
        "available {} virtual {}",
        mutter::available(),
        mutter::virtual_available()
    );
    show("before");
    let monitor = match VirtualMonitor::open(w, h) {
        Ok(m) => m,
        Err(e) => {
            println!("open failed: {e}");
            std::process::exit(1);
        }
    };
    println!(
        "virtual monitor {} node {}",
        monitor.connector(),
        monitor.node()
    );
    show("added");
    let grab = |name: &str| {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let (cursor_tx, cursor_rx) = mpsc::channel();
        let cursor_tx = Mutex::new(cursor_tx);
        let viewer = monitor.view(Box::new(move |e| match e {
            CaptureEvent::Frame(f) => {
                let _ = tx.lock().unwrap().send(f);
            }
            CaptureEvent::Cursor(c) if c.visible => {
                let _ = cursor_tx.lock().unwrap().send((c.x, c.y));
            }
            _ => {}
        }));
        // The pointer goes to the monitor through its own remote desktop session; the stream's
        // cursor metadata is the witness.
        // A fresh monitor may not report the first move; try a few spots.
        let mut seen = None;
        for i in 0..5 {
            let spot = (200 + i * 10, 150);
            while cursor_rx.try_recv().is_ok() {}
            let moved = monitor.pointer_move(f64::from(spot.0), f64::from(spot.1));
            let deadline = std::time::Instant::now() + Duration::from_secs(1);
            while let Ok(p) = cursor_rx
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            {
                seen = Some(p);
                if p == spot {
                    break;
                }
            }
            println!("pointer_move to {spot:?}: {moved:?}, cursor at {seen:?}");
            if seen == Some(spot) {
                break;
            }
        }
        println!("cursor on the virtual monitor at {seen:?}");
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(f) => {
                let mut ppm = format!("P6\n{} {}\n255\n", f.width, f.height).into_bytes();
                for px in f.bytes.as_chunks::<4>().0 {
                    ppm.extend_from_slice(&[px[2], px[1], px[0]]);
                }
                let path = format!("{out}/{name}.ppm");
                std::fs::write(&path, ppm).expect("write");
                println!("frame {}x{} saved to {path}", f.width, f.height);
            }
            Err(_) => println!("no frame"),
        }
        drop(viewer);
    };
    grab("virtual-a");
    println!("resized: {}", monitor.resize(w2, h2));
    show("resized");
    std::thread::sleep(Duration::from_millis(500));
    grab("virtual-b");
    if hold > 0 {
        std::thread::sleep(Duration::from_secs(hold.into()));
    }
    monitor.close();
    std::thread::sleep(Duration::from_millis(500));
    show("removed");
}

#[cfg(not(target_os = "linux"))]
fn main() {}
