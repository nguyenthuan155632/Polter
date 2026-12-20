//! Paste at a point and Caps Lock on a live X server (Xvfb in the development container). A
//! plain window stands in for the application: it records the click and the paste shortcut.
//! Skipped without an X display. Paste at a point on Sway, into a foot terminal, runs inside a
//! Sway session with foot and wl-copy, and is skipped elsewhere.
#![cfg(target_os = "linux")]

use std::time::{Duration, Instant};

use polter_input::{InputEvent, JsonInputMessage, PackedInput, PlatformInputSession};
use x11rb::connection::Connection;
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    ConnectionExt as _, CreateWindowAux, EventMask, KeyButMask, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

const LEFT: i16 = 100;
const TOP: i16 = 80;
const WIDTH: u16 = 300;
const HEIGHT: u16 = 200;

fn x_display() -> Option<(RustConnection, usize)> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return None;
    }
    std::env::var_os("DISPLAY")?;
    x11rb::connect(None).ok()
}

/// Presses and releases seen by the window: buttons as `(x, y)`, keys as `(keycode, state)`.
#[derive(Default, Debug)]
struct Seen {
    clicks: Vec<(i16, i16)>,
    keys: Vec<(u8, KeyButMask)>,
}

fn collect(conn: &RustConnection, want_keys: usize) -> Seen {
    let mut seen = Seen::default();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && seen.keys.len() < want_keys {
        match conn.poll_for_event().unwrap() {
            Some(Event::ButtonPress(e)) => seen.clicks.push((e.event_x, e.event_y)),
            Some(Event::KeyPress(e)) => seen.keys.push((e.detail, e.state)),
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    seen
}

#[test]
fn a_paste_clicks_the_window_and_sends_the_shortcut() {
    let Some((conn, screen)) = x_display() else {
        eprintln!("no X display: skipped");
        return;
    };
    let root = &conn.setup().roots[screen];
    let (screen_w, screen_h) = (root.width_in_pixels, root.height_in_pixels);
    let window = conn.generate_id().unwrap();
    let mask = EventMask::BUTTON_PRESS | EventMask::KEY_PRESS;
    conn.create_window(
        0,
        window,
        root.root,
        LEFT,
        TOP,
        WIDTH,
        HEIGHT,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new().event_mask(mask).override_redirect(1),
    )
    .unwrap();
    conn.map_window(window).unwrap();
    conn.flush().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    // Without a window manager to give it the keyboard on the click.
    conn.set_input_focus(
        x11rb::protocol::xproto::InputFocus::PARENT,
        window,
        x11rb::CURRENT_TIME,
    )
    .unwrap();
    conn.get_input_focus().unwrap().reply().unwrap();

    // The middle of the window, as a fraction of the screen.
    let (cx, cy) = (LEFT + WIDTH as i16 / 2, TOP + HEIGHT as i16 / 2);
    let ux = f64::from(cx) / f64::from(screen_w - 1);
    let uy = f64::from(cy) / f64::from(screen_h - 1);
    let mut session = PlatformInputSession::new(0);
    assert!(
        session.click_and_paste(ux, uy, false),
        "{:?}",
        session.problem()
    );
    let plain = collect(&conn, 2);
    assert!(session.click_and_paste(ux, uy, true));
    let terminal = collect(&conn, 3);

    let v = 47 + 8;
    assert_eq!(plain.clicks, vec![(WIDTH as i16 / 2, HEIGHT as i16 / 2)]);
    let (key, state) = *plain.keys.last().unwrap();
    assert_eq!(key, v, "{plain:?}");
    assert!(state.contains(KeyButMask::CONTROL) && !state.contains(KeyButMask::SHIFT));
    assert_eq!(terminal.clicks.len(), 1);
    let (key, state) = *terminal.keys.last().unwrap();
    assert_eq!(key, v, "{terminal:?}");
    assert!(state.contains(KeyButMask::CONTROL) && state.contains(KeyButMask::SHIFT));
    conn.destroy_window(window).unwrap();
    conn.flush().unwrap();
}

fn caps_locked(conn: &RustConnection) -> bool {
    let state = conn
        .xkb_get_state(xkb::ID::USE_CORE_KBD.into())
        .unwrap()
        .reply()
        .unwrap();
    u16::from(state.locked_mods) & 2 != 0
}

fn key(down: bool, code: &str, modifiers: u8) -> InputEvent {
    InputEvent::Binary(PackedInput::Key {
        down,
        modifiers,
        auto_repeat: false,
        code: code.into(),
    })
}

#[test]
fn caps_lock_follows_the_viewer() {
    let Some((conn, _)) = x_display() else {
        eprintln!("no X display: skipped");
        return;
    };
    conn.xkb_use_extension(1, 0).unwrap().reply().unwrap();
    let was = caps_locked(&conn);
    let mut session = PlatformInputSession::new(0);
    // F13 types nothing into whatever has the keyboard.
    session.handle_event(key(true, "F13", if was { 0 } else { 16 }));
    session.handle_event(key(false, "F13", 0));
    assert!(session.problem().is_none(), "{:?}", session.problem());
    assert_eq!(caps_locked(&conn), !was);
    session.handle_event(key(true, "F13", if was { 16 } else { 0 }));
    session.handle_event(key(false, "F13", 0));
    assert_eq!(caps_locked(&conn), was);
}

fn smooth_wheel(dy: f32) -> InputEvent {
    InputEvent::Binary(PackedInput::Wheel {
        modifiers: 0,
        pixel_units: true,
        has_position: true,
        x: 0x8000,
        y: 0x8000,
        dx: 0.0,
        dy,
    })
}

/// Smooth scrolls end (after a quiet moment, and before other input) without upsetting a wlroots
/// compositor (sway in the development container). Skipped elsewhere.
#[test]
fn wlroots_takes_the_end_of_a_smooth_scroll() {
    if std::env::var_os("SWAYSOCK").is_none() || std::env::var_os("WAYLAND_DISPLAY").is_none() {
        eprintln!("no wlroots compositor: skipped");
        return;
    }
    let mut session = PlatformInputSession::new(0);
    session.handle_event(smooth_wheel(12.0));
    session.handle_event(smooth_wheel(-30.0));
    // The quiet moment passes: the injector ends the scroll by itself.
    std::thread::sleep(Duration::from_millis(400));
    session.handle_event(smooth_wheel(8.0));
    // Other input ends it at once.
    session.handle_event(key(true, "F13", 0));
    session.handle_event(key(false, "F13", 0));
    session.handle_event(smooth_wheel(8.0));
    std::thread::sleep(Duration::from_millis(400));
    session.handle_event(key(true, "F13", 16));
    session.handle_event(key(false, "F13", 0));
    // A protocol error would have closed the connection by now.
    std::thread::sleep(Duration::from_millis(300));
    session.handle_event(smooth_wheel(1.0));
    session.handle_event(key(true, "F13", 0));
    session.handle_event(key(false, "F13", 0));
    assert!(session.problem().is_none(), "{:?}", session.problem());
}

fn text(text: &str) -> InputEvent {
    InputEvent::Json(JsonInputMessage::Text { text: text.into() })
}

/// Text typed through the virtual keyboard on Sway reaches an X client under Xwayland, from the
/// first message of a new keyboard on: Xwayland compiles each keymap the keyboard uploads with
/// xkbcomp, which keeps the old keymap when it rejects the new one. A second session, opened
/// while the first one's keyboard is the seat's, types as well. Skipped outside Sway or without
/// Xwayland and xterm.
#[test]
fn sway_text_reaches_an_x_client_at_once() {
    use std::process::Command;
    if std::env::var_os("SWAYSOCK").is_none()
        || std::env::var_os("WAYLAND_DISPLAY").is_none()
        || std::env::var_os("DISPLAY").is_none()
    {
        eprintln!("not in a Sway session with Xwayland: skipped");
        return;
    }
    let have_xterm = Command::new("xterm")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !have_xterm || x11rb::connect(None).is_err() {
        eprintln!("xterm or Xwayland is missing: skipped");
        return;
    }
    let dir = std::env::temp_dir().join(format!("polter-sway-xterm-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let typed = dir.join("typed");
    let ready = dir.join("ready");
    polter_desktop::sway_ipc::run("workspace xterm-target").unwrap();
    let mut xterm = Command::new("xterm")
        .env("LANG", "C.UTF-8")
        .args(["-T", "xterm-target", "-u8", "-e", "sh", "-c"])
        .arg(format!(
            "stty raw -echo; touch {}; exec cat > {}",
            ready.display(),
            typed.display()
        ))
        .spawn()
        .expect("xterm");
    let wait = |done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        done()
    };
    assert!(wait(&|| ready.exists()), "xterm did not start");
    std::thread::sleep(Duration::from_millis(300));
    // More characters than fit below keycode 100, so some lent keycodes get long names.
    let first = "Tiếng Việt đẹp quá 😀 ";
    let second = "xin chào, thế giới";
    let mut a = PlatformInputSession::new(0);
    a.handle_event(text(first));
    let mut b = PlatformInputSession::new(0);
    b.handle_event(text(second));
    assert!(a.problem().is_none(), "{:?}", a.problem());
    assert!(b.problem().is_none(), "{:?}", b.problem());
    let want = format!("{first}{second}");
    let arrived = wait(&|| std::fs::read_to_string(&typed).is_ok_and(|t| t == want));
    let got = std::fs::read(&typed).unwrap_or_default();
    drop((a, b));
    let _ = xterm.kill();
    let _ = xterm.wait();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        arrived,
        "xterm got {:?}, not {want:?}",
        String::from_utf8_lossy(&got)
    );
}

/// On Sway the click and Control+Shift+V go through the virtual pointer and keyboard and
/// paste the clipboard into the foot terminal under the point. Skipped outside Sway or
/// without foot and wl-copy.
#[test]
fn sway_paste_lands_in_the_terminal_under_the_point() {
    use std::process::Command;
    if std::env::var_os("SWAYSOCK").is_none() || std::env::var_os("WAYLAND_DISPLAY").is_none() {
        eprintln!("not in a Sway session: skipped");
        return;
    }
    let have = |p: &str| {
        Command::new("which")
            .arg(p)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if !have("foot") || !have("wl-copy") {
        eprintln!("foot or wl-copy is missing: skipped");
        return;
    }
    let dir = std::env::temp_dir().join(format!("polter-sway-paste-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let typed = dir.join("typed");
    let ready = dir.join("ready");
    polter_desktop::sway_ipc::run("workspace paste-target").unwrap();
    let mut foot = Command::new("foot")
        .args(["--title", "paste-target", "sh", "-c"])
        .arg(format!(
            "stty -echo -icanon; touch {}; cat > {}",
            ready.display(),
            typed.display()
        ))
        .spawn()
        .expect("foot");
    let wait = |done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        done()
    };
    assert!(wait(&|| ready.exists()), "foot did not start");
    // wl-copy stays behind to serve the clipboard; its output must not hold the test's.
    let status = Command::new("wl-copy")
        .arg("pasted on sway")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let layout = polter_desktop::sway_ipc::layout().unwrap();
    let view = layout
        .views
        .iter()
        .find(|v| v.title == "paste-target" && v.visible)
        .expect("the foot window");
    let screen = layout
        .screens
        .iter()
        .find(|s| s.name == view.output)
        .unwrap();
    let unit = |v: f64, start: f64, size: f64| (v - start) / (size - 1.0);
    let ux = unit(
        view.frame.x + view.frame.width / 2.0,
        screen.bounds.x,
        screen.bounds.width,
    );
    let uy = unit(
        view.frame.y + view.frame.height / 2.0,
        screen.bounds.y,
        screen.bounds.height,
    );
    let mut session = PlatformInputSession::new(polter_desktop::output_id(&screen.name));
    assert!(session.click_and_paste(ux, uy, true));
    let pasted =
        wait(&|| std::fs::read_to_string(&typed).is_ok_and(|t| t.contains("pasted on sway")));
    let _ = foot.kill();
    let _ = foot.wait();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(pasted, "the paste did not reach foot");
}
