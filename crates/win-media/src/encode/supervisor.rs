//! Runs encoder sessions on a worker thread and keeps the video going when they fail.
//!
//! - `submit` never blocks on the encoder: it leaves the frame in a one-slot mailbox (a newer
//!   frame replaces an older one that was not started).
//! - A session that fails to open or fails while encoding is dropped and the next kind in the
//!   list is opened (hardware, then software); the frame is retried there and the first
//!   output is an IDR. The session never ends because of an encoder failure.
//! - A call that does not return within the hang limit (a driver stuck inside the MFT) is
//!   abandoned with its thread: a new worker starts on the next kind, and whatever the stuck
//!   thread produces later is discarded.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use crate::annexb::{AccessUnitWriter, Codec};
use crate::capture::Frame;
use crate::clock::now_ns;

use super::backend::{BackendError, EncoderBackend, OpenFn, OpenParams, RawUnit};

/// A finished access unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedFrame {
    /// Annex B with 4-byte start codes; an IDR always carries its parameter sets.
    pub data: Vec<u8>,
    /// Whether it is an IDR.
    pub key: bool,
    /// Capture time of the frame.
    pub timestamp_ns: i64,
    /// Codec.
    pub codec: Codec,
}

/// What the encoder reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncoderEvent {
    /// An access unit.
    Frame(EncodedFrame),
    /// A session opened.
    Opened {
        /// Its name.
        name: String,
        /// Whether it runs on the GPU.
        hardware: bool,
    },
    /// A session failed or hung and was replaced; the text says what happened.
    Fallback(String),
    /// No kind of session could be opened; frames are dropped until one can.
    NoEncoder(String),
}

/// One kind of session in preference order.
#[derive(Clone)]
pub struct Kind {
    /// Label for logs.
    pub label: &'static str,
    /// Opener.
    pub open: Arc<OpenFn>,
}

type Sink = Box<dyn FnMut(EncoderEvent) + Send>;

struct State {
    pending: Option<Frame>,
    in_flight: Option<Frame>,
    force_key: bool,
    params: OpenParams,
    params_changed: bool,
    bitrate_changed: bool,
    generation: u64,
    busy_since: Option<i64>,
    busy_kind: Option<usize>,
    failed: Vec<usize>,
    closed: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    kinds: Vec<Kind>,
    sink: Mutex<Sink>,
    hang_ns: i64,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn emit(&self, event: EncoderEvent) {
        if let Ok(mut sink) = self.sink.lock() {
            sink(event);
        }
    }
}

/// The encoder front: cheap, non-blocking calls from the capture side.
pub struct Supervisor {
    shared: Arc<Shared>,
    watchdog: Option<thread::JoinHandle<()>>,
}

impl Supervisor {
    /// Starts the worker and its watchdog. `kinds` are tried in order.
    pub fn start(params: OpenParams, kinds: Vec<Kind>, hang: Duration, sink: Sink) -> Supervisor {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                pending: None,
                in_flight: None,
                force_key: true,
                params,
                params_changed: false,
                bitrate_changed: false,
                generation: 0,
                busy_since: None,
                busy_kind: None,
                failed: Vec::new(),
                closed: false,
            }),
            wake: Condvar::new(),
            kinds,
            sink: Mutex::new(sink),
            hang_ns: hang.as_nanos() as i64,
        });
        spawn_worker(shared.clone(), 0);
        let s = shared.clone();
        let watchdog = thread::Builder::new()
            .name("encoder-watchdog".into())
            .spawn(move || watch(&s))
            .ok();
        Supervisor { shared, watchdog }
    }

    /// Hands a frame to the encoder; never waits for encoding.
    pub fn submit(&self, frame: Frame) {
        let mut st = self.shared.lock();
        if frame.key {
            st.force_key = true;
        }
        st.pending = Some(frame);
        self.shared.wake.notify_all();
    }

    /// The next frame becomes an IDR.
    pub fn request_key_frame(&self) {
        self.shared.lock().force_key = true;
    }

    /// Changes the bitrate of the running session.
    pub fn set_bitrate(&self, bps: u32) {
        let mut st = self.shared.lock();
        if st.params.bitrate_bps != bps {
            st.params.bitrate_bps = bps;
            st.bitrate_changed = true;
        }
    }

    /// Changes size, rate, profile or adapter: the session is reopened at the next frame.
    pub fn reconfigure(&self, params: OpenParams) {
        let mut st = self.shared.lock();
        if st.params != params {
            st.params = params;
            st.params_changed = true;
            st.force_key = true;
        }
    }

    /// Current parameters.
    pub fn params(&self) -> OpenParams {
        self.shared.lock().params
    }

    /// Stops the worker (a hung one is left behind) and the watchdog.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        {
            let mut st = self.shared.lock();
            st.closed = true;
            self.shared.wake.notify_all();
        }
        if let Some(w) = self.watchdog.take() {
            let _ = w.join();
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn spawn_worker(shared: Arc<Shared>, generation: u64) {
    let _ = thread::Builder::new()
        .name("video-encoder".into())
        .spawn(move || worker(&shared, generation));
}

fn watch(shared: &Arc<Shared>) {
    loop {
        thread::sleep(Duration::from_millis(50));
        let mut st = shared.lock();
        if st.closed {
            return;
        }
        let Some(since) = st.busy_since else { continue };
        if now_ns() - since < shared.hang_ns {
            continue;
        }
        // Abandon the stuck worker and its session.
        let kind = st.busy_kind;
        if let Some(k) = kind {
            if !st.failed.contains(&k) {
                st.failed.push(k);
            }
        }
        st.generation += 1;
        st.busy_since = None;
        st.busy_kind = None;
        st.force_key = true;
        if st.pending.is_none() {
            st.pending = st.in_flight.take();
        }
        let generation = st.generation;
        drop(st);
        let label = kind.map(|k| shared.kinds[k].label).unwrap_or("encoder");
        shared.emit(EncoderEvent::Fallback(format!(
            "{label} did not return for {} ms; switching",
            shared.hang_ns / 1_000_000
        )));
        spawn_worker(shared.clone(), generation);
    }
}

struct Session {
    kind: usize,
    backend: Box<dyn EncoderBackend>,
    writer: AccessUnitWriter,
}

fn worker(shared: &Shared, generation: u64) {
    let mut session: Option<Session> = None;
    let mut raw: Vec<RawUnit> = Vec::new();
    let mut out = Vec::new();
    loop {
        let (frame, mut force, params, reopen, bitrate) = {
            let mut st = shared.lock();
            loop {
                if st.closed || st.generation != generation {
                    // A stuck worker that comes back late must not touch anything.
                    if st.generation != generation {
                        std::mem::forget(session.take());
                    }
                    return;
                }
                if st.pending.is_some() {
                    break;
                }
                st = shared
                    .wake
                    .wait_timeout(st, Duration::from_millis(200))
                    .map(|r| r.0)
                    .unwrap_or_else(|e| e.into_inner().0);
            }
            let frame = st.pending.take();
            st.in_flight = frame.clone();
            let force = std::mem::take(&mut st.force_key);
            let reopen = std::mem::take(&mut st.params_changed);
            let bitrate = std::mem::take(&mut st.bitrate_changed);
            (frame, force, st.params, reopen, bitrate)
        };
        let Some(frame) = frame else { continue };
        if reopen {
            session = None;
        }
        if session.is_none() {
            match open_next(shared, generation, &params) {
                Opened::Session(s) => {
                    session = Some(s);
                    force = true;
                }
                Opened::Nothing(why) => {
                    shared.emit(EncoderEvent::NoEncoder(why));
                    let mut st = shared.lock();
                    st.in_flight = None;
                    // Try the whole list again later.
                    st.failed.clear();
                    st.force_key = true;
                    drop(st);
                    thread::sleep(Duration::from_millis(500));
                    continue;
                }
                Opened::Abandoned => return,
            }
        }
        let Some(s) = session.as_mut() else { continue };
        if bitrate && !reopen {
            if let Err(e) = guarded(shared, generation, s.kind, || {
                s.backend.set_bitrate(params.bitrate_bps)
            }) {
                match e {
                    Guarded::Abandoned => {
                        std::mem::forget(session.take());
                        return;
                    }
                    Guarded::Err(e) => {
                        fail(shared, s.kind, &e, Some(frame));
                        session = None;
                        continue;
                    }
                }
            }
        }
        raw.clear();
        let result = guarded(shared, generation, s.kind, || {
            s.backend.encode(&frame, force || frame.key, &mut raw)
        });
        match result {
            Ok(()) => {
                shared.lock().in_flight = None;
                for unit in raw.drain(..) {
                    let info = s.writer.write(&unit.data, &mut out);
                    if !info.has_picture {
                        // Parameter sets alone: remembered by the writer, nothing to send.
                        continue;
                    }
                    shared.emit(EncoderEvent::Frame(EncodedFrame {
                        data: out.clone(),
                        key: info.key,
                        timestamp_ns: unit.timestamp_ns,
                        codec: s.writer.codec(),
                    }));
                }
            }
            Err(Guarded::Abandoned) => {
                std::mem::forget(session.take());
                return;
            }
            Err(Guarded::Err(e)) => {
                let kind = s.kind;
                session = None;
                fail(shared, kind, &e, Some(frame));
            }
        }
    }
}

enum Guarded {
    Abandoned,
    Err(BackendError),
}

/// Runs a backend call with the busy marker set, so the watchdog can see a hang. Returns
/// `Abandoned` when the watchdog gave up on this worker during the call.
fn guarded<T>(
    shared: &Shared,
    generation: u64,
    kind: usize,
    f: impl FnOnce() -> Result<T, BackendError>,
) -> Result<T, Guarded> {
    {
        let mut st = shared.lock();
        if st.generation != generation {
            return Err(Guarded::Abandoned);
        }
        st.busy_since = Some(now_ns());
        st.busy_kind = Some(kind);
    }
    let r = f();
    let mut st = shared.lock();
    if st.generation != generation {
        return Err(Guarded::Abandoned);
    }
    st.busy_since = None;
    st.busy_kind = None;
    r.map_err(Guarded::Err)
}

fn fail(shared: &Shared, kind: usize, e: &BackendError, retry: Option<Frame>) {
    {
        let mut st = shared.lock();
        if !st.failed.contains(&kind) {
            st.failed.push(kind);
        }
        st.force_key = true;
        st.in_flight = None;
        if st.pending.is_none() {
            st.pending = retry;
        }
    }
    shared.emit(EncoderEvent::Fallback(format!(
        "{}: {e}",
        shared.kinds[kind].label
    )));
}

enum Opened {
    Session(Session),
    Nothing(String),
    Abandoned,
}

fn open_next(shared: &Shared, generation: u64, params: &OpenParams) -> Opened {
    let mut last = String::from("no encoder");
    for (index, kind) in shared.kinds.iter().enumerate() {
        if shared.lock().failed.contains(&index) {
            continue;
        }
        match guarded(shared, generation, index, || (kind.open)(params)) {
            Ok(backend) => {
                let mut writer = AccessUnitWriter::new(params.codec());
                if let Some(h) = backend.sequence_header() {
                    writer.learn(&h);
                }
                shared.emit(EncoderEvent::Opened {
                    name: backend.name(),
                    hardware: backend.hardware(),
                });
                return Opened::Session(Session {
                    kind: index,
                    backend,
                    writer,
                });
            }
            Err(Guarded::Abandoned) => return Opened::Abandoned,
            Err(Guarded::Err(e)) => {
                last = format!("{}: {e}", kind.label);
                let mut st = shared.lock();
                if !st.failed.contains(&index) {
                    st.failed.push(index);
                }
            }
        }
    }
    Opened::Nothing(last)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{CpuFrame, Pixels};
    use crate::encode::profile::{CodecProfile, H264Profile};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc;
    use std::time::Instant;

    /// What a fake session does at a given call.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Fault {
        None,
        FailOpen,
        FailEncodeAt(u32),
        HangEncodeAt(u32, u64),
        FailBitrate,
    }

    struct Fake {
        name: &'static str,
        fault: Fault,
        calls: u32,
        hardware: bool,
    }

    const SPS: [u8; 4] = [0x67, 0x42, 0xe0, 0x1f];
    const PPS: [u8; 2] = [0x68, 0xce];

    impl EncoderBackend for Fake {
        fn name(&self) -> String {
            self.name.into()
        }
        fn hardware(&self) -> bool {
            self.hardware
        }
        fn encode(
            &mut self,
            frame: &Frame,
            force_idr: bool,
            out: &mut Vec<RawUnit>,
        ) -> Result<(), BackendError> {
            self.calls += 1;
            match self.fault {
                Fault::FailEncodeAt(n) if self.calls == n => {
                    return Err(BackendError::Failed("device removed".into()))
                }
                Fault::HangEncodeAt(n, ms) if self.calls == n => {
                    thread::sleep(Duration::from_millis(ms));
                }
                _ => {}
            }
            let mut data = Vec::new();
            // Parameter sets only on the first IDR, like most hardware encoders.
            if force_idr && self.calls == 1 {
                for n in [&SPS[..], &PPS[..]] {
                    data.extend_from_slice(&[0, 0, 0, 1]);
                    data.extend_from_slice(n);
                }
            }
            data.extend_from_slice(&[0, 0, 0, 1]);
            data.extend_from_slice(if force_idr {
                &[0x65, 0x88][..]
            } else {
                &[0x41, 0x9a][..]
            });
            // Tag the unit with the backend for the assertions.
            data.push(if self.hardware { 0xaa } else { 0xbb });
            out.push(RawUnit {
                data,
                timestamp_ns: frame.timestamp_ns,
            });
            Ok(())
        }
        fn set_bitrate(&mut self, _: u32) -> Result<(), BackendError> {
            if self.fault == Fault::FailBitrate {
                Err(BackendError::Failed("refused".into()))
            } else {
                Ok(())
            }
        }
    }

    fn kind(label: &'static str, hardware: bool, fault: Fault, opens: Arc<AtomicU32>) -> Kind {
        Kind {
            label,
            open: Arc::new(move |_| {
                opens.fetch_add(1, Ordering::SeqCst);
                if fault == Fault::FailOpen {
                    return Err(BackendError::Unavailable("no encoder".into()));
                }
                Ok(Box::new(Fake {
                    name: label,
                    fault,
                    calls: 0,
                    hardware,
                }) as Box<dyn EncoderBackend>)
            }),
        }
    }

    fn frame(n: i64) -> Frame {
        Frame {
            display_id: 1,
            timestamp_ns: n,
            key: false,
            width: 2,
            height: 2,
            pixels: Pixels::Cpu(CpuFrame {
                width: 2,
                height: 2,
                stride: 8,
                bytes: Arc::new(vec![0; 16]),
            }),
        }
    }

    fn params() -> OpenParams {
        OpenParams {
            width: 2,
            height: 2,
            fps: 30,
            bitrate_bps: 1_000_000,
            profile: CodecProfile::H264 {
                profile: H264Profile::Baseline,
                level_idc: 31,
            },
            adapter_luid: 0,
        }
    }

    fn start(kinds: Vec<Kind>, hang_ms: u64) -> (Supervisor, mpsc::Receiver<EncoderEvent>) {
        let (tx, rx) = mpsc::channel();
        let s = Supervisor::start(
            params(),
            kinds,
            Duration::from_millis(hang_ms),
            Box::new(move |e| {
                let _ = tx.send(e);
            }),
        );
        (s, rx)
    }

    /// Feeds frames 1..=n, waiting for each output, and returns the frames and other events.
    fn run(
        s: &Supervisor,
        rx: &mpsc::Receiver<EncoderEvent>,
        n: i64,
    ) -> (Vec<EncodedFrame>, Vec<EncoderEvent>) {
        let mut frames = Vec::new();
        let mut other = Vec::new();
        for i in 1..=n {
            s.submit(frame(i));
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(EncoderEvent::Frame(f)) => {
                        let done = f.timestamp_ns == i;
                        frames.push(f);
                        if done {
                            break;
                        }
                    }
                    Ok(e) => other.push(e),
                    Err(_) => panic!("no output for frame {i}; events {other:?}"),
                }
            }
        }
        (frames, other)
    }

    fn has_parameter_sets(f: &EncodedFrame) -> bool {
        let units = crate::annexb::nal_units(&f.data);
        units.iter().any(|u| u[0] & 0x1f == 7) && units.iter().any(|u| u[0] & 0x1f == 8)
    }

    fn tag(f: &EncodedFrame) -> u8 {
        *f.data.last().unwrap()
    }

    #[test]
    fn hardware_works_first_frame_is_idr_with_parameter_sets() {
        let opens = Arc::new(AtomicU32::new(0));
        let (s, rx) = start(
            vec![
                kind("hw", true, Fault::None, opens.clone()),
                kind("sw", false, Fault::None, opens.clone()),
            ],
            1000,
        );
        let (frames, other) = run(&s, &rx, 5);
        assert!(frames[0].key && has_parameter_sets(&frames[0]));
        assert!(frames[1..].iter().all(|f| !f.key && tag(f) == 0xaa));
        assert_eq!(
            other,
            vec![EncoderEvent::Opened {
                name: "hw".into(),
                hardware: true
            }]
        );
        s.request_key_frame();
        let (frames, _) = run(&s, &rx, 1);
        // The encoder put no parameter sets in this IDR; they were inserted.
        assert!(frames[0].key && has_parameter_sets(&frames[0]));
        s.stop();
    }

    #[test]
    fn hardware_open_failure_falls_back_to_software() {
        let opens = Arc::new(AtomicU32::new(0));
        let (s, rx) = start(
            vec![
                kind("hw", true, Fault::FailOpen, opens.clone()),
                kind("sw", false, Fault::None, opens.clone()),
            ],
            1000,
        );
        let (frames, other) = run(&s, &rx, 3);
        assert!(frames[0].key && has_parameter_sets(&frames[0]));
        assert!(frames.iter().all(|f| tag(f) == 0xbb));
        assert!(other.contains(&EncoderEvent::Opened {
            name: "sw".into(),
            hardware: false
        }));
        s.stop();
    }

    #[test]
    fn failure_while_running_keeps_every_frame_and_restarts_with_idr() {
        let opens = Arc::new(AtomicU32::new(0));
        let (s, rx) = start(
            vec![
                kind("hw", true, Fault::FailEncodeAt(3), opens.clone()),
                kind("sw", false, Fault::None, opens.clone()),
            ],
            1000,
        );
        let (frames, other) = run(&s, &rx, 6);
        let stamps: Vec<i64> = frames.iter().map(|f| f.timestamp_ns).collect();
        assert_eq!(
            stamps,
            vec![1, 2, 3, 4, 5, 6],
            "frame 3 was retried on the software encoder"
        );
        assert_eq!(tag(&frames[1]), 0xaa);
        assert!(frames[2].key && tag(&frames[2]) == 0xbb && has_parameter_sets(&frames[2]));
        assert!(other
            .iter()
            .any(|e| matches!(e, EncoderEvent::Fallback(t) if t.contains("device removed"))));
        s.stop();
    }

    #[test]
    fn hung_encoder_does_not_block_submit_and_is_replaced() {
        let opens = Arc::new(AtomicU32::new(0));
        let (s, rx) = start(
            vec![
                kind("hw", true, Fault::HangEncodeAt(2, 1500), opens.clone()),
                kind("sw", false, Fault::None, opens.clone()),
            ],
            300,
        );
        let (first, _) = run(&s, &rx, 1);
        assert_eq!(tag(&first[0]), 0xaa);
        let t = Instant::now();
        s.submit(frame(2));
        // Meanwhile capture keeps submitting without waiting.
        for i in 3..10 {
            let before = Instant::now();
            s.submit(frame(i));
            assert!(
                before.elapsed() < Duration::from_millis(20),
                "submit blocked"
            );
            thread::sleep(Duration::from_millis(30));
        }
        let mut got = Vec::new();
        let mut fallback = false;
        while t.elapsed() < Duration::from_secs(3) {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(EncoderEvent::Frame(f)) => got.push(f),
                Ok(EncoderEvent::Fallback(_)) => fallback = true,
                _ => {}
            }
        }
        assert!(fallback);
        assert!(!got.is_empty(), "software took over");
        assert!(
            got[0].key && tag(&got[0]) == 0xbb,
            "first output after the hang is a software IDR"
        );
        // The stuck call returned after 1.5 s; its late output must not appear.
        assert!(
            got.iter().all(|f| tag(f) == 0xbb),
            "late output of the abandoned encoder leaked"
        );
        s.stop();
    }

    #[test]
    fn refused_bitrate_change_falls_back() {
        let opens = Arc::new(AtomicU32::new(0));
        let (s, rx) = start(
            vec![
                kind("hw", true, Fault::FailBitrate, opens.clone()),
                kind("sw", false, Fault::None, opens.clone()),
            ],
            1000,
        );
        run(&s, &rx, 2);
        s.set_bitrate(2_000_000);
        let (frames, _) = run(&s, &rx, 1);
        assert!(frames[0].key && tag(&frames[0]) == 0xbb);
        s.stop();
    }

    #[test]
    fn nothing_opens_then_recovers() {
        let opens = Arc::new(AtomicU32::new(0));
        let available = Arc::new(AtomicU32::new(0));
        let a = available.clone();
        let o = opens.clone();
        let flaky = Kind {
            label: "flaky",
            open: Arc::new(move |_| {
                o.fetch_add(1, Ordering::SeqCst);
                if a.load(Ordering::SeqCst) == 0 {
                    Err(BackendError::Unavailable("not yet".into()))
                } else {
                    Ok(Box::new(Fake {
                        name: "flaky",
                        fault: Fault::None,
                        calls: 0,
                        hardware: false,
                    }) as Box<dyn EncoderBackend>)
                }
            }),
        };
        let (s, rx) = start(vec![flaky], 1000);
        s.submit(frame(1));
        let e = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(e, EncoderEvent::NoEncoder(_)), "{e:?}");
        available.store(1, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(600));
        let (frames, _) = run(&s, &rx, 1);
        assert!(frames[0].key);
        s.stop();
    }

    #[test]
    fn reconfigure_reopens_with_an_idr() {
        let opens = Arc::new(AtomicU32::new(0));
        let (s, rx) = start(vec![kind("hw", true, Fault::None, opens.clone())], 1000);
        run(&s, &rx, 2);
        let mut p = s.params();
        p.width = 4;
        s.reconfigure(p);
        let (frames, _) = run(&s, &rx, 1);
        assert!(frames[0].key);
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        s.stop();
    }
}
