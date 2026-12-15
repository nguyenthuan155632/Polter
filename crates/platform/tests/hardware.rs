//! Checks against the real displays of this Mac. None of them changes a display mode.

use std::time::{Duration, Instant};

use objc2_core_graphics::{CGDisplayBounds, CGDisplayCopyDisplayMode, CGMainDisplayID};
use polter_brand::APP_NAME;
use polter_platform::{online_displays, PlatformDisplayMode, VirtualMonitor};

#[test]
fn online_displays_include_one_with_a_size() {
    let ids = online_displays();
    assert!(!ids.is_empty(), "no online display (headless session?)");
    let sized = ids.iter().any(|&id| {
        let b = CGDisplayBounds(id);
        b.size.width > 0.0 && b.size.height > 0.0
    });
    assert!(sized, "no online display has a non-zero size");
    assert!(ids.contains(&CGMainDisplayID()));
}

#[test]
fn main_display_lists_its_modes_and_current_mode_first() {
    let main = CGMainDisplayID();
    let modes = PlatformDisplayMode::available(main);
    assert!(!modes.is_empty());
    let current = CGDisplayCopyDisplayMode(main).expect("main display has a mode");
    let snapshot = PlatformDisplayMode::from_cg(&current);
    assert!(snapshot.width > 0 && snapshot.pixel_width >= snapshot.width);
    assert!(modes
        .iter()
        .any(|m| PlatformDisplayMode::from_cg(m).id == snapshot.id));

    let compatible = PlatformDisplayMode::compatible_modes_on_display(main, &current);
    let swap = PlatformDisplayMode::swaps_axes(main, &current);
    let scale = snapshot.pixel_width / snapshot.width;
    if snapshot.pixel_width == snapshot.width * scale && (scale == 1 || scale == 2) {
        let (w, h) = if swap {
            (snapshot.height, snapshot.width)
        } else {
            (snapshot.width, snapshot.height)
        };
        assert_eq!(compatible.first(), Some(&[w, h, scale]));
    }
    for entry in &compatible {
        assert!(entry[2] == 1 || entry[2] == 2);
    }

    // Matching the current size and density picks the current mode without changing it.
    let hi_dpi = snapshot.pixel_width == snapshot.width * 2;
    let (w, h) = if swap {
        (snapshot.height, snapshot.width)
    } else {
        (snapshot.width, snapshot.height)
    };
    if hi_dpi || snapshot.pixel_width == snapshot.width {
        let target = PlatformDisplayMode::matching_on_display(main, &current, w, h, hi_dpi)
            .expect("current mode matches itself");
        assert_eq!(PlatformDisplayMode::from_cg(&target).id, snapshot.id);
    }
}

fn wait_until(timeout: Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if check() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    check()
}

/// Only the online list is checked here: CoreGraphics refreshes its cached mode lists from the
/// main run loop, which libtest does not run (see `tests/main_thread.rs` for the full flow).
#[test]
#[ignore = "creates a real virtual display"]
fn virtual_display_appears_and_is_removed() {
    let before = online_displays();
    let monitor = VirtualMonitor::new(&format!("{APP_NAME} Test Display"))
        .expect("virtual display classes are available");
    let id = monitor.display_id();
    assert_ne!(id, 0);
    assert_eq!(monitor.configure(1920, 1080, false), Ok(true));
    assert!(
        wait_until(Duration::from_secs(5), || online_displays().contains(&id)),
        "virtual display {id} never appeared; displays before: {before:?}"
    );
    drop(monitor);
    assert!(
        wait_until(Duration::from_secs(5), || !online_displays().contains(&id)),
        "virtual display {id} is still online after release"
    );
}
