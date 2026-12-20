//! The display service with virtual displays on a private Xvfb (started with a large screen and
//! set to 1280x720): the user's display is added, listed as `virtual`, resized, matched, saved
//! and removed; the room display is made, kept out of the list and removed; a new service takes
//! over a display an earlier one left behind. Skipped when Xvfb is not installed.
//!
//! One test only: it points `DISPLAY` at its own server for the whole process.

#![cfg(target_os = "linux")]

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use polter_platform::{MemorySettingsStore, ScreenSet, VirtualSize, VIRTUAL_DISPLAY_KEY};
use x11rb::connection::Connection;
use x11rb::protocol::randr::{self, ConnectionExt as _};

fn installed(program: &str) -> bool {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .any(|dir| dir.join(program).is_file())
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start() -> Server {
    let display = format!(":{}", 40 + std::process::id() % 50);
    let child = Command::new("Xvfb")
        .args([
            display.as_str(),
            "-screen",
            "0",
            "4096x2160x24",
            "-nolisten",
            "tcp",
            "-noreset",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("Xvfb starts");
    let server = Server(child);
    std::env::set_var("DISPLAY", &display);
    let deadline = Instant::now() + Duration::from_secs(10);
    let (conn, n) = loop {
        if let Ok(c) = x11rb::connect(None) {
            break c;
        }
        assert!(Instant::now() < deadline, "Xvfb answers");
        std::thread::sleep(Duration::from_millis(50));
    };
    let root = conn.setup().roots[n].root;
    let res = conn
        .randr_get_screen_resources_current(root)
        .unwrap()
        .reply()
        .unwrap();
    let mode = randr::ModeInfo {
        id: 0,
        width: 1280,
        height: 720,
        dot_clock: 74_250_000,
        hsync_start: 1390,
        hsync_end: 1430,
        htotal: 1650,
        hskew: 0,
        vsync_start: 725,
        vsync_end: 730,
        vtotal: 750,
        name_len: 8,
        mode_flags: randr::ModeFlag::default(),
    };
    let mode = conn
        .randr_create_mode(root, mode, b"1280x720")
        .unwrap()
        .reply()
        .unwrap()
        .mode;
    conn.randr_add_output_mode(res.outputs[0], mode)
        .unwrap()
        .check()
        .unwrap();
    let set = conn
        .randr_set_crtc_config(
            res.crtcs[0],
            x11rb::CURRENT_TIME,
            res.config_timestamp,
            0,
            0,
            mode,
            randr::Rotation::ROTATE0,
            &[res.outputs[0]],
        )
        .unwrap()
        .reply()
        .unwrap();
    assert_eq!(set.status, randr::SetConfig::SUCCESS);
    conn.randr_set_screen_size(root, 1280, 720, 338, 190)
        .unwrap()
        .check()
        .unwrap();
    server
}

#[test]
fn virtual_displays_on_xvfb() {
    if !installed("Xvfb") {
        eprintln!("skipped: Xvfb is not installed");
        return;
    }
    let _server = start();
    let mut set = ScreenSet::new(MemorySettingsStore::default());
    assert_eq!(set.list().len(), 1);
    assert_eq!(set.resolve(VIRTUAL_DISPLAY_KEY), None);

    set.ensure_virtual(412, 915, true).expect("virtual display");
    let id = set.resolve(VIRTUAL_DISPLAY_KEY).expect("resolves");
    assert_eq!(set.virtual_screen_id(), Some(id));
    let rows = set.list();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let row = rows.iter().find(|r| r.synthetic).expect("virtual row");
    assert_eq!(row.id, VIRTUAL_DISPLAY_KEY);
    assert_eq!(row.name, "Polter Display");
    assert_eq!((row.width, row.height), (412, 915));
    assert_eq!(row.modes, None);
    assert!(!row.primary);
    assert_eq!(
        set.settings().virtual_size,
        Some(VirtualSize {
            width: 412,
            height: 915,
            retina: true
        })
    );
    // The physical display keeps its row and modes.
    let main = rows.iter().find(|r| !r.synthetic).unwrap();
    assert_eq!((main.width, main.height), (1280, 720));

    // "Match screen" on the virtual display resizes it.
    set.match_mode(id, 600, 800, false).expect("resized");
    assert_eq!(
        set.row(id, None).map(|r| (r.width, r.height)),
        Some((600, 800))
    );
    assert!(set.ensure_virtual(0, 10, false).is_err());

    // The room display is made and grown, but not listed.
    let room = set.ensure_room(500, false).expect("room");
    assert_eq!(set.ensure_room(400, false), Ok(room));
    assert_eq!(set.ensure_room(700, false), Ok(room));
    assert_eq!(set.list().len(), 2);
    let outputs = polter_desktop::outputs().unwrap();
    let shown = outputs.iter().find(|o| o.id == room).expect("room output");
    assert_eq!((shown.width, shown.height), (700, 700));
    set.drop_room();
    assert_eq!(set.room_screen_id(), None);
    assert_eq!(polter_desktop::outputs().unwrap().len(), 2);

    // A new service takes the display over, the room of the old one goes.
    set.ensure_room(300, false).expect("room");
    std::mem::forget(set);
    let mut set = ScreenSet::new(MemorySettingsStore::default());
    assert_eq!(set.virtual_screen_id(), Some(id));
    assert_eq!(polter_desktop::outputs().unwrap().len(), 2);

    set.drop_virtual().expect("removed");
    assert_eq!(set.virtual_screen_id(), None);
    assert_eq!(set.settings().virtual_size, None);
    let rows = set.list();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(!rows[0].synthetic);
    assert_eq!(polter_desktop::outputs().unwrap().len(), 1);

    // A saved display comes back with the settings.
    let store = MemorySettingsStore {
        saved: Some(polter_platform::DisplaySettings {
            virtual_size: Some(VirtualSize {
                width: 640,
                height: 480,
                retina: false,
            }),
            ..Default::default()
        }),
    };
    let mut set = ScreenSet::new(store);
    set.revive_virtual().expect("revived");
    let id = set.resolve(VIRTUAL_DISPLAY_KEY).expect("revived display");
    assert_eq!(
        set.row(id, None).map(|r| (r.width, r.height)),
        Some((640, 480))
    );
    drop(set);
    assert_eq!(polter_desktop::outputs().unwrap().len(), 1);
}
