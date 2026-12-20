//! Drives a portal session from commands on stdin, for tests on real desktops.
//!
//! Usage: portal_probe [TOKEN_FILE]   (the restore token is read from and saved to the file)
//! Commands, one per line:
//!   streams | capture SECONDS [PPM_PREFIX] | move STREAM X Y | rel DX DY | button CODE 0|1
//!   click CODE | scroll DX DY | scrollstop | wheel V|H STEPS | key CODE | keysym HEX | type TEXT
//!   combo HEX... (keysyms held together) | clipset TEXT | clipget | cliptypes | sleep SECONDS | closed | quit
//!   caps (prints CAPS and the state the desktop reports) | setcaps 0|1
//!   vmon W H (a GNOME virtual display made by this process) | vmove X Y (pointer onto it)
#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod linux {
    use polter_portal::{Axis, CaptureEvent, Options, Progress, Session};
    use std::io::BufRead;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    fn write_ppm(path: &str, f: &polter_portal::Frame) {
        let mut out = format!("P6\n{} {}\n255\n", f.width, f.height).into_bytes();
        for px in f.bytes.as_chunks::<4>().0 {
            out.extend_from_slice(&[px[2], px[1], px[0]]);
        }
        let _ = std::fs::write(path, out);
    }

    pub fn main() {
        let token_file = std::env::args().nth(1);
        let mut options = Options::default();
        if let Some(t) = token_file
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
        {
            options.restore_token = Some(t.trim().to_string());
        }
        if let Ok(s) = std::env::var("PROBE_TIMEOUT") {
            options.approval_timeout = Duration::from_secs(s.parse().unwrap_or(120));
        }
        let started = Instant::now();
        let mut said = false;
        let session = Session::open(
            &options,
            |e| println!("EVENT {e:?}"),
            |p| {
                if !said {
                    let Progress::WaitingForApproval { seconds } = p;
                    println!("WAITING approve the request on the computer ({seconds}s)");
                    said = true;
                }
                true
            },
        );
        let session = match session {
            Ok(s) => s,
            Err(e) => {
                println!("OPEN-ERROR {e:?}: {e}");
                return;
            }
        };
        println!(
            "OPENED in {} ms persistent={} input={} clipboard={} cursor_meta={} token={} eis={}",
            started.elapsed().as_millis(),
            session.persistent(),
            session.input_allowed(),
            session.clipboard_available(),
            session.cursor_as_metadata(),
            session.restore_token().is_some(),
            session.input_through_eis()
        );
        if let (Some(p), Some(t)) = (&token_file, session.restore_token()) {
            let _ = std::fs::write(p, t);
        }
        for s in session.streams() {
            println!("STREAM {s:?}");
        }
        let mut vmon: Option<std::sync::Arc<polter_portal::mutter::VirtualMonitor>> = None;
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            let mut parts = line.splitn(2, ' ');
            let cmd = parts.next().unwrap_or("");
            let rest = parts.next().unwrap_or("");
            let a: Vec<&str> = rest.split_whitespace().collect();
            let num = |i: usize| a.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
            let result = match cmd {
                "streams" => {
                    for s in session.streams() {
                        println!("STREAM {s:?}");
                    }
                    Ok(())
                }
                "capture" => {
                    let secs = num(0);
                    let prefix = a.get(1).map(|s| s.to_string());
                    capture(&session, secs, prefix);
                    Ok(())
                }
                "move" => {
                    // Stream 0 means the first stream.
                    let id = match num(0) as u32 {
                        0 => session.streams().first().map(|s| s.id).unwrap_or(0),
                        id => id,
                    };
                    session.pointer_move(id, num(1), num(2))
                }
                "combo" => {
                    let syms: Vec<u32> = a
                        .iter()
                        .filter_map(|v| u32::from_str_radix(v.trim_start_matches("0x"), 16).ok())
                        .collect();
                    syms.iter()
                        .try_for_each(|&k| session.keysym(k, true))
                        .and_then(|_| {
                            syms.iter()
                                .rev()
                                .try_for_each(|&k| session.keysym(k, false))
                        })
                }
                "rel" => session.pointer_move_relative(num(0), num(1)),
                "button" => session.pointer_button(num(0) as u32, num(1) != 0.0),
                "click" => session
                    .pointer_button(num(0) as u32, true)
                    .and_then(|_| session.pointer_button(num(0) as u32, false)),
                "scroll" => session.scroll(num(0), num(1)),
                "scrollstop" => session.scroll_stop(),
                "wheel" => session.scroll_discrete(
                    if a.first() == Some(&"H") {
                        Axis::Horizontal
                    } else {
                        Axis::Vertical
                    },
                    num(1) as i32,
                ),
                "key" => session
                    .key(num(0) as u32, true)
                    .and_then(|_| session.key(num(0) as u32, false)),
                "keyraw" => session.key(num(0) as u32, num(1) != 0.0),
                "keysymraw" => {
                    let k =
                        u32::from_str_radix(a.first().unwrap_or(&"0").trim_start_matches("0x"), 16)
                            .unwrap_or(0);
                    session.keysym(k, num(1) != 0.0)
                }
                "keysym" => {
                    let k =
                        u32::from_str_radix(a.first().unwrap_or(&"0").trim_start_matches("0x"), 16)
                            .unwrap_or(0);
                    session
                        .keysym(k, true)
                        .and_then(|_| session.keysym(k, false))
                }
                "type" => session.type_text(&rest.replace("\\n", "\n")),
                "clipset" => session.set_clipboard_text(rest),
                "clipget" => session.clipboard_text().map(|t| println!("CLIP {t:?}")),
                "cliptypes" => {
                    println!("CLIPTYPES {:?}", session.clipboard_mime_types());
                    Ok(())
                }
                "sleep" => {
                    std::thread::sleep(Duration::from_secs_f64(num(0)));
                    Ok(())
                }
                "vmon" => polter_portal::mutter::VirtualMonitor::open(num(0) as u32, num(1) as u32)
                    .map(|m| {
                        println!("VMON {}", m.connector());
                        vmon = Some(m);
                    }),
                "vmove" => match &vmon {
                    Some(m) => m.pointer_move(num(0), num(1)),
                    None => Err(polter_portal::Error::Portal("no virtual display".into())),
                },
                "caps" => {
                    println!("CAPS {:?}", session.caps_lock());
                    Ok(())
                }
                "setcaps" => session
                    .set_caps_lock(num(0) != 0.0)
                    .map(|now| println!("SETCAPS {now:?}")),
                "closed" => {
                    println!("CLOSED {}", session.is_closed());
                    Ok(())
                }
                "quit" => break,
                _ => Ok(()),
            };
            match result {
                Ok(()) => println!("OK {cmd}"),
                Err(e) => println!("ERR {cmd} {e:?}: {e}"),
            }
        }
        println!("BYE");
    }

    fn capture(session: &Session, secs: f64, prefix: Option<String>) {
        for s in session.streams() {
            let stats = Arc::new(Mutex::new((
                0u32,
                0u32,
                0u32,
                None::<polter_portal::Frame>,
                Vec::new(),
            )));
            let st = Arc::clone(&stats);
            let started = Instant::now();
            let cap = session.capture(s.id, move |e| {
                let mut g = st.lock().unwrap();
                match e {
                    CaptureEvent::Frame(f) => {
                        g.0 += 1;
                        if g.0 == 1 {
                            g.4.push(format!(
                                "first frame after {} ms {}x{} stride {} ts_age_ms {}",
                                started.elapsed().as_millis(),
                                f.width,
                                f.height,
                                f.stride,
                                (polter_portal::pipewire::monotonic_ns() - f.timestamp_ns)
                                    / 1_000_000
                            ));
                        }
                        g.3 = Some(f);
                    }
                    CaptureEvent::Cursor(c) => {
                        g.1 += 1;
                        if c.shape.is_some() {
                            g.2 += 1;
                        }
                        if g.1 <= 3 || c.shape.is_some() && g.2 <= 2 {
                            let shape = c
                                .shape
                                .as_ref()
                                .map(|s| (s.width, s.height, s.hotspot_x, s.hotspot_y));
                            g.4.push(format!(
                                "cursor visible={} at {},{} shape={shape:?}",
                                c.visible, c.x, c.y
                            ));
                        }
                    }
                    other => g.4.push(format!("{other:?}")),
                }
            });
            match cap {
                Err(e) => println!("CAPTURE-ERROR {e:?}: {e}"),
                Ok(cap) => {
                    std::thread::sleep(Duration::from_secs_f64(secs));
                    drop(cap);
                    let g = stats.lock().unwrap();
                    for l in &g.4 {
                        println!("  {l}");
                    }
                    println!(
                        "CAPTURE stream={} frames={} cursor_updates={} shapes={}",
                        s.id, g.0, g.1, g.2
                    );
                    if let (Some(p), Some(f)) = (&prefix, &g.3) {
                        write_ppm(&format!("{p}-{}.ppm", s.id), f);
                    }
                }
            }
        }
    }
}
