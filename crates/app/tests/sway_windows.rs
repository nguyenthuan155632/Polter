//! Window sharing through the host on a private headless Sway (1.12 or later, for
//! ext-image-copy-capture of toplevels) with foot terminals. The host lists the windows, serves
//! stills, shares one window to a stand-in media transport (made floating and fitted, captured
//! at its size), aims a session's pointer and keys at it, puts it back in the tiling, and
//! follows it when it closes. Skipped when Sway or foot is not installed, or when this Sway
//! cannot copy one window.
//!
//! One test only: it points `WAYLAND_DISPLAY` and `SWAYSOCK` at its own Sway for the whole
//! process.

#![cfg(target_os = "linux")]

mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{body_json, host_fixture_on, host_request, HostFixture};
use polter_app::main_thread::Displays;
use polter_app::window::Rect;
use polter_json::{Object, Value};
use polter_media::{
    Callback, CaptureLimits, DataCallback, LabelCallback, MediaError, MediaTransportAnswerResult,
    MediaTransportBackend, MediaTransportBackendKind, MediaTransportOfferOptions,
    MediaTransportSession, MediaTransportSessionSnapshot, PixelBuffer, StatsMap,
};
use polter_platform::{DisplayRow, SystemError};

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

/// Programs started for the test, stopped on drop (Sway last).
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

/// Starts a headless Sway with one 1280x800 output and points this process at it; the
/// directory it keeps its notes in.
fn start_sway(children: &mut Children) -> Option<PathBuf> {
    let dir = std::env::temp_dir().join(format!("polter-sway-windows-{}", std::process::id()));
    std::fs::create_dir_all(&dir).ok()?;
    let runtime = dir.join("runtime");
    std::fs::create_dir_all(&runtime).ok()?;
    let mut permissions = std::fs::metadata(&runtime).ok()?.permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o700);
    std::fs::set_permissions(&runtime, permissions).ok()?;
    let config = dir.join("config");
    let note = dir.join("wayland");
    std::fs::write(
        &config,
        format!(
            "output HEADLESS-1 mode 1280x800 position 0 0\n\
             default_border normal 2\n\
             exec printenv WAYLAND_DISPLAY > {}\n",
            note.display()
        ),
    )
    .ok()?;
    // The only test in this process, so changing the environment races with nothing.
    std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    std::env::set_var("WLR_BACKENDS", "headless");
    std::env::set_var("WLR_RENDERER", "pixman");
    std::env::set_var("WLR_LIBINPUT_NO_DEVICES", "1");
    std::env::remove_var("DISPLAY");
    std::env::remove_var("WAYLAND_DISPLAY");
    std::env::remove_var("SWAYSOCK");
    let child = Command::new("sway")
        .arg("-c")
        .arg(&config)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    children.0.push(child);
    // The runtime directory is this Sway's alone: its one IPC socket is the one.
    let socket = || {
        std::fs::read_dir(&runtime)
            .ok()?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| {
                let name = p.file_name().unwrap_or_default().to_string_lossy();
                name.starts_with("sway-ipc.") && name.ends_with(".sock")
            })
    };
    let up = wait_for(WAIT, || {
        socket().is_some() && std::fs::read_to_string(&note).is_ok_and(|n| !n.trim().is_empty())
    });
    if !up {
        return None;
    }
    let wayland = std::fs::read_to_string(&note).ok()?;
    std::env::set_var("WAYLAND_DISPLAY", wayland.trim());
    std::env::set_var("SWAYSOCK", socket()?);
    Some(dir)
}

fn swaymsg(command: &str) {
    polter_desktop::sway_ipc::run(command).expect("Sway takes the command");
}

/// Sway's view of a window: its container, its content frame in layout points (x, y, width,
/// height), whether it floats and whether it has the focus.
type SwayView = (i64, (i64, i64, i64, i64), bool, bool);

/// Sway's view of the window titled `title`.
fn view(title: &str) -> Option<SwayView> {
    fn walk(node: &Object, title: &str) -> Option<SwayView> {
        if node.str("name") == Some(title) && node.contains_key("foreign_toplevel_identifier") {
            let rect = node.object("rect")?;
            let inner = node.object("window_rect")?;
            let frame = (
                rect.int("x")? + inner.int("x")?,
                rect.int("y")? + inner.int("y")?,
                inner.int("width")?,
                inner.int("height")?,
            );
            let floating = node.str("type") == Some("floating_con");
            return Some((node.int("id")?, frame, floating, node.bool("focused")?));
        }
        ["nodes", "floating_nodes"]
            .iter()
            .filter_map(|k| node.array(k))
            .flatten()
            .filter_map(Value::as_object)
            .find_map(|child| walk(child, title))
    }
    let tree = polter_desktop::sway_ipc::tree().ok()?;
    walk(tree.as_object()?, title)
}

/// Sway's outputs as the host's displays, by their ids.
struct SwayDisplays;

impl SwayDisplays {
    fn outputs() -> Vec<polter_desktop::Output> {
        polter_desktop::outputs().unwrap_or_default()
    }
}

impl Displays for SwayDisplays {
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

    /// Waits for a picture within `slop` pixels of `size` pushed after the first `after`: a
    /// terminal draws whole character cells into the area Sway gives it.
    fn wait_near(&self, after: usize, size: (i64, i64), slop: i64) -> bool {
        wait_for(WAIT, || {
            self.sizes
                .lock()
                .unwrap()
                .iter()
                .skip(after)
                .any(|&(w, h)| {
                    (w as i64 - size.0).abs() <= slop && (h as i64 - size.1).abs() <= slop
                })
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

fn id_of(row: &Object) -> u32 {
    row.str("id").unwrap().parse().unwrap()
}

/// Width and height of a baseline JPEG, from its start-of-frame segment.
fn jpeg_size(data: &[u8]) -> Option<(u32, u32)> {
    let sof = data.windows(2).position(|w| w == [0xFF, 0xC0])?;
    let at = |i: usize| u32::from(data[sof + i]) << 8 | u32::from(data[sof + i + 1]);
    Some((at(7), at(5)))
}

/// Offers to share `window` over the direct network; the answer.
fn share(f: &HostFixture, token: &str, display: &str, window: u32) -> (u16, Object) {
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

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// Columns and rows of the presses an xterm-style terminal reports in SGR mouse mode
/// (`ESC [ < 0 ; column ; row M`).
fn presses(typed: &str) -> Vec<(i64, i64)> {
    typed
        .split("\x1b[<")
        .skip(1)
        .filter_map(|report| {
            let end = report.find(['M', 'm'])?;
            if &report[end..=end] != "M" {
                return None;
            }
            let parts: Vec<i64> = report[..end]
                .split(';')
                .filter_map(|p| p.parse().ok())
                .collect();
            match parts[..] {
                [0, column, row] => Some((column, row)),
                _ => None,
            }
        })
        .collect()
}

fn key(action: &str, code: &str) -> String {
    format!(r#"{{"type":"key","action":"{action}","code":"{code}","modifiers":0}}"#)
}

/// A foot terminal titled `title` that writes what is typed in it, and the mouse presses it
/// reports, to `typed`.
fn foot(children: &mut Children, title: &str, typed: &Path) -> u32 {
    let script = format!(
        "printf '\\033[?1000h\\033[?1006h'; stty -echo -icanon; cat > {}",
        typed.display()
    );
    children.spawn("foot", &["-T", title, "sh", "-c", &script])
}

#[test]
fn windows_are_listed_pictured_shared_and_followed_on_sway() {
    if !["sway", "foot"].iter().all(|p| installed(p)) {
        eprintln!("skipped: sway or foot is not installed");
        return;
    }
    let mut children = Children::default();
    let Some(dir) = start_sway(&mut children) else {
        eprintln!("skipped: Sway did not start");
        return;
    };
    if !polter_media::toplevel::offered() {
        eprintln!("skipped: this Sway cannot copy one window (Sway 1.12 or later is needed)");
        return;
    }
    let system = polter_app::window::live().expect("Sway has a window system");
    assert!(system.can_arrange());
    let camera = polter_app::thumbnail::live().expect("stills on Sway");
    let recorders = Arc::new(Recorders::default());
    let f = host_fixture_on(
        "sway-windows",
        Some(system.clone()),
        Some(camera),
        true,
        |_| Box::new(SwayDisplays),
        recorders.clone(),
    );
    let output = SwayDisplays::outputs()[0].clone();
    assert_eq!(output.name, "HEADLESS-1");

    let status = body_json(&get(&f, "/api/status", &[]));
    assert_eq!(status.bool("windowSharing"), Some(true), "{status:?}");
    assert_eq!(status.bool("windowThumbnails"), Some(true));

    // Listed through the API, front to back, with the display and the app's identity.
    let typed = dir.join("typed");
    let shared_pid = foot(&mut children, "shared", &typed);
    assert!(wait_for(WAIT, || row_titled(&f, "shared").is_some()));
    let window = id_of(&row_titled(&f, "shared").unwrap());
    children.spawn("foot", &["-T", "other", "sleep", "600"]);
    assert!(wait_for(WAIT, || row_titled(&f, "other").is_some()
        && view("other").is_some_and(|v| v.3)));
    let rows = windows(&f);
    let titles: Vec<&str> = rows.iter().filter_map(|r| r.str("title")).collect();
    assert_eq!(titles, ["other", "shared"], "front to back");
    let row = row_titled(&f, "shared").unwrap();
    assert_eq!(row.str("app"), Some("foot"));
    assert_eq!(row.str("appId"), Some("foot"));
    assert_eq!(row.str("displayId"), Some(output.id.to_string().as_str()));
    let (_, tiled, floating, _) = view("shared").unwrap();
    assert!(!floating, "tiled next to the other one");
    assert_eq!(row.int("width"), Some(tiled.2));
    assert_eq!(row.int("height"), Some(tiled.3));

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
    let expected = tiled.3 as f64 * 200.0 / tiled.2 as f64;
    assert!(
        (f64::from(still_height) - expected).abs() <= 2.0,
        "{still_height} vs {expected}"
    );
    assert_eq!(get(&f, "/api/windows/12345/thumbnail", &[]).status, 404);

    // Shared over the direct network: floated, fitted to the phone, captured at its size.
    let token = f.host.change_gate(Some(true), None, false).unwrap().token;
    let (code, answer) = share(&f, &token, &output.id.to_string(), window);
    assert_eq!(code, 200, "{answer:?}");
    let session = answer.str("sessionID").unwrap().to_string();
    let reported = answer.object("window").unwrap();
    assert_eq!(reported.str("id"), Some(window.to_string().as_str()));
    assert_eq!(reported.bool("resized"), Some(true));
    let (_, fitted, floating, _) = view("shared").unwrap();
    assert!(floating, "fitted windows float");
    assert_eq!(reported.int("width"), Some(fitted.2));
    assert_eq!(reported.int("height"), Some(fitted.3));
    assert!((fitted.2 - 420).abs() < 30, "{fitted:?}");
    assert!((fitted.3 - 560).abs() < 30, "{fitted:?}");
    assert!(fitted.1 >= 25 && fitted.1 + fitted.3 <= 800, "{fitted:?}");
    let recorder = recorders.last();
    assert!(
        recorder.wait_near(0, (fitted.2, fitted.3), 4),
        "pictures of {fitted:?}, got {:?}",
        recorder.sizes.lock().unwrap().last()
    );

    // Resized while it is captured: the pictures follow its new size.
    let count = recorder.count();
    swaymsg(&format!(
        "[con_id={}] resize set width 500 px height 400 px",
        view("shared").unwrap().0
    ));
    assert!(wait_for(WAIT, || view("shared").is_some_and(|v| v.1 != fitted)));
    let (_, resized, _, _) = view("shared").unwrap();
    assert!(
        recorder.wait_near(count, (resized.2, resized.3), 4),
        "pictures of {resized:?}, got {:?}",
        recorder.sizes.lock().unwrap().last()
    );
    // Back at its fitted size, or the host would take it for resized by the user.
    let (x, y, width, height) = fitted;
    let fitted_rect = Rect::new(x as f64, y as f64, width as f64, height as f64);
    let info = system.window(window).unwrap();
    assert!(system.set_frame(&info, fitted_rect).is_some());
    assert!(wait_for(WAIT, || view("shared").is_some_and(|v| v.1 == fitted)));

    // A key brings the window forward first, then reaches it.
    swaymsg("[title=\"^other$\"] focus");
    assert!(wait_for(WAIT, || view("other").is_some_and(|v| v.3)));
    for code in ["KeyH", "KeyI"] {
        recorder.send(&key("down", code));
        recorder.send(&key("up", code));
    }
    assert!(
        wait_for(WAIT, || read(&typed) == "hi"),
        "typed {:?}",
        read(&typed)
    );
    assert!(view("shared").is_some_and(|v| v.3));
    // A click brings it forward too, and lands where it was aimed: the terminal reports the
    // character cell of each press.
    swaymsg("[title=\"^other$\"] focus");
    assert!(wait_for(WAIT, || view("other").is_some_and(|v| v.3)));
    recorder.send(&pointer("move", 0.25, 0.25, 1));
    recorder.send(&pointer("down", 0.25, 0.25, 2));
    recorder.send(&pointer("up", 0.25, 0.25, 3));
    assert!(
        wait_for(WAIT, || view("shared").is_some_and(|v| v.3)),
        "the press raised the shared window"
    );
    recorder.send(&pointer("move", 0.75, 0.75, 4));
    recorder.send(&pointer("down", 0.75, 0.75, 5));
    recorder.send(&pointer("up", 0.75, 0.75, 6));
    assert!(
        wait_for(WAIT, || presses(&read(&typed)).len() == 2),
        "typed {:?}",
        read(&typed)
    );
    let cells = presses(&read(&typed));
    let (near, far) = (cells[0], cells[1]);
    // A quarter and three quarters across: the second cell three times as far, give or take
    // the cell the first one rounds into.
    let thrice = |a: i64, b: i64| (b - 3 * a).abs() <= 3 && a >= 2;
    assert!(thrice(near.0, far.0) && thrice(near.1, far.1), "{cells:?}");

    // The host puts the window back in the tiling when it stops, at its size (Sway places it
    // next to the window that has the focus).
    let closed = f.host.handle(host_request(
        "DELETE",
        &format!("/api/sessions/{session}"),
        "",
    ));
    assert!(closed.status < 300, "{}", closed.status);
    f.host.restore_windows();
    assert!(
        wait_for(WAIT, || view("shared")
            .is_some_and(|v| !v.2 && (v.1 .2, v.1 .3) == (tiled.2, tiled.3))),
        "restored to {tiled:?}, is {:?}",
        view("shared")
    );

    // Shared again, then closed: the session goes on with the display.
    let (code, answer) = share(&f, &token, &output.id.to_string(), window);
    assert_eq!(code, 200, "{answer:?}");
    let recorder = recorders.last();
    let (_, fitted, _, _) = view("shared").unwrap();
    assert!(recorder.wait_near(0, (fitted.2, fitted.3), 4));
    let count = recorder.count();
    children.kill(shared_pid);
    let screen = (output.pixel_width as usize, output.pixel_height as usize);
    assert!(
        recorder.wait(count, screen),
        "the session went on with the display"
    );
    assert!(row_titled(&f, "shared").is_none());
    f.host.media().close_all();
    let _ = std::fs::remove_dir_all(&dir);
}
