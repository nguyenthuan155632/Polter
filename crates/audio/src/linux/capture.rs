//! System audio capture: the monitor of the default sink, 48 kHz stereo s16 in 10 ms
//! fragments, read on a dedicated thread. The thread follows a change of the default sink and
//! reconnects when the sound server goes away and comes back.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::pulse::{self, Control, Record};
use crate::AudioError;

type PcmCallback = Box<dyn FnMut(&[i16]) + Send>;

/// Frames per read: 10 ms at 48 kHz.
const READ_FRAMES: usize = 480;
/// How often the default sink is checked.
const SINK_CHECK: Duration = Duration::from_secs(1);
/// Wait between reconnection attempts.
const RETRY: Duration = Duration::from_secs(1);
/// Bound on connecting to the server.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// Bound on one default-sink query.
const QUERY_TIMEOUT: Duration = Duration::from_millis(300);
/// How long `stop` waits for the thread before leaving it to finish on its own.
const STOP_WAIT: Duration = Duration::from_millis(500);

/// Running system audio capture; dropping it without `stop` also stops it.
pub struct SystemAudioCapture {
    stop: Arc<AtomicBool>,
    exited: Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl SystemAudioCapture {
    /// Starts capture in the background; `deliver_pcm` receives 48 kHz stereo interleaved Int16
    /// PCM on the capture thread. A missing library or server only means no sound: the thread
    /// keeps retrying the server, and exits at once when the libraries are missing.
    pub fn start(deliver_pcm: PcmCallback) -> Self {
        if let Err(error) = pulse::available() {
            eprintln!("System audio off: {error}");
        }
        Self::spawn(deliver_pcm, None)
    }

    /// Like `start`, but waits for the first connection and returns its error, so a caller
    /// can tell "no sound" apart from "sound". Later failures are retried in the background.
    pub fn try_start(deliver_pcm: PcmCallback) -> Result<Self, AudioError> {
        pulse::available()?;
        let (tx, rx) = mpsc::channel();
        let capture = Self::spawn(deliver_pcm, Some(tx));
        match rx.recv_timeout(CONNECT_TIMEOUT * 3) {
            Ok(Ok(())) => Ok(capture),
            Ok(Err(error)) => {
                capture.stop();
                Err(error)
            }
            Err(_) => {
                capture.stop();
                Err(AudioError::NoServer(0))
            }
        }
    }

    fn spawn(deliver_pcm: PcmCallback, first: Option<Sender<Result<(), AudioError>>>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (exit_tx, exited) = mpsc::channel();
        let flag = stop.clone();
        let thread = thread::Builder::new()
            .name("system-audio".into())
            .spawn(move || {
                run(&flag, deliver_pcm, first);
                let _ = exit_tx.send(());
            })
            .ok();
        Self {
            stop,
            exited,
            thread,
        }
    }

    /// Stops capture. Waits briefly for the thread; a server that does not answer cannot hold
    /// the caller longer than that, the thread then exits after its current read.
    pub fn stop(mut self) {
        self.halt();
    }

    fn halt(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let Some(thread) = self.thread.take() else {
            return;
        };
        match self.exited.recv_timeout(STOP_WAIT) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                let _ = thread.join();
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

impl Drop for SystemAudioCapture {
    fn drop(&mut self) {
        self.halt();
    }
}

/// Sleeps up to `total`, returning early (true) when stop was asked.
fn stopped_during(stop: &AtomicBool, total: Duration) -> bool {
    let end = Instant::now() + total;
    while Instant::now() < end {
        if stop.load(Ordering::SeqCst) {
            return true;
        }
        thread::sleep(Duration::from_millis(20));
    }
    stop.load(Ordering::SeqCst)
}

/// Connects the control channel and the record stream on the current default sink's monitor.
fn open() -> Result<(Control, Record, Option<String>), AudioError> {
    let control = Control::connect(CONNECT_TIMEOUT)?;
    let sink = control.default_sink(CONNECT_TIMEOUT)?;
    let device = match &sink {
        Some(name) => format!("{name}.monitor"),
        None => "@DEFAULT_MONITOR@".to_string(),
    };
    let fragment = (READ_FRAMES * 2 * size_of::<i16>()) as u32;
    let record = match Record::open(&device, fragment) {
        Ok(record) => record,
        // A server whose sink monitor is not named "<sink>.monitor" still knows the alias.
        Err(_) if sink.is_some() => Record::open("@DEFAULT_MONITOR@", fragment)?,
        Err(error) => return Err(error),
    };
    Ok((control, record, sink))
}

fn run(
    stop: &AtomicBool,
    mut deliver_pcm: PcmCallback,
    mut first: Option<Sender<Result<(), AudioError>>>,
) {
    let mut last_error: Option<AudioError> = None;
    let mut buf = vec![0i16; READ_FRAMES * 2];
    while !stop.load(Ordering::SeqCst) {
        let (control, mut record, sink) = match open() {
            Ok(opened) => opened,
            Err(error) => {
                if let Some(tx) = first.take() {
                    let _ = tx.send(Err(error));
                    return;
                }
                if matches!(error, AudioError::MissingLibrary(_)) {
                    return;
                }
                if last_error != Some(error) {
                    eprintln!("System audio unavailable, retrying: {error}");
                    last_error = Some(error);
                }
                if stopped_during(stop, RETRY) {
                    return;
                }
                continue;
            }
        };
        if let Some(tx) = first.take() {
            let _ = tx.send(Ok(()));
        }
        if last_error.take().is_some() {
            eprintln!("System audio capture reconnected");
        }
        let mut next_check = Instant::now() + SINK_CHECK;
        while !stop.load(Ordering::SeqCst) {
            if let Err(error) = record.read(&mut buf) {
                eprintln!("System audio stream ended: {error}");
                break;
            }
            if stop.load(Ordering::SeqCst) {
                return;
            }
            deliver_pcm(&buf);
            if Instant::now() >= next_check {
                next_check = Instant::now() + SINK_CHECK;
                match control.default_sink(QUERY_TIMEOUT) {
                    Ok(now) if now == sink => {}
                    Ok(now) => {
                        eprintln!(
                            "System audio follows the new default sink {}",
                            now.as_deref().unwrap_or("(none)")
                        );
                        break;
                    }
                    Err(error) => {
                        eprintln!("System audio server lost: {error}");
                        break;
                    }
                }
            }
        }
    }
}
