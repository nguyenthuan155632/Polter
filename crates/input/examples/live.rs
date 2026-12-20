//! Drives a real input session on the running X11 or Wayland desktop, for behaviour tests:
//! `live type FILE [CHUNK]`, `live press CODE...`, `live say TEXT`, `live mixed`, `live move X Y [DISPLAY]`, `live click X Y`,
//! `live double X Y`, `live drag X1 Y1 X2 Y2`, `live scroll DX DY [lines]`, `live keys`,
//! `live paste X Y [terminal]`,
//! `live hold-and-drop`. Coordinates are normalized (0 to 1).

#[cfg(target_os = "linux")]
fn main() {
    use polter_input::PlatformInputSession;
    use std::time::{Duration, Instant};

    fn text_message(text: &str) -> Vec<u8> {
        let mut out = String::from("{\"type\":\"text\",\"text\":\"");
        for c in text.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                c => out.push(c),
            }
        }
        out.push_str("\"}");
        out.into_bytes()
    }
    fn key(down: bool, mods: u8, code: &str) -> Vec<u8> {
        let mut d = vec![if down { 5 } else { 6 }, mods, 0, code.len() as u8];
        d.extend_from_slice(code.as_bytes());
        d
    }
    fn tap(s: &mut PlatformInputSession, code: &str) {
        s.handle(&key(true, 0, code));
        s.handle(&key(false, 0, code));
    }
    fn unit(v: f64) -> u16 {
        (v.clamp(0.0, 1.0) * 65535.0).round() as u16
    }
    fn mv(x: f64, y: f64) -> Vec<u8> {
        let mut d = vec![1, 0];
        d.extend_from_slice(&unit(x).to_le_bytes());
        d.extend_from_slice(&unit(y).to_le_bytes());
        d.extend_from_slice(&0u32.to_le_bytes());
        d
    }
    fn button(down: bool, b: u8, x: f64, y: f64, mods: u8) -> Vec<u8> {
        let mut d = vec![if down { 2 } else { 3 }, mods, b];
        d.extend_from_slice(&unit(x).to_le_bytes());
        d.extend_from_slice(&unit(y).to_le_bytes());
        d.extend_from_slice(&0u32.to_le_bytes());
        d
    }
    fn wheel(pixels: bool, dx: f32, dy: f32) -> Vec<u8> {
        let mut d = vec![4, 0, u8::from(pixels)];
        d.extend_from_slice(&0u16.to_le_bytes());
        d.extend_from_slice(&0u16.to_le_bytes());
        d.extend_from_slice(&dx.to_bits().to_le_bytes());
        d.extend_from_slice(&dy.to_bits().to_le_bytes());
        d
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let num = |i: usize| -> f64 { args.get(i).and_then(|v| v.parse().ok()).unwrap_or(0.5) };
    let display: u32 = std::env::var("POLTER_DISPLAY_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut s = PlatformInputSession::new(display);
    if let Some(ms) = std::env::var("LIVE_WARM_MS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        // Opens the injector first, so a test can stop a client after the keyboard exists.
        s.handle(&mv(0.5, 0.5));
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
    match args.first().map(String::as_str) {
        Some("type") => {
            let text = std::fs::read_to_string(&args[1]).expect("text file");
            let chunk: usize = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(1024);
            let chars: Vec<char> = text.chars().collect();
            let start = Instant::now();
            for part in chars.chunks(chunk) {
                let part: String = part.iter().collect();
                s.handle(&text_message(&part));
            }
            eprintln!(
                "typed {} chars in {} ms",
                chars.len(),
                start.elapsed().as_millis()
            );
        }
        Some("press") => {
            // Taps each key code in turn, as a hardware keyboard sends a password.
            for code in &args[1..] {
                tap(&mut s, code);
                std::thread::sleep(Duration::from_millis(30));
            }
        }
        Some("say") => {
            // Sends the words as one text message, as a phone keyboard does.
            s.handle(&text_message(&args[1..].join(" ")));
        }
        Some("mixed") => {
            // As a phone keyboard sends a correction: text, Backspaces, the replacement.
            s.handle(&text_message("tieng"));
            for _ in 0..4 {
                tap(&mut s, "Backspace");
            }
            s.handle(&text_message("iếng Việt "));
            tap(&mut s, "Backspace");
            s.handle(&text_message("! Đ"));
            tap(&mut s, "Backspace");
            s.handle(&text_message("đ😀"));
            tap(&mut s, "KeyA");
            s.handle(&key(true, 1, "ShiftLeft"));
            tap(&mut s, "KeyB");
            s.handle(&key(false, 0, "ShiftLeft"));
            s.handle(&text_message("ữ\n"));
        }
        Some("move") => {
            s.handle(&mv(num(1), num(2)));
            if std::env::var_os("LIVE_CHECK").is_some() {
                use x11rb::connection::Connection;
                use x11rb::protocol::xproto::ConnectionExt;
                let (conn, screen) = x11rb::connect(None).expect("X11");
                let root = conn.setup().roots[screen].root;
                for _ in 0..3 {
                    let p = conn.query_pointer(root).unwrap().reply().unwrap();
                    eprintln!("pointer {} {}", p.root_x, p.root_y);
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
        }
        Some("paste") => {
            // A paste-at-point as a dropped file's: a click, then the paste shortcut (the
            // terminal one with `terminal`).
            let terminal = args.get(3).is_some_and(|a| a == "terminal");
            println!("pasted: {}", s.click_and_paste(num(1), num(2), terminal));
        }
        Some("click") => {
            s.handle(&mv(num(1), num(2)));
            s.handle(&button(true, 0, num(1), num(2), 0));
            s.handle(&button(false, 0, num(1), num(2), 0));
        }
        Some("double") => {
            // A double tap whose second touch lands two pixels off.
            let (x, y) = (num(1), num(2));
            for dx in [0.0, 0.002] {
                s.handle(&button(true, 0, x + dx, y, 0));
                s.handle(&button(false, 0, x + dx, y, 0));
            }
        }
        Some("modclick") => {
            s.handle(&button(true, 2, num(1), num(2), 1 | 2));
            s.handle(&button(false, 2, num(1), num(2), 0));
        }
        Some("drag") => {
            s.handle(&button(true, 0, num(1), num(2), 0));
            for i in 1..=10 {
                let t = f64::from(i) / 10.0;
                s.handle(&mv(
                    num(1) + (num(3) - num(1)) * t,
                    num(2) + (num(4) - num(2)) * t,
                ));
                std::thread::sleep(Duration::from_millis(10));
            }
            s.handle(&button(false, 0, num(3), num(4), 0));
        }
        Some("scroll") => {
            let lines = args.get(3).is_some_and(|v| v == "lines");
            s.handle(&wheel(!lines, num(1) as f32, num(2) as f32));
        }
        Some("keys") => {
            let mut sent = Vec::new();
            for &(name, _) in polter_input::VIRTUAL_KEYS {
                if let Some(code) = polter_input::evdev_code(name) {
                    if !name.starts_with("Audio") {
                        tap(&mut s, name);
                        sent.push((code + 8).to_string());
                    }
                }
            }
            println!("{}", sent.join(" "));
        }
        Some("outputs") => {
            println!("{:?}", polter_desktop::detect());
            for o in polter_desktop::outputs().unwrap_or_default() {
                println!("{} {} {:?}", o.id, o.name, o);
            }
            return;
        }
        Some("held") => {
            // What the X server holds: pressed keycodes and the button mask.
            use x11rb::connection::Connection;
            use x11rb::protocol::xproto::ConnectionExt;
            let (conn, screen) = x11rb::connect(None).expect("X11");
            let root = conn.setup().roots[screen].root;
            let keymap = conn.query_keymap().unwrap().reply().unwrap().keys;
            let held: Vec<usize> = (0..256)
                .filter(|&k| keymap[k / 8] & (1 << (k % 8)) != 0)
                .collect();
            let mask = u16::from(conn.query_pointer(root).unwrap().reply().unwrap().mask);
            println!("keys {held:?} mask {mask:#x}");
            return;
        }
        Some("hold-and-drop") => {
            // Session `a` holds keys and a button and is dropped while `b` stays open.
            let mut b = PlatformInputSession::new(display);
            b.handle(&mv(0.5, 0.5));
            let mut a = PlatformInputSession::new(display);
            for code in ["ShiftLeft", "ControlLeft", "AltLeft", "MetaLeft"] {
                a.handle(&key(true, 0, code));
            }
            a.handle(&button(true, 0, 0.5, 0.5, 0));
            drop(a);
            tap(&mut b, "KeyA");
            b.handle(&text_message("\n"));
            drop(b);
        }
        _ => eprintln!("unknown command"),
    }
    if let Some(problem) = s.problem() {
        eprintln!("problem: {problem}");
        std::process::exit(1);
    }
    drop(s);
    // Let a pending keycode give-back finish before the process ends.
    std::thread::sleep(Duration::from_millis(5500));
}

#[cfg(not(target_os = "linux"))]
fn main() {}
