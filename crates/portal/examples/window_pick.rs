//! Picks one window through the desktop's sharing dialog and drives it from commands on stdin,
//! for tests on real desktops. View only unless the desktop is GNOME (`XDG_CURRENT_DESKTOP`).
//!
//! Usage: window_pick [PPM]   (the first picture is saved there; PROBE_TIMEOUT: seconds to wait
//! for the pick)
//! Commands, one per line: move X Y (picture pixels) | click | size | alive | sleep SECONDS | quit
#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod linux {
    use polter_portal::{window_picker, CaptureEvent, BTN_LEFT};
    use std::io::BufRead;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    fn write_ppm(path: &str, f: &polter_portal::Frame) {
        let mut out = format!("P6\n{} {}\n255\n", f.width, f.height).into_bytes();
        for px in f.bytes.as_chunks::<4>().0 {
            out.extend_from_slice(&[px[2], px[1], px[0]]);
        }
        let _ = std::fs::write(path, out);
    }

    pub fn main() {
        let ppm = std::env::args().nth(1);
        println!("OFFERED {}", window_picker().offered());
        let limit: u32 = std::env::var("PROBE_TIMEOUT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(120);
        let mut said = false;
        let pick = match window_picker().pick(|seconds| {
            if !said {
                println!("WAITING pick a window on the computer ({seconds}s)");
                said = true;
            }
            seconds < limit
        }) {
            Ok(p) => p,
            Err(e) => {
                println!("PICK-ERROR {e:?}: {e}");
                return;
            }
        };
        let given = pick
            .session()
            .streams()
            .first()
            .map(|s| (s.width, s.height));
        println!(
            "PICKED id={:#x} stream={} control={} size={:?} portal size={given:?}",
            pick.id,
            pick.stream(),
            pick.controllable(),
            pick.size()
        );
        let saved = Arc::new(Mutex::new(false));
        let watched = Arc::clone(&pick);
        let capture = pick.session().capture(pick.stream(), move |e| match e {
            CaptureEvent::Resized { width, height, .. } => println!("RESIZED {width}x{height}"),
            CaptureEvent::Frame(f) => {
                let mut saved = saved.lock().unwrap();
                if watched.size() != (f.width, f.height) || !*saved {
                    println!("FRAME {}x{}", f.width, f.height);
                }
                watched.set_size(f.width, f.height);
                if !*saved {
                    *saved = true;
                    if let Some(path) = &ppm {
                        write_ppm(path, &f);
                    }
                }
            }
            CaptureEvent::Cursor(_) | CaptureEvent::GpuFrame(_) => {}
            CaptureEvent::Ended(why) => {
                watched.end();
                println!("ENDED {why:?}");
            }
        });
        let _capture = match capture {
            Ok(c) => {
                c.end_when_unlinked();
                c
            }
            Err(e) => {
                println!("CAPTURE-ERROR {e:?}");
                return;
            }
        };
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let words: Vec<&str> = line.split_whitespace().collect();
            let num = |i: usize| {
                words
                    .get(i)
                    .and_then(|w| w.parse::<f64>().ok())
                    .unwrap_or(0.0)
            };
            match words.first().copied() {
                Some("move") => println!("move {:?}", pick.pointer_move(num(1), num(2))),
                Some("click") => {
                    let s = pick.session();
                    let r = s
                        .pointer_button(BTN_LEFT, true)
                        .and_then(|_| s.pointer_button(BTN_LEFT, false));
                    println!("click {r:?}");
                }
                Some("size") => println!("SIZE {:?}", pick.size()),
                Some("alive") => println!("ALIVE {}", pick.alive()),
                Some("sleep") => std::thread::sleep(Duration::from_secs_f64(num(1))),
                Some("quit") => break,
                _ => {}
            }
        }
        println!("ALIVE {}", pick.alive());
    }
}
