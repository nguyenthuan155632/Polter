//! Display modes and virtual displays on a private headless Sway: the output is given a new
//! size through wlr-output-management, and a virtual display is made, resized and removed where
//! the Sway is new enough to remove one (1.8 or later; older ones refuse to make it). Skipped
//! when sway is not installed.
//!
//! One test only: it points `WAYLAND_DISPLAY` and `SWAYSOCK` at its own Sway for the whole
//! process.

#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use polter_desktop::{Desktop, Output, VirtualSlot};

fn installed(program: &str) -> bool {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .any(|dir| dir.join(program).is_file())
}

struct Sway(Child, PathBuf);

impl Drop for Sway {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

fn start() -> Sway {
    let runtime = std::env::temp_dir().join(format!("polter-sway-{}", std::process::id()));
    std::fs::create_dir_all(&runtime).unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = runtime.join("config");
    std::fs::write(&config, "output * resolution 1280x720\n").unwrap();
    std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    std::env::remove_var("DISPLAY");
    let child = Command::new("sway")
        .arg("-c")
        .arg(&config)
        .env("WLR_BACKENDS", "headless")
        .env("WLR_RENDERER", "pixman")
        .env("WLR_LIBINPUT_NO_DEVICES", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("sway starts");
    let sway = Sway(child, runtime.clone());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let entries: Vec<String> = std::fs::read_dir(&runtime)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        let wayland = entries
            .iter()
            .find(|n| n.starts_with("wayland-") && !n.ends_with(".lock"));
        let sock = entries.iter().find(|n| n.starts_with("sway-ipc."));
        if let (Some(w), Some(s)) = (wayland, sock) {
            std::env::set_var("WAYLAND_DISPLAY", w);
            std::env::set_var("SWAYSOCK", runtime.join(s));
            break;
        }
        assert!(Instant::now() < deadline, "sway starts its sockets");
        std::thread::sleep(Duration::from_millis(50));
    }
    // The outputs come up a moment after the sockets.
    while polter_desktop::outputs()
        .map(|l| l.is_empty())
        .unwrap_or(true)
    {
        assert!(Instant::now() < deadline, "sway shows an output");
        std::thread::sleep(Duration::from_millis(50));
    }
    sway
}

fn outputs() -> Vec<Output> {
    polter_desktop::outputs_of(&Desktop::Wlroots).expect("outputs")
}

fn wait_for(mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

#[test]
fn headless_sway_modes_and_virtual_displays() {
    if !installed("sway") {
        eprintln!("skipped: sway is not installed");
        return;
    }
    let _sway = start();
    let desktop = polter_desktop::detect();
    assert_eq!(desktop, Desktop::Wlroots);
    assert!(polter_desktop::modes_switchable(&desktop));
    let main = outputs()[0].clone();
    assert_eq!((main.pixel_width, main.pixel_height), (1280, 720));

    // A new size through output management.
    polter_desktop::set_custom_mode(&desktop, main.id, 1024, 768).expect("new size");
    assert!(wait_for(|| {
        outputs()
            .iter()
            .any(|o| o.id == main.id && (o.pixel_width, o.pixel_height) == (1024, 768))
    }));
    // A listed mode that does not exist is refused.
    assert!(polter_desktop::set_mode(&desktop, main.id, 99).is_err());
    polter_desktop::set_custom_mode(&desktop, main.id, 1280, 720).expect("size back");

    if !polter_desktop::virtual_offered(&desktop) {
        // Sway 1.7 cannot remove a headless output again: nothing is made.
        let before = outputs().len();
        assert!(
            polter_desktop::add_virtual(&desktop, VirtualSlot::Display, 400, 800, true).is_err()
        );
        assert_eq!(outputs().len(), before);
        eprintln!("virtual displays skipped: this Sway is older than 1.8");
        return;
    }
    let id = polter_desktop::add_virtual(&desktop, VirtualSlot::Display, 400, 800, true)
        .expect("virtual display");
    assert_eq!(
        polter_desktop::virtual_output(&desktop, VirtualSlot::Display),
        Some(id)
    );
    assert!(wait_for(|| outputs().iter().any(|o| o.id == id
        && (o.width, o.height) == (400, 800)
        && (o.pixel_width, o.pixel_height) == (800, 1600))));
    assert_eq!(
        polter_desktop::add_virtual(&desktop, VirtualSlot::Display, 600, 600, false),
        Ok(id)
    );
    assert!(wait_for(|| outputs().iter().any(
        |o| o.id == id && (o.pixel_width, o.pixel_height) == (600, 600)
    )));
    polter_desktop::remove_virtual(&desktop, VirtualSlot::Display).expect("removed");
    assert_eq!(
        polter_desktop::virtual_output(&desktop, VirtualSlot::Display),
        None
    );
    assert!(wait_for(|| !outputs().iter().any(|o| o.id == id)));
}
