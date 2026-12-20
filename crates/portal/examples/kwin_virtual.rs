//! Test tool for a KDE Plasma session: makes a KWin virtual output, lists the outputs, moves
//! the pointer onto it, saves a picture of it and removes it.
//!
//! Usage: [ORIGIN_X=X] kwin_virtual [W H [SCALE [OUT_DIR [HOLD_SECONDS]]]]
#[cfg(target_os = "linux")]
fn main() {
    use polter_portal::kwin::{self, VirtualOutput};
    use polter_portal::CaptureEvent;
    use std::sync::{mpsc, Mutex};
    use std::time::{Duration, Instant};

    let args: Vec<String> = std::env::args().skip(1).collect();
    let num = |i: usize, d: u32| args.get(i).and_then(|v| v.parse().ok()).unwrap_or(d);
    let (w, h) = (num(0, 1170), num(1, 2532));
    let scale: f64 = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(1.0);
    let out = args.get(3).cloned().unwrap_or_else(|| "/tmp".into());
    let hold = num(4, 0);
    println!("available {}", kwin::virtual_available());
    let output = match VirtualOutput::open("Polter-test", "Polter Test", w, h, scale) {
        Ok(o) => o,
        Err(e) => {
            println!("open failed: {e}");
            std::process::exit(1);
        }
    };
    println!(
        "virtual output {} size {:?} scale {}",
        output.connector(),
        output.size(),
        output.scale()
    );
    println!(
        "found again: {}",
        kwin::virtual_output(output.connector()).is_some()
    );
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let (cursor_tx, cursor_rx) = mpsc::channel();
    let cursor_tx = Mutex::new(cursor_tx);
    let viewer = output.view(Box::new(move |e| match e {
        CaptureEvent::Frame(f) => {
            let _ = tx.lock().unwrap().send(f);
        }
        CaptureEvent::Cursor(c) if c.visible => {
            let _ = cursor_tx.lock().unwrap().send((c.x, c.y));
        }
        CaptureEvent::Ended(e) => println!("stream ended: {e}"),
        _ => {}
    }));
    // The pointer goes in desktop coordinates; KWin puts a new output right of the others
    // (ORIGIN_X, default the right edge of one 1920 wide screen).
    let origin_x: f64 = std::env::var("ORIGIN_X")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1920.0);
    let mut seen = None;
    for i in 0..5 {
        let spot = (100 + i * 10, 120);
        while cursor_rx.try_recv().is_ok() {}
        let moved = output.pointer_to(origin_x + f64::from(spot.0), f64::from(spot.1));
        let deadline = Instant::now() + Duration::from_secs(2);
        while let Ok(p) = cursor_rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            seen = Some(p);
        }
        println!("pointer_to {spot:?}: {moved:?}, cursor at {seen:?}");
        if seen.is_some() {
            break;
        }
    }
    match rx.recv_timeout(Duration::from_secs(15)) {
        Ok(f) => {
            let mut ppm = format!("P6\n{} {}\n255\n", f.width, f.height).into_bytes();
            for px in f.bytes.as_chunks::<4>().0 {
                ppm.extend_from_slice(&[px[2], px[1], px[0]]);
            }
            let path = format!("{out}/kwin-virtual.ppm");
            std::fs::write(&path, ppm).expect("write");
            println!("frame {}x{} saved to {path}", f.width, f.height);
        }
        Err(_) => println!("no frame"),
    }
    drop(viewer);
    if hold > 0 {
        std::thread::sleep(Duration::from_secs(hold.into()));
    }
    output.close();
    println!("closed {}", output.is_closed());
}

#[cfg(not(target_os = "linux"))]
fn main() {}
