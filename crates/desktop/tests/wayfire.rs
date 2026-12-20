//! Virtual displays on a private headless Wayfire (with its `ipc` and `ipc-rules` plugins, the
//! pixman renderer): one is made, resized and removed, and one a crashed run left behind is
//! found again from its record. Skipped when Wayfire is not installed, cannot start, or is
//! older than 0.9 (no headless outputs over IPC).
//!
//! One test only: it points `WAYLAND_DISPLAY` and `WAYFIRE_SOCKET` at its own Wayfire for the
//! whole process.

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use polter_desktop::{Desktop, Output, VirtualSlot};

fn installed(program: &str) -> bool {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .any(|dir| dir.join(program).is_file())
}

fn wait_for(mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    false
}

struct Wayfire(Child, PathBuf);

impl Drop for Wayfire {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

fn first_entry(dir: &Path, pick: impl Fn(&str) -> bool) -> Option<String> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .find(|n| pick(n))
}

fn start() -> Option<Wayfire> {
    let runtime = std::env::temp_dir().join(format!("polter-wayfire-{}", std::process::id()));
    std::fs::create_dir_all(&runtime).ok()?;
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).ok()?;
    let config = runtime.join("wayfire.ini");
    std::fs::write(
        &config,
        "[core]\nplugins = ipc ipc-rules\nxwayland = false\n",
    )
    .ok()?;
    let socket = runtime.join("wayfire.socket");
    std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    std::env::remove_var("DISPLAY");
    std::env::remove_var("WAYLAND_DISPLAY");
    std::env::remove_var("SWAYSOCK");
    std::env::remove_var("HYPRLAND_INSTANCE_SIGNATURE");
    std::env::remove_var("WAYFIRE_SOCKET");
    let child = Command::new("wayfire")
        .arg("-c")
        .arg(&config)
        .env("_WAYFIRE_SOCKET", &socket)
        .env("WLR_BACKENDS", "headless")
        .env("WLR_RENDERER", "pixman")
        .env("WLR_LIBINPUT_NO_DEVICES", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut wayfire = Wayfire(child, runtime.clone());
    let wayland = || {
        first_entry(&runtime, |n| {
            n.starts_with("wayland-") && !n.ends_with(".lock")
        })
    };
    let up = wait_for(|| {
        socket.exists() && wayland().is_some() || wayfire.0.try_wait().ok().flatten().is_some()
    });
    if !up || wayfire.0.try_wait().ok().flatten().is_some() {
        return None;
    }
    std::env::set_var("WAYFIRE_SOCKET", &socket);
    std::env::set_var("WAYLAND_DISPLAY", wayland()?);
    Some(wayfire)
}

fn outputs() -> Vec<Output> {
    polter_desktop::outputs().unwrap_or_default()
}

#[test]
fn virtual_displays_are_made_resized_found_and_removed_on_wayfire() {
    if !installed("wayfire") {
        eprintln!("skipped: Wayfire is not installed");
        return;
    }
    let Some(_wayfire) = start() else {
        eprintln!("skipped: Wayfire did not start");
        return;
    };
    let desktop = polter_desktop::detect();
    assert_eq!(desktop, Desktop::Wlroots);
    if !polter_desktop::virtual_offered(&desktop) {
        eprintln!("skipped: this Wayfire makes no headless outputs over IPC (0.9 or later)");
        return;
    }
    for slot in VirtualSlot::ALL {
        polter_desktop::remove_virtual(&desktop, slot).expect("nothing to remove");
    }

    // Made HiDPI: twice the pixels, the points asked for.
    let id = polter_desktop::add_virtual(&desktop, VirtualSlot::Room, 400, 800, true)
        .expect("virtual display");
    assert!(
        wait_for(|| outputs().iter().any(|o| o.id == id
            && (o.width, o.height) == (400, 800)
            && (o.pixel_width, o.pixel_height) == (800, 1600))),
        "{:?}",
        outputs()
    );
    // Found again from its record, as a later run finds what a crashed one left.
    assert_eq!(
        polter_desktop::virtual_output(&desktop, VirtualSlot::Room),
        Some(id)
    );
    assert_eq!(
        polter_desktop::virtual_output(&desktop, VirtualSlot::Display),
        None
    );
    // Resized in place.
    assert_eq!(
        polter_desktop::add_virtual(&desktop, VirtualSlot::Room, 600, 600, false),
        Ok(id)
    );
    assert!(
        wait_for(|| outputs().iter().any(|o| o.id == id
            && (o.width, o.height) == (600, 600)
            && (o.pixel_width, o.pixel_height) == (600, 600))),
        "{:?}",
        outputs()
    );
    polter_desktop::remove_virtual(&desktop, VirtualSlot::Room).expect("removed");
    assert!(wait_for(|| !outputs().iter().any(|o| o.id == id)));
    assert_eq!(
        polter_desktop::virtual_output(&desktop, VirtualSlot::Room),
        None
    );
}
