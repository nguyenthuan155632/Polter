//! Files dropped on Sway (1.12 or later): the probe names the window under a point from the
//! layout tree, and the data-device drag drops the files into a foot terminal, which types
//! their paths. Run inside a Sway session (`SWAYSOCK` and `WAYLAND_DISPLAY` set), as the
//! development container's headless Sway; skipped elsewhere or without foot.

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use polter_transfer::{CancelToken, DropTargetProbe, NativeFileDrag};

fn wait_for(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    done()
}

fn sway_ready() -> bool {
    let set = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    if !set("SWAYSOCK") || !set("WAYLAND_DISPLAY") {
        eprintln!("not in a Sway session: skipped");
        return false;
    }
    if Command::new("foot").arg("--version").output().is_err() {
        eprintln!("foot is not installed: skipped");
        return false;
    }
    true
}

struct Foot(Child);

impl Drop for Foot {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A foot window titled `title` copying what is typed into `out`, alone on a fresh workspace.
fn foot(title: &str, out: &Path) -> Foot {
    polter_desktop::sway_ipc::run(&format!("workspace {title}")).unwrap();
    let child = Command::new("foot")
        .args(["--app-id", "foot", "--title", title, "sh", "-c"])
        .arg(format!(
            "stty -echo -icanon; printf ready > {0}.ready; cat > {0}",
            out.display()
        ))
        .spawn()
        .expect("foot");
    let ready = PathBuf::from(format!("{}.ready", out.display()));
    assert!(
        wait_for(Duration::from_secs(10), || ready.exists()),
        "foot did not start"
    );
    Foot(child)
}

/// Normalized point at the middle of the visible window whose title has `title`, and its
/// display.
fn middle_of(title: &str) -> Option<(f64, f64, u32)> {
    let layout = polter_desktop::sway_ipc::layout().ok()?;
    let view = layout
        .views
        .iter()
        .find(|v| v.title.contains(title) && v.visible)?;
    let screen = layout.screens.iter().find(|s| s.name == view.output)?;
    let unit = |v: f64, start: f64, size: f64| (v - start) / (size - 1.0);
    Some((
        unit(
            view.frame.x + view.frame.width / 2.0,
            screen.bounds.x,
            screen.bounds.width,
        ),
        unit(
            view.frame.y + view.frame.height / 2.0,
            screen.bounds.y,
            screen.bounds.height,
        ),
        polter_desktop::output_id(&screen.name),
    ))
}

#[test]
fn files_dropped_on_sway_reach_the_window_under_the_point() {
    if !sway_ready() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("polter-sway-drop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let typed = dir.join("typed");
    let file = dir.join("a file.txt");
    std::fs::write(&file, b"x").unwrap();
    let _foot = foot("drop-target", &typed);
    let (ux, uy, display) = middle_of("drop-target").expect("the foot window");

    let found = DropTargetProbe::new().probe(ux, uy, display);
    assert_eq!((found.kind.as_str(), found.label.as_str()), ("app", "Foot"));

    let dropped = NativeFileDrag::new().perform_drop(
        std::slice::from_ref(&file),
        ux,
        uy,
        display,
        &CancelToken::new(),
    );
    assert!(dropped, "foot did not take the drop");
    let path = file.to_string_lossy().into_owned();
    assert!(
        wait_for(Duration::from_secs(5), || std::fs::read_to_string(&typed)
            .is_ok_and(|t| t.contains("a\\ file.txt") || t.contains(&path))),
        "foot did not type the path: {:?}",
        std::fs::read_to_string(&typed)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file manager (Nautilus, GTK 4) showing a folder: the probe names the folder, and the
/// files dropped on it are copied there. Skipped without Nautilus.
#[test]
fn files_dropped_on_a_file_manager_arrive_in_its_folder() {
    if !sway_ready() {
        return;
    }
    if Command::new("nautilus").arg("--version").output().is_err() {
        eprintln!("nautilus is not installed: skipped");
        return;
    }
    let dir = std::env::temp_dir().join(format!("polter-sway-fm-{}", std::process::id()));
    let inbox = dir.join("inbox");
    std::fs::create_dir_all(&inbox).unwrap();
    let file = dir.join("dropped.txt");
    std::fs::write(&file, b"payload").unwrap();
    polter_desktop::sway_ipc::run("workspace file-manager").unwrap();
    let mut nautilus = Command::new("nautilus")
        .arg("--new-window")
        .arg(&inbox)
        .env("GSK_RENDERER", "cairo")
        .spawn()
        .expect("nautilus");
    let window = wait_for(Duration::from_secs(20), || middle_of("inbox").is_some());
    let (ux, uy, display) = middle_of("inbox").unwrap_or_default();
    // Nautilus takes a moment to list the folder before it takes drops.
    std::thread::sleep(Duration::from_secs(1));
    let found = DropTargetProbe::new().probe(ux, uy, display);
    let dropped = window
        && NativeFileDrag::new().perform_drop(
            std::slice::from_ref(&file),
            ux,
            uy,
            display,
            &CancelToken::new(),
        );
    let arrived = wait_for(Duration::from_secs(10), || {
        std::fs::read(inbox.join("dropped.txt")).is_ok_and(|b| b == b"payload")
    });
    let _ = nautilus.kill();
    let _ = nautilus.wait();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(window, "no Nautilus window");
    eprintln!("probe on Nautilus: {} {}", found.kind, found.label);
    assert!(dropped, "Nautilus did not take the drop");
    assert!(arrived, "the file did not arrive");
}
