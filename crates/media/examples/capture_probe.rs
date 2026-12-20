//! Drives a real capture against the running desktop and reports what arrives, for manual and
//! scripted checks on Linux. Steps run in order:
//!
//! - `sleep:MS`       wait
//! - `run:CMD`        run a shell command, then report how long until the next picture
//! - `idle:MS`        wait and report how many pictures arrived meanwhile
//! - `painted`        tell the capture the viewer painted (ends first-picture re-sends)
//! - `keyframe`       ask for a key frame and report what was re-sent
//! - `dump:PATH`      write the newest picture as raw BGRX (`PATH`) and print its size
//! - `cursor`         print the cursor report
//! - `fps:N`          change the frame rate
//! - `count:MS`       like `idle`, but for counting pictures while something animates
//! - `move:X,Y`       with `--pick`: move the pointer to picture pixel (X, Y) of the window
//! - `click`          with `--pick`: click the left button
//!
//! Usage: `capture_probe [--display ID] [--virtual WxH] [--hidpi] [--pick] [--cursor] [--fps N]
//! STEP...`
//!
//! `--pick` captures a window picked at the computer (GNOME, KDE) instead of a display.
//!
//! `--virtual` first makes the virtual display at that size and captures it; on GNOME it lives
//! only as long as this process. `--hidpi` makes it at scale 2.

#[cfg(target_os = "linux")]
fn main() {
    probe::main();
}

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod probe {
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    use polter_media::{
        Callback, CaptureLimits, DataCallback, LabelCallback, MediaError,
        MediaTransportAnswerResult, MediaTransportOfferOptions, MediaTransportSession,
        MediaTransportSessionSnapshot, PixelBuffer, ScreenFeed, StatsMap,
    };

    struct Pic {
        image: PixelBuffer,
        forced: bool,
        at: Instant,
    }

    #[derive(Default)]
    struct Recorder {
        pics: Mutex<Vec<Pic>>,
        arrived: Condvar,
    }

    impl MediaTransportSession for Recorder {
        fn has_audio(&self) -> bool {
            false
        }
        fn set_on_connected(&self, _: Option<Callback>) {}
        fn set_on_disconnected(&self, _: Option<Callback>) {}
        fn set_on_data_channel_open(&self, _: Option<LabelCallback>) {}
        fn set_on_data_channel_message(&self, _: Option<DataCallback>) {}
        fn set_on_frame_dropped(&self, _: Option<Callback>) {}
        fn set_on_keyframe_request(&self, _: Option<Callback>) {}
        fn negotiate_offer(
            &self,
            _: &MediaTransportOfferOptions,
            _: &mut dyn FnMut(CaptureLimits) -> Result<(), MediaError>,
        ) -> Result<MediaTransportAnswerResult, MediaError> {
            Err(MediaError::Message("not used".into()))
        }
        fn renegotiate_audio(&self, _: &str) -> Result<Option<String>, MediaError> {
            Ok(None)
        }
        fn update_stream(&self, _: Option<i64>, _: bool, _: Option<i64>) -> bool {
            true
        }
        fn send_data_channel_text(&self, _: &str) -> bool {
            true
        }
        fn snapshot(&self) -> MediaTransportSessionSnapshot {
            MediaTransportSessionSnapshot {
                connection_state: String::new(),
                ice_state: String::new(),
                encoder: None,
                width: None,
                height: None,
                frames_encoded: None,
                fps: None,
            }
        }
        fn stats(&self, _: bool) -> StatsMap {
            StatsMap::new()
        }
        fn close(&self) {}
        fn push_video_frame(&self, image: &PixelBuffer, _: i64, forced: bool) {
            self.pics.lock().unwrap().push(Pic {
                image: image.clone(),
                forced,
                at: Instant::now(),
            });
            self.arrived.notify_all();
        }
        fn push_audio_pcm(&self, _: &[i16], _: u64) {}
    }

    impl Recorder {
        fn count(&self) -> usize {
            self.pics.lock().unwrap().len()
        }

        /// Waits for picture number `index` (0-based) up to `limit`.
        fn wait_for(&self, index: usize, limit: Duration) -> Option<(Instant, usize, usize)> {
            let deadline = Instant::now() + limit;
            let mut pics = self.pics.lock().unwrap();
            loop {
                if let Some(p) = pics.get(index) {
                    return Some((p.at, p.image.width(), p.image.height()));
                }
                let now = Instant::now();
                if now >= deadline {
                    return None;
                }
                pics = self.arrived.wait_timeout(pics, deadline - now).unwrap().0;
            }
        }
    }

    pub fn main() {
        let mut args: Vec<String> = std::env::args().skip(1).collect();
        let mut display = None;
        let mut show_cursor = false;
        let mut fps = 60;
        let mut virtual_size = None;
        let mut hidpi = false;
        let mut pick = None;
        while let Some(first) = args.first().cloned() {
            match first.as_str() {
                "--display" => {
                    display = args.get(1).and_then(|v| v.parse().ok());
                    args.drain(..2);
                }
                "--virtual" => {
                    virtual_size = args.get(1).and_then(|v| {
                        let (w, h) = v.split_once('x')?;
                        Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?))
                    });
                    args.drain(..2);
                }
                "--hidpi" => {
                    hidpi = true;
                    args.remove(0);
                }
                "--pick" => {
                    let picked = polter_portal::window_picker()
                        .pick(|seconds| seconds < 120)
                        .expect("window pick");
                    println!("picked window {:#x} size {:?}", picked.id, picked.size());
                    pick = Some(picked);
                    args.remove(0);
                }
                "--cursor" => {
                    show_cursor = true;
                    args.remove(0);
                }
                "--fps" => {
                    fps = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(60);
                    args.drain(..2);
                }
                _ => break,
            }
        }
        let desktop = polter_desktop::detect();
        if let Some((w, h)) = virtual_size {
            let made = polter_desktop::add_virtual(
                &desktop,
                polter_desktop::VirtualSlot::Display,
                w,
                h,
                hidpi,
            )
            .expect("virtual display");
            println!("virtual display {made}");
            display = Some(made);
        }
        let outputs = polter_desktop::outputs_of(&desktop).expect("outputs");
        println!("desktop {desktop:?}");
        for o in &outputs {
            println!(
                "output {} {} {}x{}",
                o.id, o.name, o.pixel_width, o.pixel_height
            );
        }
        let display = display.unwrap_or_else(|| outputs.iter().find(|o| o.primary).unwrap().id);
        let recorder = Arc::new(Recorder::default());
        let capture = ScreenFeed::new(recorder.clone());
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        {
            let stopped = stopped.clone();
            capture.set_did_stop(Some(Arc::new(move || {
                println!("did-stop");
                stopped.store(true, Ordering::SeqCst);
            })));
        }
        let (_, limits) = polter_media::resolve_h264_profile_and_limits("640033");
        let started = Instant::now();
        let source = match &pick {
            Some(picked) => polter_media::CaptureSource::Window {
                window: picked.id,
                display,
            },
            None => polter_media::CaptureSource::Display(display),
        };
        capture
            .prepare(source, fps, limits, None, show_cursor, None)
            .expect("prepare");
        let stream = capture.stream().expect("stream");
        stream.begin_feed().expect("begin_feed");
        match recorder.wait_for(0, Duration::from_secs(5)) {
            Some((at, w, h)) => println!(
                "first picture {w}x{h} after {:.1} ms",
                (at - started).as_secs_f64() * 1000.0
            ),
            None => println!("no first picture within 5 s"),
        }
        for step in args {
            let (verb, arg) = step.split_once(':').unwrap_or((step.as_str(), ""));
            match verb {
                "sleep" => std::thread::sleep(Duration::from_millis(arg.parse().unwrap_or(0))),
                "run" => {
                    let before = recorder.count();
                    let status = std::process::Command::new("sh").arg("-c").arg(arg).status();
                    let done = Instant::now();
                    match recorder.wait_for(before, Duration::from_secs(2)) {
                        Some((at, w, h)) => println!(
                            "run '{arg}' ({:?}) -> picture {w}x{h} after {:.1} ms",
                            status.map(|s| s.code()),
                            at.saturating_duration_since(done).as_secs_f64() * 1000.0
                        ),
                        None => println!("run '{arg}' -> no picture within 2 s"),
                    }
                }
                "idle" | "count" => {
                    let before = recorder.count();
                    let start = Instant::now();
                    std::thread::sleep(Duration::from_millis(arg.parse().unwrap_or(1000)));
                    let pics = recorder.pics.lock().unwrap();
                    let mut line = format!("{verb} {arg} ms -> {} pictures", pics.len() - before);
                    if verb == "idle" && pics.len() > before {
                        let at: Vec<String> = pics[before..]
                            .iter()
                            .map(|p| format!("{:.0}", (p.at - start).as_secs_f64() * 1000.0))
                            .collect();
                        line.push_str(&format!(" at ms [{}]", at.join(" ")));
                    }
                    println!("{line}");
                }
                "painted" => capture.viewer_painted(),
                "keyframe" => {
                    let before = recorder.count();
                    capture.request_keyframe();
                    std::thread::sleep(Duration::from_millis(100));
                    let pics = recorder.pics.lock().unwrap();
                    let forced = pics[before..].iter().filter(|p| p.forced).count();
                    println!(
                        "keyframe -> {} pictures, {forced} forced key frames",
                        pics.len() - before
                    );
                }
                "dump" => {
                    let pics = recorder.pics.lock().unwrap();
                    let Some(p) = pics.last() else {
                        println!("dump: nothing");
                        continue;
                    };
                    let (w, h, s) = (p.image.width(), p.image.height(), p.image.stride());
                    let mut out = Vec::with_capacity(w * h * 4);
                    for y in 0..h {
                        out.extend_from_slice(&p.image.bytes()[y * s..y * s + w * 4]);
                    }
                    std::fs::write(arg, out).expect("write dump");
                    println!("dump {arg} {w}x{h}");
                }
                "cursor" => println!("cursor {:?}", capture.cursor_report()),
                "fps" => {
                    let _ = capture.update(arg.parse().ok(), None);
                }
                "move" => {
                    let (x, y) = arg.split_once(',').unwrap_or(("0", "0"));
                    let (x, y) = (x.parse().unwrap_or(0.0), y.parse().unwrap_or(0.0));
                    match &pick {
                        Some(picked) => println!("move {x},{y} {:?}", picked.pointer_move(x, y)),
                        None => println!("move: no picked window"),
                    }
                }
                "click" => match &pick {
                    Some(picked) => {
                        let s = picked.session();
                        let r = s
                            .pointer_button(polter_portal::BTN_LEFT, true)
                            .and_then(|_| s.pointer_button(polter_portal::BTN_LEFT, false));
                        println!("click {r:?}");
                    }
                    None => println!("click: no picked window"),
                },
                other => println!("unknown step {other}"),
            }
            if stopped.load(Ordering::SeqCst) {
                println!("capture stopped");
            }
        }
        let _ = stream.end_feed();
        println!("total pictures {}", recorder.count());
    }
}
