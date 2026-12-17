//! Engine wiring with a mock transport, plus a capture + encode smoke test that needs Screen
//! Recording permission (run with `--ignored`).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use polter_media::{
    AnswerRequest, Callback, CaptureLimits, DataCallback, EngineConfig, EngineHooks, InputSession,
    LabelCallback, MediaError, MediaTransportAnswerResult, MediaTransportBackend,
    MediaTransportBackendKind, MediaTransportOfferOptions, MediaTransportSession,
    MediaTransportSessionSnapshot, PixelBuffer, ScreenFeed, StatsMap, StreamHub, VideoEncoder,
    VideoFrame, VideoFrameSink, ViewerNode,
};

#[derive(Default)]
struct CountingSink {
    frames: AtomicUsize,
    keyframes: AtomicUsize,
    bytes: AtomicUsize,
    avcc_ok: AtomicBool,
}

impl VideoFrameSink for CountingSink {
    fn send_video_frame_ex(&self, frame: &VideoFrame<'_>) -> i32 {
        self.frames.fetch_add(1, Ordering::SeqCst);
        self.bytes.fetch_add(frame.len, Ordering::SeqCst);
        if frame.is_keyframe == 1 && frame.sps.is_some() && frame.pps.is_some() {
            self.keyframes.fetch_add(1, Ordering::SeqCst);
        }
        if polter_media::policy::avcc_nal_units(frame.data).is_some_and(|u| !u.is_empty()) {
            self.avcc_ok.store(true, Ordering::SeqCst);
        }
        1
    }
}

/// Transport that only encodes: frames go through a real `VideoEncoder` into a counting sink.
struct EncodeOnlyTransport {
    encoder: VideoEncoder,
    fail_negotiation: bool,
    closed: AtomicBool,
    callbacks: Mutex<Vec<&'static str>>,
}

impl EncodeOnlyTransport {
    fn new(sink: Arc<CountingSink>, fail_negotiation: bool) -> Arc<EncodeOnlyTransport> {
        let encoder = VideoEncoder::new(Some(sink), false);
        Arc::new(EncodeOnlyTransport {
            encoder,
            fail_negotiation,
            closed: AtomicBool::new(false),
            callbacks: Mutex::new(Vec::new()),
        })
    }

    fn note(&self, name: &'static str) {
        self.callbacks.lock().unwrap().push(name);
    }
}

impl MediaTransportSession for EncodeOnlyTransport {
    fn has_audio(&self) -> bool {
        false
    }
    fn set_on_connected(&self, _callback: Option<Callback>) {
        self.note("connected");
    }
    fn set_on_disconnected(&self, _callback: Option<Callback>) {
        self.note("disconnected");
    }
    fn set_on_data_channel_open(&self, _callback: Option<LabelCallback>) {}
    fn set_on_data_channel_message(&self, _callback: Option<DataCallback>) {
        self.note("message");
    }
    fn set_on_frame_dropped(&self, callback: Option<Callback>) {
        self.encoder.set_on_frame_dropped(callback);
    }
    fn set_on_keyframe_request(&self, _callback: Option<Callback>) {
        self.note("keyframe");
    }
    fn negotiate_offer(
        &self,
        options: &MediaTransportOfferOptions,
        on_negotiated: &mut dyn FnMut(CaptureLimits) -> Result<(), MediaError>,
    ) -> Result<MediaTransportAnswerResult, MediaError> {
        if self.fail_negotiation {
            return Err(MediaError::Message("negotiation failed".into()));
        }
        let (profile, limits) = polter_media::resolve_h264_profile_and_limits("640032");
        self.encoder.configure_codec(false, options.fps, profile);
        on_negotiated(limits)?;
        Ok(MediaTransportAnswerResult {
            sdp: "answer".into(),
            capture_limits: limits,
        })
    }
    fn renegotiate_audio(&self, _offer_sdp: &str) -> Result<Option<String>, MediaError> {
        Ok(None)
    }
    fn update_stream(&self, _max: Option<i64>, _update: bool, fps: Option<i64>) -> bool {
        if let Some(fps) = fps {
            self.encoder.set_target_fps(fps);
        }
        true
    }
    fn send_data_channel_text(&self, _text: &str) -> bool {
        true
    }
    fn snapshot(&self) -> MediaTransportSessionSnapshot {
        MediaTransportSessionSnapshot {
            connection_state: "connecting".into(),
            ice_state: "checking".into(),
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
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.encoder.close();
    }
    fn push_video_frame(
        &self,
        pixel_buffer: &PixelBuffer,
        timestamp_ns: i64,
        force_key_frame: bool,
    ) {
        self.encoder
            .push_video_frame(pixel_buffer, timestamp_ns, force_key_frame);
    }
    fn push_audio_pcm(&self, _interleaved_i16: &[i16], _host_time: u64) {}
    fn set_post_stop_settle(&self, active: bool) {
        self.encoder.set_post_stop_settle(active);
    }
}

struct Backend {
    transport: Arc<EncodeOnlyTransport>,
}

impl MediaTransportBackend for Backend {
    fn kind(&self) -> MediaTransportBackendKind {
        MediaTransportBackendKind::Rtc
    }
    fn supported_codecs(&self) -> Vec<String> {
        vec!["H264".into()]
    }
    fn make_session(&self) -> Result<Arc<dyn MediaTransportSession>, MediaError> {
        Ok(self.transport.clone())
    }
}

struct NoInput;
impl InputSession for NoInput {
    fn handle(&mut self, _data: &[u8]) {}
    fn release_held(&mut self) {}
    fn set_source(&mut self, _source: polter_media::CaptureSource) {}
}

#[derive(Default)]
struct Hooks {
    active: Mutex<Vec<bool>>,
    refuse_direction: bool,
}

impl EngineHooks for Hooks {
    fn keep_awake(&self, active: bool) {
        self.active.lock().unwrap().push(active);
    }
    fn ensure_not_viewed_by(&self, _viewer: &ViewerNode, _switch: bool) -> Result<(), MediaError> {
        if self.refuse_direction {
            Err(MediaError::Message(
                "This Mac is controlling that viewer.".into(),
            ))
        } else {
            Ok(())
        }
    }
    fn route_to(&self, _viewer_id: &str) -> Option<String> {
        None
    }
    fn make_input_session(&self, _source: polter_media::CaptureSource) -> Box<dyn InputSession> {
        Box::new(NoInput)
    }
}

fn engine_with(transport: Arc<EncodeOnlyTransport>, hooks: Arc<Hooks>) -> StreamHub {
    StreamHub::new(
        Arc::new(Backend { transport }),
        hooks,
        EngineConfig {
            activity_reason: "Active remote desktop session".into(),
            ..EngineConfig::default()
        },
    )
}

#[test]
fn failed_negotiation_closes_the_session() {
    let transport = EncodeOnlyTransport::new(Arc::new(CountingSink::default()), true);
    let hooks = Arc::new(Hooks::default());
    let engine = engine_with(transport.clone(), hooks.clone());
    let all_closed = Arc::new(AtomicBool::new(false));
    let flag = all_closed.clone();
    engine.set_on_all_sessions_closed(Some(Arc::new(move || flag.store(true, Ordering::SeqCst))));
    let err = engine
        .answer(AnswerRequest::new(
            "offer".into(),
            1,
            30,
            vec!["100.64.0.1".into()],
        ))
        .err()
        .map(|e| e.to_string());
    assert_eq!(err.as_deref(), Some("negotiation failed"));
    assert_eq!(engine.live_sessions(), 0);
    assert!(transport.closed.load(Ordering::SeqCst));
    assert!(all_closed.load(Ordering::SeqCst));
    assert_eq!(*hooks.active.lock().unwrap(), vec![true, false]);
    let wired = transport.callbacks.lock().unwrap().clone();
    for name in ["connected", "disconnected", "message", "keyframe"] {
        assert!(wired.contains(&name), "missing {name} callback");
    }
}

#[test]
fn a_window_handed_to_the_engine_is_released_once_whatever_happens() {
    let transport = EncodeOnlyTransport::new(Arc::new(CountingSink::default()), true);
    let engine = engine_with(transport, Arc::new(Hooks::default()));
    let released = Arc::new(Mutex::new(Vec::new()));
    let log = released.clone();
    engine.set_on_window_released(Some(Arc::new(move |window| {
        log.lock().unwrap().push(window)
    })));
    let mut request = AnswerRequest::new("offer".into(), 1, 30, vec!["100.64.0.1".into()]);
    request.window_id = Some(5);
    assert!(engine.answer(request).is_err());
    assert_eq!(*released.lock().unwrap(), vec![5]);
    let window = polter_media::CaptureSource::Window {
        window: 6,
        display: 1,
    };
    assert_eq!(
        engine.switch_source("missing", window, None, false, None, None),
        Ok(false)
    );
    assert_eq!(
        engine.switch_source(
            "missing",
            polter_media::CaptureSource::Display(1),
            None,
            false,
            None,
            None
        ),
        Ok(false)
    );
    assert_eq!(*released.lock().unwrap(), vec![5, 6]);
    assert_eq!(engine.session_source("missing"), None);
}

#[test]
fn refused_control_direction_closes_the_session() {
    let transport = EncodeOnlyTransport::new(Arc::new(CountingSink::default()), false);
    let hooks = Arc::new(Hooks {
        refuse_direction: true,
        ..Hooks::default()
    });
    let engine = engine_with(transport.clone(), hooks);
    let mut request = AnswerRequest::new("offer".into(), 1, 30, vec!["100.64.0.1".into()]);
    request.viewer = Some(ViewerNode {
        id: "node".into(),
        ips: Some(vec!["100.64.0.2".into()]),
        data: None,
    });
    assert!(engine.answer(request).is_err());
    assert_eq!(engine.live_sessions(), 0);
    assert!(!engine.is_watched_from(Some("100.64.0.2")));
    assert!(!engine.is_driven_by("node"));
    assert!(transport.closed.load(Ordering::SeqCst));
    assert_eq!(
        engine.update_stream("missing", None, false, Some(30), None),
        Ok(false)
    );
    assert!(engine.stats("missing").is_none());
}

#[cfg(target_os = "macos")]
fn main_display() -> u32 {
    objc2_core_graphics::CGMainDisplayID()
}

#[cfg(target_os = "linux")]
fn main_display() -> u32 {
    let outputs = polter_desktop::outputs().expect("a supported desktop session");
    outputs
        .iter()
        .find(|o| o.primary)
        .or(outputs.first())
        .expect("an output")
        .id
}

#[test]
#[ignore = "needs a display (and Screen Recording permission on macOS)"]
fn capture_and_encode_for_one_second() {
    let sink = Arc::new(CountingSink::default());
    let transport = EncodeOnlyTransport::new(sink.clone(), false);
    let (profile, limits) = polter_media::resolve_h264_profile_and_limits("640032");
    transport.encoder.configure_codec(false, 30, profile);
    transport.encoder.arm_key_frame();
    let capture = ScreenFeed::new(transport.clone());
    let display = main_display();
    capture
        .prepare(
            polter_media::CaptureSource::Display(display),
            30,
            limits,
            Some((1280, 720)),
            false,
            None,
        )
        .expect("prepare capture (Screen Recording permission?)");
    let stream = capture.stream().expect("prepared stream");
    stream.begin_feed().expect("start capture");
    std::thread::sleep(Duration::from_secs(1));
    capture.request_keyframe();
    std::thread::sleep(Duration::from_millis(200));
    let _ = stream.end_feed();
    capture.drop_output(&stream);
    transport.close();
    let frames = sink.frames.load(Ordering::SeqCst);
    let keyframes = sink.keyframes.load(Ordering::SeqCst);
    let bytes = sink.bytes.load(Ordering::SeqCst);
    let stats = transport.encoder.stats();
    println!(
        "encoded frames: {frames}, key frames with SPS/PPS: {keyframes}, bytes: {bytes}, size: {}x{}",
        stats.width, stats.height
    );
    assert!(frames > 0, "no encoded frames");
    assert!(keyframes > 0, "no key frame with parameter sets");
    assert!(
        sink.avcc_ok.load(Ordering::SeqCst),
        "payload is not length-prefixed"
    );
}
