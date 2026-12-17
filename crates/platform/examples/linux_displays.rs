//! Prints the display rows and exercises mode matching and power on Linux.
//! Usage: `linux_displays [match WIDTH HEIGHT | undo | awake SECONDS | rouse]`.

#[cfg(target_os = "linux")]
fn main() {
    use polter_platform::{MemorySettingsStore, ScreenSet};
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut set = ScreenSet::new(MemorySettingsStore::default());
    let _ = set.revive_virtual();
    println!(
        "permissions {:?} problem {:?}",
        polter_platform::permissions::status(),
        polter_platform::permissions::problem()
    );
    for row in set.list() {
        println!("{row:?}");
    }
    let Some(main) = set.resolve("main") else {
        println!("no display");
        return;
    };
    match args.first().map(String::as_str) {
        Some("match") => {
            let w = args[1].parse().unwrap();
            let h = args[2].parse().unwrap();
            println!("match {w}x{h}: {:?}", set.match_mode(main, w, h, false));
            println!("after: {:?}", set.row(main, None));
            println!("undo: {:?}", set.undo_mode(main, false));
            println!("after undo: {:?}", set.row(main, None));
        }
        Some("awake") => {
            polter_platform::power::keep_awake(true);
            println!("holding: {}", polter_platform::power::holds_awake());
            for _ in 0..args[1].parse().unwrap() {
                std::thread::sleep(std::time::Duration::from_secs(1));
                println!("saver: {}", saver_state());
            }
            polter_platform::power::keep_awake(false);
            println!("released: {}", !polter_platform::power::holds_awake());
        }
        Some("rouse") => polter_platform::power::rouse_display(),
        Some("saver") => println!("saver: {}", saver_state()),
        _ => {}
    }
    println!("virtual: {:?}", set.ensure_virtual(1920, 1080, false));
}

/// Screen saver state as the MIT-SCREEN-SAVER extension reports it.
#[cfg(target_os = "linux")]
fn saver_state() -> String {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::screensaver::ConnectionExt as _;
    let Ok((conn, n)) = x11rb::connect(None) else {
        return "no X".into();
    };
    let root = conn.setup().roots[n].root;
    match conn.screensaver_query_info(root).map(|c| c.reply()) {
        Ok(Ok(r)) => format!("state {} idle {} ms", r.state, r.ms_since_user_input),
        _ => "unknown".into(),
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {}
