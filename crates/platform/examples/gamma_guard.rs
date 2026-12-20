//! Checks the gamma guard of the X11 privacy screen by hand. `gamma_guard dark` blacks out the
//! displays, prints `dark N` and waits to be killed; `gamma_guard lit` blacks them out and lights
//! them up again; `gamma_guard ramps` prints each CRTC's red ramp ends. Like the host, it runs
//! as the guard when started with the guard argument.

#[cfg(target_os = "linux")]
fn main() {
    use std::io::Write as _;
    use x11rb::connection::Connection as _;
    use x11rb::protocol::randr::ConnectionExt as _;

    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(polter_platform::GAMMA_GUARD_FLAG) {
        std::process::exit(polter_platform::run_gamma_guard());
    }
    match args.get(1).map(String::as_str) {
        Some("dark") => {
            println!("offered {}", polter_platform::blackout_offered());
            println!("dark {}", polter_platform::black_out());
            let _ = std::io::stdout().flush();
            loop {
                std::thread::park();
            }
        }
        Some("lit") => {
            println!("dark {}", polter_platform::black_out());
            polter_platform::light_up();
            println!("lit");
        }
        Some("ramps") => {
            let (conn, screen) = x11rb::connect(None).expect("an X display");
            let root = conn.setup().roots[screen].root;
            let res = conn
                .randr_get_screen_resources_current(root)
                .unwrap()
                .reply()
                .unwrap();
            for crtc in res.crtcs {
                let Ok(g) = conn.randr_get_crtc_gamma(crtc).unwrap().reply() else {
                    continue;
                };
                let (first, last) = (g.red.first(), g.red.last());
                println!("crtc {crtc} size {} red {first:?}..{last:?}", g.red.len());
            }
        }
        _ => eprintln!("usage: gamma_guard dark|lit|ramps"),
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {}
