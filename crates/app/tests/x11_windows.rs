//! Window sharing through the host on a private X server: Xvfb with openbox, xterms and two
//! windows without an owning process. The host lists the windows, serves stills, shares one
//! window to a stand-in media transport (fitted, captured at its size), aims a session's input
//! at it, puts it back, and follows it when it closes. Skipped when Xvfb, openbox, xterm or
//! xdotool is not installed.
//!
//! One test only: it points `DISPLAY` at its own server for the whole process.

#![cfg(target_os = "linux")]

mod common;

use std::collections::HashMap;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{body_json, host_fixture_on, host_request, HostFixture};
use polter_app::main_thread::Displays;
use polter_json::Object;
use polter_media::{
    Callback, CaptureLimits, DataCallback, LabelCallback, MediaError, MediaTransportAnswerResult,
    MediaTransportBackend, MediaTransportBackendKind, MediaTransportOfferOptions,
    MediaTransportSession, MediaTransportSessionSnapshot, PixelBuffer, StatsMap,
};
use polter_platform::{DisplayRow, SystemError};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, CreateWindowAux, PropMode, Window, WindowClass,
};
use x11rb::wrapper::ConnectionExt as _;

const WAIT: Duration = Duration::from_secs(10);

fn wait_for(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn installed(program: &str) -> bool {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .any(|dir| dir.join(program).is_file())
}

/// Programs started for the test, stopped on drop (the X server last).
#[derive(Default)]
struct Children(Vec<Child>);

impl Children {
    fn spawn(&mut self, program: &str, args: &[&str]) -> u32 {
        let child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the program starts");
        let pid = child.id();
        self.0.push(child);
        pid
    }

    fn kill(&mut self, pid: u32) {
        if let Some(child) = self.0.iter_mut().find(|c| c.id() == pid) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Children {
    fn drop(&mut self) {
        for child in self.0.iter_mut().rev() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Starts Xvfb on a free display; its name.
fn start_server(children: &mut Children) -> Option<String> {
    let base = 4000 + std::process::id() % 1000 * 8;
    let number = (base..base + 8).find(|n| {
        !Path::new(&format!("/tmp/.X{n}-lock")).exists()
            && !Path::new(&format!("/tmp/.X11-unix/X{n}")).exists()
    })?;
    let name = format!(":{number}");
    children.spawn(
        "Xvfb",
        &[
            &name,
            "-screen",
            "0",
            "1280x800x24",
            "-nolisten",
            "tcp",
            "-noreset",
        ],
    );
    wait_for(WAIT, || x11rb::connect(Some(&name)).is_ok()).then_some(name)
}

/// The X server's outputs as the host's displays, by their ids.
struct X11Displays;

impl X11Displays {
    fn outputs() -> Vec<polter_desktop::Output> {
        polter_desktop::outputs().unwrap_or_default()
    }
}

impl Displays for X11Displays {
    fn list(&self) -> Vec<DisplayRow> {
        Self::outputs()
            .into_iter()
            .map(|o| DisplayRow {
                id: o.id.to_string(),
                name: o.name.clone(),
                width: i64::from(o.width),
                height: i64::from(o.height),
                native_width: i64::from(o.pixel_width),
                native_height: i64::from(o.pixel_height),
                hz: 60.0,
                primary: o.primary,
                synthetic: false,
                restorable: false,
                modes: None,
            })
            .collect()
    }
    fn resolve(&self, id: &str) -> Option<u32> {
        let outputs = Self::outputs();
        match id {
            "main" => outputs.first().map(|o| o.id),
            _ => outputs.iter().map(|o| o.id).find(|o| o.to_string() == id),
        }
    }
    fn row(&self, id: u32) -> Option<DisplayRow> {
        self.list().into_iter().find(|r| r.id == id.to_string())
    }
    fn ensure_virtual(&mut self, _w: i64, _h: i64, _retina: bool) -> Result<(), SystemError> {
        Err(SystemError::new("No virtual displays here.", 400))
    }
    fn match_mode(&mut self, _id: u32, _w: i64, _h: i64, _r: bool) -> Result<(), SystemError> {
        Ok(())
    }
    fn revert_mode(&mut self, _id: u32) -> Result<(), SystemError> {
        Ok(())
    }
    fn drop_virtual(&mut self) -> Result<(), SystemError> {
        Ok(())
    }
    fn revive_virtual(&mut self) -> Result<(), SystemError> {
        Ok(())
    }
    fn revert_physical(&mut self) {}
}

/// A media session that answers any offer, records the size of every picture and lets the test
/// play the viewer's data channel.
#[derive(Default)]
struct Recorder {
    sizes: Mutex<Vec<(usize, usize)>>,
    data: Mutex<Option<DataCallback>>,
}

impl Recorder {
    fn count(&self) -> usize {
        self.sizes.lock().unwrap().len()
    }

    /// Waits for a picture of `size` pushed after the first `after`.
    fn wait(&self, after: usize, size: (usize, usize)) -> bool {
        wait_for(WAIT, || {
            self.sizes
                .lock()
                .unwrap()
                .iter()
                .skip(after)
                .any(|s| *s == size)
        })
    }

    fn send(&self, message: &str) {
        let callback = self.data.lock().unwrap().clone().expect("a data channel");
        callback(message.as_bytes());
    }
}

impl MediaTransportSession for Recorder {
    fn has_audio(&self) -> bool {
        false
    }
    fn set_on_connected(&self, _callback: Option<Callback>) {}
    fn set_on_disconnected(&self, _callback: Option<Callback>) {}
    fn set_on_data_channel_open(&self, _callback: Option<LabelCallback>) {}
    fn set_on_data_channel_message(&self, callback: Option<DataCallback>) {
        *self.data.lock().unwrap() = callback;
    }
    fn set_on_frame_dropped(&self, _callback: Option<Callback>) {}
    fn set_on_keyframe_request(&self, _callback: Option<Callback>) {}
    fn negotiate_offer(
        &self,
        _options: &MediaTransportOfferOptions,
        on_negotiated: &mut dyn FnMut(CaptureLimits) -> Result<(), MediaError>,
    ) -> Result<MediaTransportAnswerResult, MediaError> {
        let (_, limits) = polter_media::resolve_h264_profile_and_limits("640032");
        on_negotiated(limits)?;
        Ok(MediaTransportAnswerResult {
            sdp: "v=0\r\n".into(),
            capture_limits: limits,
        })
    }
    fn renegotiate_audio(&self, _offer_sdp: &str) -> Result<Option<String>, MediaError> {
        Ok(None)
    }
    fn update_stream(&self, _max: Option<i64>, _update: bool, _fps: Option<i64>) -> bool {
        true
    }
    fn send_data_channel_text(&self, _text: &str) -> bool {
        true
    }
    fn snapshot(&self) -> MediaTransportSessionSnapshot {
        MediaTransportSessionSnapshot {
            connection_state: "connected".into(),
            ice_state: "connected".into(),
            encoder: None,
            width: None,
            height: None,
            frames_encoded: None,
            fps: None,
        }
    }
    fn stats(&self, _include_extended: bool) -> StatsMap {
        StatsMap::new()
    }
    fn close(&self) {}
    fn push_video_frame(&self, pixel_buffer: &PixelBuffer, _timestamp_ns: i64, _key: bool) {
        self.sizes
            .lock()
            .unwrap()
            .push((pixel_buffer.width(), pixel_buffer.height()));
    }
    fn push_audio_pcm(&self, _interleaved_i16: &[i16], _host_time: u64) {}
}

/// Makes [`Recorder`] sessions and keeps them for the test.
#[derive(Default)]
struct Recorders(Mutex<Vec<Arc<Recorder>>>);

impl Recorders {
    fn last(&self) -> Arc<Recorder> {
        self.0.lock().unwrap().last().cloned().expect("a session")
    }
}

impl MediaTransportBackend for Recorders {
    fn kind(&self) -> MediaTransportBackendKind {
        MediaTransportBackendKind::Rtc
    }
    fn supported_codecs(&self) -> Vec<String> {
        vec!["H264".into()]
    }
    fn make_session(&self) -> Result<Arc<dyn MediaTransportSession>, MediaError> {
        let session = Arc::new(Recorder::default());
        self.0.lock().unwrap().push(session.clone());
        Ok(session)
    }
}

/// The X server as the test sees it, apart from the host.
struct Probe {
    conn: x11rb::rust_connection::RustConnection,
    root: Window,
}

impl Probe {
    fn shadow_atom(&self) -> u32 {
        self.conn
            .intern_atom(false, b"_GTK_FRAME_EXTENTS")
            .unwrap()
            .reply()
            .unwrap()
            .atom
    }

    /// Gives `window` a client-side shadow, as GTK draws around a window that decorates
    /// itself: left, right, top and bottom.
    fn set_shadow(&self, window: Window, extents: [u32; 4]) {
        self.conn
            .change_property32(
                PropMode::REPLACE,
                window,
                self.shadow_atom(),
                AtomEnum::CARDINAL,
                &extents,
            )
            .unwrap();
        self.conn.flush().unwrap();
    }

    /// The part of `window` a person sees, in root pixels: its client area less any shadow.
    fn frame(&self, window: Window) -> Option<(i32, i32, u32, u32)> {
        let geometry = self.conn.get_geometry(window).ok()?.reply().ok()?;
        let origin = self
            .conn
            .translate_coordinates(window, self.root, 0, 0)
            .ok()?
            .reply()
            .ok()?;
        let shadow = self
            .conn
            .get_property(false, window, self.shadow_atom(), AtomEnum::CARDINAL, 0, 4)
            .ok()?
            .reply()
            .ok()?;
        let [left, right, top, bottom] = match shadow.value32().map(Iterator::collect::<Vec<_>>) {
            Some(v) if v.len() == 4 => [v[0], v[1], v[2], v[3]],
            _ => [0; 4],
        };
        Some((
            i32::from(origin.dst_x) + left as i32,
            i32::from(origin.dst_y) + top as i32,
            u32::from(geometry.width) - left - right,
            u32::from(geometry.height) - top - bottom,
        ))
    }

    fn pointer(&self) -> (i32, i32) {
        let reply = self.conn.query_pointer(self.root).unwrap().reply().unwrap();
        (i32::from(reply.root_x), i32::from(reply.root_y))
    }

    fn active(&self) -> Option<Window> {
        let atom = self
            .conn
            .intern_atom(false, b"_NET_ACTIVE_WINDOW")
            .ok()?
            .reply()
            .ok()?
            .atom;
        let reply = self
            .conn
            .get_property(false, self.root, atom, AtomEnum::WINDOW, 0, 1)
            .ok()?
            .reply()
            .ok()?;
        let active = reply.value32()?.next();
        active
    }

    /// A mapped 320x200 window of class `class` without `_NET_WM_PID`, as some X clients
    /// leave it.
    fn anonymous_window(&self, class: &str, x: i16) -> Window {
        let id = self.conn.generate_id().unwrap();
        self.conn
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                id,
                self.root,
                x,
                420,
                320,
                200,
                0,
                WindowClass::INPUT_OUTPUT,
                x11rb::COPY_FROM_PARENT,
                &CreateWindowAux::new().background_pixel(0x30_80c0),
            )
            .unwrap();
        let wm_class = format!("{}\0{class}\0", class.to_lowercase());
        self.conn
            .change_property8(
                PropMode::REPLACE,
                id,
                AtomEnum::WM_CLASS,
                AtomEnum::STRING,
                wm_class.as_bytes(),
            )
            .unwrap();
        self.conn
            .change_property8(
                PropMode::REPLACE,
                id,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                class.as_bytes(),
            )
            .unwrap();
        self.conn.map_window(id).unwrap();
        self.conn.flush().unwrap();
        id
    }
}

fn get(f: &HostFixture, path: &str, query: &[(&str, &str)]) -> polter_http::Response {
    let mut req = host_request("GET", path, "");
    req.query = query
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect::<HashMap<_, _>>();
    f.host.handle(req)
}

fn windows(f: &HostFixture) -> Vec<Object> {
    let listed = body_json(&get(f, "/api/windows", &[]));
    listed
        .get("windows")
        .and_then(|w| w.as_array())
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row.as_object().cloned())
                .collect()
        })
        .unwrap_or_default()
}

fn row_titled(f: &HostFixture, title: &str) -> Option<Object> {
    windows(f)
        .into_iter()
        .find(|row| row.str("title") == Some(title))
}

fn id_of(row: &Object) -> Window {
    row.str("id").unwrap().parse().unwrap()
}

/// Width and height of a baseline JPEG, from its start-of-frame segment.
fn jpeg_size(data: &[u8]) -> Option<(u32, u32)> {
    let sof = data.windows(2).position(|w| w == [0xFF, 0xC0])?;
    let at = |i: usize| u32::from(data[sof + i]) << 8 | u32::from(data[sof + i + 1]);
    Some((at(7), at(5)))
}

/// Offers to share `window` over the direct network; the answer.
fn share(f: &HostFixture, token: &str, display: &str, window: Window) -> (u16, Object) {
    let body = format!(
        r#"{{"sdp":"v=0","displayID":"{display}","fps":30,"audio":false,"windowId":"{window}","windowFit":{{"width":420,"height":560}}}}"#
    );
    let mut req = host_request("POST", "/api/offer", &body);
    req.direct = true;
    req.local = false;
    req.gate_token = Some(token.to_string());
    let response = f.host.handle(req);
    (response.status, body_json(&response))
}

fn pointer(action: &str, x: f64, y: f64, seq: u32) -> String {
    let buttons = if action == "down" { 1 } else { 0 };
    format!(
        r#"{{"type":"pointer","action":"{action}","x":{x},"y":{y},"button":0,"buttons":{buttons},"seq":{seq}}}"#
    )
}

#[test]
fn windows_are_listed_pictured_shared_and_followed_on_x11() {
    if !["Xvfb", "openbox", "xterm", "xdotool"]
        .iter()
        .all(|p| installed(p))
    {
        eprintln!("skipped: Xvfb, openbox, xterm or xdotool is not installed");
        return;
    }
    let mut children = Children::default();
    let Some(display) = start_server(&mut children) else {
        eprintln!("skipped: Xvfb did not start");
        return;
    };
    // The only test in this process, so changing the environment races with nothing.
    std::env::remove_var("WAYLAND_DISPLAY");
    std::env::remove_var("WAYLAND_SOCKET");
    std::env::remove_var("XDG_SESSION_TYPE");
    std::env::set_var("DISPLAY", &display);
    children.spawn("openbox", &[]);
    assert!(
        wait_for(WAIT, || polter_app::window::live().is_some()),
        "openbox is seen as an EWMH window manager"
    );
    let system = polter_app::window::live().unwrap();
    let camera = polter_app::thumbnail::live().expect("stills in an X11 session");
    let recorders = Arc::new(Recorders::default());
    let f = host_fixture_on(
        "x11-windows",
        Some(system),
        Some(camera),
        true,
        |_| Box::new(X11Displays),
        recorders.clone(),
    );
    let (conn, screen) = x11rb::connect(Some(&display)).unwrap();
    let probe = Probe {
        root: conn.setup().roots[screen].root,
        conn,
    };
    let output = X11Displays::outputs()[0].clone();

    let status = body_json(&get(&f, "/api/status", &[]));
    assert_eq!(status.bool("windowSharing"), Some(true));
    assert_eq!(status.bool("windowThumbnails"), Some(true));

    // Listed through the API, front to back, with the display and the app's identity.
    let shared_pid = children.spawn(
        "xterm",
        &[
            "-T",
            "shared",
            "-geometry",
            "80x24+40+60",
            "-e",
            "sleep",
            "600",
        ],
    );
    assert!(wait_for(WAIT, || row_titled(&f, "shared").is_some()));
    // It decorates itself, as a GTK app does: the shadow is never shown, sized or aimed at.
    let window = id_of(&row_titled(&f, "shared").unwrap());
    probe.set_shadow(window, [7, 9, 4, 12]);
    children.spawn(
        "xterm",
        &[
            "-T",
            "other",
            "-geometry",
            "80x24+300+200",
            "-e",
            "sleep",
            "600",
        ],
    );
    assert!(wait_for(WAIT, || row_titled(&f, "other").is_some()));
    let a = probe.anonymous_window("PolterA", 700);
    let b = probe.anonymous_window("PolterB", 900);
    assert!(wait_for(WAIT, || row_titled(&f, "PolterA").is_some()
        && row_titled(&f, "PolterB").is_some()));
    let rows = windows(&f);
    let titles: Vec<&str> = rows.iter().filter_map(|r| r.str("title")).collect();
    let at = |t: &str| titles.iter().position(|x| *x == t).unwrap();
    assert!(at("other") < at("shared"), "front to back: {titles:?}");
    let row = row_titled(&f, "shared").unwrap();
    assert_eq!(row.str("app"), Some("XTerm"));
    assert_eq!(row.str("appId"), Some("XTerm"));
    assert_eq!(row.str("displayId"), Some(output.id.to_string().as_str()));
    let (x, y, width, height) = probe.frame(window).unwrap();
    assert_eq!(row.int("width"), Some(i64::from(width)));
    assert_eq!(row.int("height"), Some(i64::from(height)));
    // Windows of unknown owners each name their own app.
    let anonymous: Vec<(Window, Option<String>)> = ["PolterA", "PolterB"]
        .iter()
        .map(|t| {
            let row = row_titled(&f, t).unwrap();
            (id_of(&row), row.str("appId").map(str::to_string))
        })
        .collect();
    assert_eq!(
        anonymous,
        [(a, Some("PolterA".into())), (b, Some("PolterB".into()))]
    );

    // A still is a JPEG of the window alone, at the asked width.
    let still = get(
        &f,
        &format!("/api/windows/{window}/thumbnail"),
        &[("width", "200")],
    );
    assert_eq!(still.status, 200);
    assert_eq!(still.header("content-type"), Some("image/jpeg"));
    assert_eq!(&still.body[..3], &[0xFF, 0xD8, 0xFF]);
    let (still_width, still_height) = jpeg_size(&still.body).unwrap();
    assert_eq!(still_width, 200);
    let expected = f64::from(height) * 200.0 / f64::from(width);
    assert!(
        (f64::from(still_height) - expected).abs() <= 2.0,
        "{still_height} vs {expected}"
    );
    assert_eq!(get(&f, "/api/windows/12345/thumbnail", &[]).status, 404);

    // Shared over the direct network: fitted to the phone, captured at the size it reports.
    let token = f.host.change_gate(Some(true), None, false).unwrap().token;
    let (code, answer) = share(&f, &token, &output.id.to_string(), window);
    assert_eq!(code, 200, "{answer:?}");
    let session = answer.str("sessionID").unwrap().to_string();
    let reported = answer.object("window").unwrap();
    assert_eq!(reported.str("id"), Some(window.to_string().as_str()));
    assert_eq!(reported.bool("resized"), Some(true));
    let fitted = probe.frame(window).unwrap();
    assert_eq!(reported.int("width"), Some(i64::from(fitted.2)));
    assert_eq!(reported.int("height"), Some(i64::from(fitted.3)));
    assert!((f64::from(fitted.3) - 560.0).abs() < 30.0, "{fitted:?}");
    let recorder = recorders.last();
    // Odd sizes are sent at the even size below.
    let sent = ((fitted.2 & !1) as usize, (fitted.3 & !1) as usize);
    assert!(recorder.wait(0, sent), "pictures of {sent:?}");

    // Input aimed at the window lands inside it; a press brings it forward first.
    recorder.send(&pointer("move", 0.5, 0.5, 1));
    let want = (
        fitted.0 + ((fitted.2 - 1) as f64 * 0.5).round() as i32,
        fitted.1 + ((fitted.3 - 1) as f64 * 0.5).round() as i32,
    );
    assert!(
        wait_for(WAIT, || {
            let (px, py) = probe.pointer();
            (px - want.0).abs() <= 1 && (py - want.1).abs() <= 1
        }),
        "pointer at {:?}, wanted {want:?}",
        probe.pointer()
    );
    let other = id_of(&row_titled(&f, "PolterB").unwrap());
    Command::new("xdotool")
        .args(["windowactivate", "--sync", &other.to_string()])
        .status()
        .unwrap();
    assert!(wait_for(WAIT, || probe.active() == Some(other)));
    recorder.send(&pointer("down", 0.25, 0.25, 2));
    recorder.send(&pointer("up", 0.25, 0.25, 3));
    assert!(
        wait_for(WAIT, || probe.active() == Some(window)),
        "the press raised the shared window"
    );
    let want = (
        fitted.0 + ((fitted.2 - 1) as f64 * 0.25).round() as i32,
        fitted.1 + ((fitted.3 - 1) as f64 * 0.25).round() as i32,
    );
    let (px, py) = probe.pointer();
    assert!((px - want.0).abs() <= 1 && (py - want.1).abs() <= 1);

    // The host puts the window back when it stops.
    let closed = f.host.handle(host_request(
        "DELETE",
        &format!("/api/sessions/{session}"),
        "",
    ));
    assert!(closed.status < 300, "{}", closed.status);
    f.host.restore_windows();
    assert!(
        wait_for(WAIT, || probe.frame(window) == Some((x, y, width, height))),
        "restored to {:?}, is {:?}",
        (x, y, width, height),
        probe.frame(window)
    );

    // Shared again, then closed: the session goes on with the display.
    let (code, answer) = share(&f, &token, &output.id.to_string(), window);
    assert_eq!(code, 200, "{answer:?}");
    let recorder = recorders.last();
    let fitted = probe.frame(window).unwrap();
    assert!(recorder.wait(0, ((fitted.2 & !1) as usize, (fitted.3 & !1) as usize)));
    let count = recorder.count();
    children.kill(shared_pid);
    let screen = (output.pixel_width as usize, output.pixel_height as usize);
    assert!(
        recorder.wait(count, screen),
        "the session went on with the display"
    );
    assert!(row_titled(&f, "shared").is_none());
    f.host.media().close_all();
}
