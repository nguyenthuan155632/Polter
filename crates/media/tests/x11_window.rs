//! Window capture through `ScreenFeed` on a private virtual X server (Xvfb): preparing a
//! window, following it to another one, switching to a window of odd size, resizes, and the
//! return to the display after the window is destroyed. Skipped when Xvfb is not installed.
//! One test only: it points `DISPLAY` at its own server for the whole process.

#![cfg(target_os = "linux")]

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use polter_media::{
    Callback, CaptureLimits, CaptureSource, DataCallback, LabelCallback, MediaError,
    MediaTransportAnswerResult, MediaTransportOfferOptions, MediaTransportSession,
    MediaTransportSessionSnapshot, PixelBuffer, ScreenFeed, StatsMap,
};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, WindowClass,
};

/// Records the size of every picture pushed to it.
#[derive(Default)]
struct Recorder {
    sizes: Mutex<Vec<(usize, usize)>>,
}

impl Recorder {
    fn count(&self) -> usize {
        self.sizes.lock().unwrap().len()
    }

    /// Waits for a picture of `size` pushed after the first `after`.
    fn wait(&self, after: usize, size: (usize, usize)) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if self
                .sizes
                .lock()
                .unwrap()
                .iter()
                .skip(after)
                .any(|s| *s == size)
            {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }
}

impl MediaTransportSession for Recorder {
    fn has_audio(&self) -> bool {
        false
    }
    fn set_on_connected(&self, _callback: Option<Callback>) {}
    fn set_on_disconnected(&self, _callback: Option<Callback>) {}
    fn set_on_data_channel_open(&self, _callback: Option<LabelCallback>) {}
    fn set_on_data_channel_message(&self, _callback: Option<DataCallback>) {}
    fn set_on_frame_dropped(&self, _callback: Option<Callback>) {}
    fn set_on_keyframe_request(&self, _callback: Option<Callback>) {}
    fn negotiate_offer(
        &self,
        _options: &MediaTransportOfferOptions,
        _on_negotiated: &mut dyn FnMut(CaptureLimits) -> Result<(), MediaError>,
    ) -> Result<MediaTransportAnswerResult, MediaError> {
        Err(MediaError::Message("not used".into()))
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
            connection_state: "new".into(),
            ice_state: "new".into(),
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

/// Xvfb on a free display number, killed on drop.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_server() -> Option<(Server, String)> {
    let base = 3000 + std::process::id() % 1000 * 8;
    for number in base..base + 8 {
        if Path::new(&format!("/tmp/.X{number}-lock")).exists() {
            continue;
        }
        let name = format!(":{number}");
        let Ok(child) = Command::new("Xvfb")
            .args([
                &name,
                "-screen",
                "0",
                "640x480x24",
                "-nolisten",
                "tcp",
                "-noreset",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return None;
        };
        let mut server = Server(child);
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = server.0.try_wait() {
                break;
            }
            if x11rb::connect(Some(&name)).is_ok() {
                return Some((server, name));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    None
}

#[test]
fn a_shared_window_is_captured_followed_and_left() {
    let Some((_server, name)) = start_server() else {
        eprintln!("Xvfb is not available: test skipped");
        return;
    };
    // The only test in this process, so changing the environment races with nothing.
    std::env::remove_var("WAYLAND_DISPLAY");
    std::env::remove_var("WAYLAND_SOCKET");
    std::env::remove_var("XDG_SESSION_TYPE");
    std::env::set_var("DISPLAY", &name);

    let (conn, screen) = x11rb::connect(Some(&name)).unwrap();
    let root = conn.setup().roots[screen].root;
    let window = |x: i16, width: u16, height: u16, pixel: u32| {
        let id = conn.generate_id().unwrap();
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            id,
            root,
            x,
            10,
            width,
            height,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new().background_pixel(pixel),
        )
        .unwrap();
        conn.map_window(id).unwrap();
        conn.get_input_focus().unwrap().reply().unwrap();
        id
    };
    let first = window(10, 200, 120, 0xff_0000);
    let second = window(240, 300, 160, 0x00_ff00);
    let odd = window(20, 151, 101, 0x00_00ff);

    let display = polter_desktop::outputs().expect("outputs")[0].id;
    let recorder = Arc::new(Recorder::default());
    let feed = ScreenFeed::new(recorder.clone());
    let stopped = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stopped);
    feed.set_did_stop(Some(Arc::new(move || flag.store(true, Ordering::SeqCst))));
    let (_, limits) = polter_media::resolve_h264_profile_and_limits("640032");
    let shared = |window: u32| CaptureSource::Window { window, display };

    assert!(matches!(
        feed.prepare(shared(0x7fff_fff0), 30, limits, None, false, None),
        Err(MediaError::WindowNotFound)
    ));
    feed.prepare(shared(first), 30, limits, None, false, None)
        .unwrap();
    assert_eq!(feed.window_size(), Some((200.0, 120.0)));
    assert_eq!(feed.display_id(), display);
    feed.stream().unwrap().begin_feed().unwrap();
    assert!(recorder.wait(0, (200, 120)), "the first window's picture");

    // Another window takes the shared one's place: its stream starts before the old one stops.
    let count = recorder.count();
    feed.follow_window(shared(second), 0.0).unwrap();
    assert_eq!(feed.window_size(), Some((300.0, 160.0)));
    assert!(
        recorder.wait(count, (300, 160)),
        "the second window's picture"
    );
    std::thread::sleep(Duration::from_millis(200));
    let count = recorder.count();
    conn.configure_window(first, &ConfigureWindowAux::new().width(210))
        .unwrap();
    conn.get_input_focus().unwrap().reply().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        !recorder
            .sizes
            .lock()
            .unwrap()
            .iter()
            .skip(count)
            .any(|s| *s == (210, 120) || *s == (200, 120)),
        "the first window's stream stopped"
    );

    // A window of odd size is sent at the even size below it.
    let count = recorder.count();
    feed.switch_source(shared(odd), None, None).unwrap();
    assert_eq!(feed.window_size(), Some((151.0, 101.0)));
    assert!(recorder.wait(count, (150, 100)));

    // A resize reaches the stream by itself; reloading the geometry updates the size.
    let count = recorder.count();
    conn.configure_window(odd, &ConfigureWindowAux::new().width(241).height(131))
        .unwrap();
    conn.get_input_focus().unwrap().reply().unwrap();
    assert!(recorder.wait(count, (240, 130)));
    feed.reload_geometry().unwrap();
    assert_eq!(feed.window_size(), Some((241.0, 131.0)));

    // A switch to a window that is not there keeps the running stream.
    assert!(matches!(
        feed.switch_source(shared(0x7fff_fff0), None, None),
        Err(MediaError::WindowNotFound)
    ));
    assert_eq!(feed.window_size(), Some((241.0, 131.0)));

    // Destroyed: the stream does not fail; the session goes back to the display.
    conn.destroy_window(odd).unwrap();
    conn.get_input_focus().unwrap().reply().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !stopped.load(Ordering::SeqCst),
        "no stop for a closed window"
    );
    feed.reload_geometry().unwrap();
    let count = recorder.count();
    feed.switch_source(CaptureSource::Display(display), None, None)
        .unwrap();
    assert_eq!(feed.window_size(), None);
    assert!(recorder.wait(count, (640, 480)), "the display's picture");
    feed.stream().unwrap().end_feed().unwrap();
    feed.stop();
}
