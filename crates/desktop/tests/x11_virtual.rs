//! Virtual displays on a private Xvfb: started with a large screen and set to 1280x720, it is
//! widened for each virtual display, which then shows in the output list beside the original
//! part, takes the pointer, is resized, and is removed again without a trace. Skipped when
//! Xvfb is not installed.
//!
//! One test only: it points `DISPLAY` at its own server for the whole process.

#![cfg(target_os = "linux")]

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use polter_desktop::{Desktop, Output, VirtualSlot};
use x11rb::connection::Connection;
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::xproto::ConnectionExt as _;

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
    while x11rb::connect(None).is_err() {
        assert!(Instant::now() < deadline, "Xvfb answers");
        std::thread::sleep(Duration::from_millis(50));
    }
    // A desktop of 1280x720 on a screen that may grow to 4096x2160.
    let (conn, n) = x11rb::connect(None).unwrap();
    let root = conn.setup().roots[n].root;
    let res = conn
        .randr_get_screen_resources_current(root)
        .unwrap()
        .reply()
        .unwrap();
    let (output, crtc) = (res.outputs[0], res.crtcs[0]);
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
    conn.randr_add_output_mode(output, mode)
        .unwrap()
        .check()
        .unwrap();
    let set = conn
        .randr_set_crtc_config(
            crtc,
            x11rb::CURRENT_TIME,
            res.config_timestamp,
            0,
            0,
            mode,
            randr::Rotation::ROTATE0,
            &[output],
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

fn outputs() -> Vec<Output> {
    polter_desktop::outputs_of(&Desktop::X11).expect("outputs")
}

fn geometry(o: &Output) -> (i32, i32, u32, u32) {
    (o.x, o.y, o.width, o.height)
}

fn root_size() -> (u16, u16) {
    let (conn, n) = x11rb::connect(None).unwrap();
    let s = &conn.setup().roots[n];
    let g = conn.get_geometry(s.root).unwrap().reply().unwrap();
    (g.width, g.height)
}

/// Where the pointer lands when warped to `(x, y)` of the root window.
fn pointer_after_warp(x: i16, y: i16) -> (i16, i16) {
    let (conn, n) = x11rb::connect(None).unwrap();
    let root = conn.setup().roots[n].root;
    conn.warp_pointer(x11rb::NONE, root, 0, 0, 0, 0, x, y)
        .unwrap();
    conn.flush().unwrap();
    let p = conn.query_pointer(root).unwrap().reply().unwrap();
    (p.root_x, p.root_y)
}

fn monitor_names() -> Vec<String> {
    let (conn, n) = x11rb::connect(None).unwrap();
    let root = conn.setup().roots[n].root;
    conn.randr_get_monitors(root, false)
        .unwrap()
        .reply()
        .unwrap()
        .monitors
        .iter()
        .map(|m| {
            let r = conn.get_atom_name(m.name).unwrap().reply().unwrap();
            String::from_utf8_lossy(&r.name).into_owned()
        })
        .collect()
}

#[test]
fn virtual_displays_widen_xvfb() {
    if !installed("Xvfb") {
        eprintln!("skipped: Xvfb is not installed");
        return;
    }
    let _server = start();
    let x11 = Desktop::X11;
    assert_eq!(polter_desktop::detect(), x11);
    let before = outputs();
    assert_eq!(before.len(), 1);
    let main = before[0].clone();
    assert_eq!(geometry(&main), (0, 0, 1280, 720));
    assert!(polter_desktop::virtual_offered(&x11));
    assert_eq!(
        polter_desktop::virtual_output(&x11, VirtualSlot::Display),
        None
    );

    // A phone-sized display right of the screen.
    let id = polter_desktop::add_virtual(&x11, VirtualSlot::Display, 412, 915, true)
        .expect("virtual display");
    assert_eq!(
        polter_desktop::virtual_output(&x11, VirtualSlot::Display),
        Some(id)
    );
    let list = outputs();
    assert_eq!(list.len(), 2, "{list:?}");
    assert_eq!(list[0].id, main.id);
    assert_eq!(geometry(&list[0]), (0, 0, 1280, 720));
    assert!(list[0].primary);
    let shown = list.iter().find(|o| o.id == id).expect("listed");
    assert_eq!(shown.name, "Polter Display");
    assert_eq!(geometry(shown), (1280, 0, 412, 915));
    assert_eq!((shown.pixel_width, shown.pixel_height), (412, 915));
    assert!(!shown.primary);
    assert_eq!(root_size(), (1692, 915));
    assert_eq!(pointer_after_warp(1500, 800), (1500, 800));
    // The original part keeps its size and cannot switch modes while widened.
    let modes = polter_desktop::mode_list(&x11, main.id).expect("modes");
    assert!(!modes.can_switch);
    assert_eq!((modes.modes[0].width, modes.modes[0].height), (1280, 720));

    // Resized, then a second display beside it.
    assert_eq!(
        polter_desktop::add_virtual(&x11, VirtualSlot::Display, 800, 600, false),
        Ok(id)
    );
    let room = polter_desktop::add_virtual(&x11, VirtualSlot::Room, 500, 1000, false)
        .expect("room display");
    let list = outputs();
    assert_eq!(list.len(), 3, "{list:?}");
    let at = |id: u32| geometry(list.iter().find(|o| o.id == id).unwrap());
    assert_eq!(at(id), (1280, 0, 800, 600));
    assert_eq!(at(room), (2080, 0, 500, 1000));
    assert_eq!(root_size(), (2580, 1000));
    assert_eq!(pointer_after_warp(2500, 900), (2500, 900));

    // Too large for the screen: refused, nothing changes.
    assert!(polter_desktop::add_virtual(&x11, VirtualSlot::Room, 4000, 1000, false).is_err());
    assert_eq!(outputs().len(), 3);

    // The first goes, the room moves up beside the screen.
    polter_desktop::remove_virtual(&x11, VirtualSlot::Display).expect("removed");
    assert_eq!(
        polter_desktop::virtual_output(&x11, VirtualSlot::Display),
        None
    );
    let list = outputs();
    assert_eq!(list.len(), 2, "{list:?}");
    assert_eq!(
        geometry(list.iter().find(|o| o.id == room).unwrap()),
        (1280, 0, 500, 1000)
    );

    // A later run finds what is left and removes it: the screen is as it was.
    assert_eq!(
        polter_desktop::virtual_output(&x11, VirtualSlot::Room),
        Some(room)
    );
    polter_desktop::remove_virtual(&x11, VirtualSlot::Room).expect("removed");
    assert_eq!(outputs(), before);
    assert_eq!(root_size(), (1280, 720));
    assert_eq!(pointer_after_warp(1500, 300).0, 1279);
    assert!(
        !monitor_names().iter().any(|n| n.starts_with("Polter")),
        "{:?}",
        monitor_names()
    );
    assert!(polter_desktop::mode_list(&x11, main.id).unwrap().can_switch);
    // Removing what is not there is fine.
    polter_desktop::remove_virtual(&x11, VirtualSlot::Display).expect("nothing to remove");
}
