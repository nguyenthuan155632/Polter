//! Virtual displays on a private headless Hyprland: one is made, resized and removed, and one a
//! crashed run left behind is found again by its name. Skipped when Hyprland is not installed
//! or cannot start (it needs a DRM render node, even headless: a container without `/dev/dri`
//! has none).
//!
//! One test only: it points `WAYLAND_DISPLAY` and `HYPRLAND_INSTANCE_SIGNATURE` at its own
//! Hyprland for the whole process.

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

struct Hyprland(Child, PathBuf);

impl Drop for Hyprland {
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

fn start() -> Option<Hyprland> {
    let runtime = std::env::temp_dir().join(format!("polter-hypr-{}", std::process::id()));
    std::fs::create_dir_all(&runtime).ok()?;
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).ok()?;
    let version = Command::new("Hyprland").arg("--version").output().ok()?;
    let version = String::from_utf8_lossy(&version.stdout).into_owned();
    let minor: u32 = version
        .split_whitespace()
        .nth(1)
        .and_then(|v| v.split('.').nth(1)?.parse().ok())
        .unwrap_or(0);
    // The Lua configuration came with 0.55 and is the only one from 0.57; empty is enough.
    let config = runtime.join(if minor >= 55 {
        "hyprland.lua"
    } else {
        "hyprland.conf"
    });
    std::fs::write(&config, "").ok()?;
    std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    std::env::remove_var("DISPLAY");
    std::env::remove_var("WAYLAND_DISPLAY");
    std::env::remove_var("SWAYSOCK");
    std::env::remove_var("HYPRLAND_INSTANCE_SIGNATURE");
    let root = std::fs::read_to_string("/proc/self/status").is_ok_and(|s| {
        s.lines()
            .any(|l| l.starts_with("Uid:") && l.split_whitespace().nth(1) == Some("0"))
    });
    let mut command = Command::new("Hyprland");
    command
        .arg("-c")
        .arg(&config)
        .env("HYPRLAND_HEADLESS_ONLY", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if root {
        command.arg("--i-am-really-stupid");
    }
    let mut hyprland = Hyprland(command.spawn().ok()?, runtime.clone());
    let instance = || {
        let signature = first_entry(&runtime.join("hypr"), |_| true)?;
        let socket = runtime.join("hypr").join(&signature).join(".socket.sock");
        socket.exists().then_some(signature)
    };
    let wayland = || {
        first_entry(&runtime, |n| {
            n.starts_with("wayland-") && !n.ends_with(".lock")
        })
    };
    let up = wait_for(|| {
        instance().is_some() && wayland().is_some()
            || hyprland.0.try_wait().ok().flatten().is_some()
    });
    if !up || hyprland.0.try_wait().ok().flatten().is_some() {
        return None;
    }
    std::env::set_var("HYPRLAND_INSTANCE_SIGNATURE", instance()?);
    std::env::set_var("WAYLAND_DISPLAY", wayland()?);
    wait_for(polter_desktop::hypr_ipc::running).then_some(hyprland)
}

fn outputs() -> Vec<Output> {
    polter_desktop::outputs().unwrap_or_default()
}

#[test]
fn virtual_displays_are_made_resized_found_and_removed_on_hyprland() {
    if !installed("Hyprland") {
        eprintln!("skipped: Hyprland is not installed");
        return;
    }
    let Some(_hyprland) = start() else {
        eprintln!("skipped: Hyprland did not start (it needs a DRM render node, even headless)");
        return;
    };
    let desktop = polter_desktop::detect();
    assert_eq!(desktop, Desktop::Wlroots);
    assert!(polter_desktop::virtual_offered(&desktop));
    // Nothing left from an earlier run.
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
    // Found again by its name, as a later run finds what a crashed one left.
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
    assert!(wait_for(|| outputs().iter().any(
        |o| o.id == id && (o.pixel_width, o.pixel_height) == (600, 600)
    )));
    polter_desktop::remove_virtual(&desktop, VirtualSlot::Room).expect("removed");
    assert!(wait_for(|| !outputs().iter().any(|o| o.id == id)));
    assert_eq!(
        polter_desktop::virtual_output(&desktop, VirtualSlot::Room),
        None
    );
}
