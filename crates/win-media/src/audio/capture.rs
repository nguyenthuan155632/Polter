//! WASAPI loopback capture of the default render device on a dedicated thread.
//!
//! The audio engine is asked for 48 kHz stereo Int16 directly; when it refuses, the mix format
//! is captured and converted here. Loopback delivers nothing while no application plays, so
//! after a short gap the thread fills silence on the wall clock: the PCM stream (and so the
//! Opus packet timeline) stays continuous. A change of default device, or an invalidated one,
//! reopens the stream; a missing device only means silence until one appears.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_INVALIDATED,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};

use super::convert::{Converter, InputFormat};
use super::silence::SilenceFill;
use super::{AudioError, CaptureStatus};
use crate::clock::now_ns;

type PcmCallback = Box<dyn FnMut(&[i16]) + Send>;

/// Poll interval of the capture loop.
const POLL: Duration = Duration::from_millis(5);
/// How often the default device is compared with the open one.
const DEVICE_CHECK_NS: i64 = 1_000_000_000;
/// Wait before reopening after a failure.
const RETRY: Duration = Duration::from_millis(1000);
/// Requested engine buffer, in 100 ns units (200 ms).
const BUFFER_100NS: i64 = 2_000_000;

/// Running loopback capture. Dropping it stops the thread.
pub struct SystemAudioCapture {
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<CaptureStatus>>,
    thread: Option<JoinHandle<()>>,
}

impl SystemAudioCapture {
    /// Starts capture; `deliver` receives 48 kHz stereo interleaved Int16 on the capture
    /// thread. Failures are retried in the background.
    pub fn start(deliver: PcmCallback) -> SystemAudioCapture {
        Self::spawn(deliver, None)
    }

    /// Like `start`, but waits for the first open and returns its error.
    pub fn try_start(deliver: PcmCallback) -> Result<SystemAudioCapture, AudioError> {
        let (tx, rx) = mpsc::channel();
        let capture = Self::spawn(deliver, Some(tx));
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(capture),
            Ok(Err(e)) => {
                capture.stop();
                Err(e)
            }
            Err(_) => {
                capture.stop();
                Err(AudioError::Wasapi(
                    "opening the loopback stream timed out".into(),
                ))
            }
        }
    }

    fn spawn(
        deliver: PcmCallback,
        first: Option<mpsc::Sender<Result<(), AudioError>>>,
    ) -> SystemAudioCapture {
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(CaptureStatus::Starting));
        let (flag, shared) = (stop.clone(), status.clone());
        let thread = thread::Builder::new()
            .name("system-audio".into())
            .spawn(move || run(&flag, &shared, deliver, first))
            .ok();
        SystemAudioCapture {
            stop,
            status,
            thread,
        }
    }

    /// Current state.
    pub fn status(&self) -> CaptureStatus {
        self.status
            .lock()
            .map(|s| s.clone())
            .unwrap_or(CaptureStatus::Stopped)
    }

    /// Stops the thread and waits for it.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for SystemAudioCapture {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn hr_text(step: &str, e: &windows::core::Error) -> String {
    format!("{step} failed (HRESULT 0x{:08X})", e.code().0 as u32)
}

struct Stream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    device_id: String,
    converter: Option<Converter>,
    frame_bytes: usize,
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: live client; stopping a stopped client is harmless.
        let _ = unsafe { self.client.Stop() };
    }
}

fn device_id(device: &IMMDevice) -> String {
    // SAFETY: live device; the returned string is freed below.
    match unsafe { device.GetId() } {
        Ok(p) => {
            // SAFETY: GetId returns a NUL-terminated string from CoTaskMemAlloc.
            let s = unsafe { p.to_string() }.unwrap_or_default();
            // SAFETY: allocated by COM, freed once.
            unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
            s
        }
        Err(_) => String::new(),
    }
}

fn default_device(enumerator: &IMMDeviceEnumerator) -> Option<IMMDevice> {
    // SAFETY: live enumerator.
    unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }.ok()
}

/// Reads the sample layout of a mix format.
///
/// # Safety
/// `fmt` must point to a valid `WAVEFORMATEX`, followed by `cbSize` more bytes.
pub(crate) unsafe fn input_format(fmt: *const WAVEFORMATEX) -> Option<InputFormat> {
    // SAFETY: the caller guarantees a valid header; unaligned because the struct is packed.
    let base = unsafe { std::ptr::read_unaligned(fmt) };
    // Only the extensible part (22 bytes) is read, whatever cbSize claims beyond it.
    let len = std::mem::size_of::<WAVEFORMATEX>() + usize::from(base.cbSize.min(22));
    // SAFETY: the header and its cbSize extra bytes are readable, per the caller.
    let bytes = unsafe { std::slice::from_raw_parts(fmt.cast::<u8>(), len) };
    InputFormat::parse_wave_format(bytes)
}

fn open(enumerator: &IMMDeviceEnumerator) -> Result<Stream, AudioError> {
    let device = default_device(enumerator).ok_or(AudioError::NoDevice)?;
    let device_id = device_id(&device);
    let open_client = || -> Result<IAudioClient, AudioError> {
        // SAFETY: live device; IAudioClient is a valid interface to activate.
        unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None) }
            .map_err(|e| AudioError::Wasapi(hr_text("activating the audio client", &e)))
    };
    let target = WAVEFORMATEX {
        wFormatTag: 1,
        nChannels: 2,
        nSamplesPerSec: 48_000,
        nAvgBytesPerSec: 192_000,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    let client = open_client()?;
    // SAFETY: live client and a valid format; loopback on a render endpoint.
    let direct = unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            BUFFER_100NS,
            0,
            &target,
            None,
        )
    };
    let (client, converter, frame_bytes) = match direct {
        Ok(()) => (client, None, 4usize),
        Err(_) => {
            // A client cannot be initialised twice; take a fresh one for the mix format.
            let client = open_client()?;
            // SAFETY: live client.
            let mix = unsafe { client.GetMixFormat() }
                .map_err(|e| AudioError::Wasapi(hr_text("reading the mix format", &e)))?;
            // SAFETY: GetMixFormat returns a valid format, freed below.
            let format = unsafe { input_format(mix) };
            // SAFETY: as above.
            let init = unsafe {
                client.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK,
                    BUFFER_100NS,
                    0,
                    mix,
                    None,
                )
            };
            // SAFETY: allocated by COM, freed once.
            unsafe { CoTaskMemFree(Some(mix as *const _)) };
            init.map_err(|e| AudioError::Wasapi(hr_text("opening loopback", &e)))?;
            let format = format.ok_or_else(|| {
                AudioError::Wasapi("the mix format has an unsupported sample type".into())
            })?;
            let bytes = format.frame_bytes();
            (client, Some(Converter::new(format)), bytes)
        }
    };
    // SAFETY: initialised client.
    let capture: IAudioCaptureClient = unsafe { client.GetService() }
        .map_err(|e| AudioError::Wasapi(hr_text("getting the capture service", &e)))?;
    // SAFETY: initialised client.
    unsafe { client.Start() }.map_err(|e| AudioError::Wasapi(hr_text("starting loopback", &e)))?;
    Ok(Stream {
        client,
        capture,
        device_id,
        converter,
        frame_bytes,
    })
}

/// Drains every pending packet. `Err` means the stream must be reopened.
fn drain(
    stream: &mut Stream,
    pcm: &mut Vec<i16>,
    deliver: &mut PcmCallback,
) -> Result<bool, windows::core::Error> {
    let mut got = false;
    loop {
        // SAFETY: live capture client.
        let size = unsafe { stream.capture.GetNextPacketSize() }?;
        if size == 0 {
            return Ok(got);
        }
        let mut data: *mut u8 = std::ptr::null_mut();
        let mut frames = 0u32;
        let mut flags = 0u32;
        // SAFETY: valid out pointers; the buffer stays valid until ReleaseBuffer.
        unsafe {
            stream
                .capture
                .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
        }?;
        let silent = flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null();
        let len = frames as usize * stream.frame_bytes;
        let bytes: &[u8] = if silent {
            &[]
        } else {
            // SAFETY: WASAPI guarantees `frames` frames of the stream format at `data`.
            unsafe { std::slice::from_raw_parts(data, len) }
        };
        pcm.clear();
        match &mut stream.converter {
            Some(c) => c.push(bytes, frames as usize, silent, pcm),
            None if silent => pcm.resize(frames as usize * 2, 0),
            None => pcm.extend(
                bytes
                    .chunks_exact(2)
                    .map(|b| i16::from_le_bytes([b[0], b[1]])),
            ),
        }
        // SAFETY: releases exactly the frames obtained above.
        unsafe { stream.capture.ReleaseBuffer(frames) }?;
        if !pcm.is_empty() {
            deliver(pcm);
        }
        got = true;
    }
}

fn set(status: &Mutex<CaptureStatus>, value: CaptureStatus) {
    if let Ok(mut s) = status.lock() {
        *s = value;
    }
}

fn run(
    stop: &AtomicBool,
    status: &Mutex<CaptureStatus>,
    mut deliver: PcmCallback,
    mut first: Option<mpsc::Sender<Result<(), AudioError>>>,
) {
    // SAFETY: initialises COM for this thread; balanced below.
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    // SAFETY: COM is initialised on this thread.
    let enumerator: Result<IMMDeviceEnumerator, _> =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) };
    let mut pcm = Vec::with_capacity(4096);
    let mut silence = SilenceFill::new(now_ns());
    match enumerator {
        Err(e) => {
            let err = AudioError::Wasapi(hr_text("creating the device enumerator", &e));
            set(status, CaptureStatus::Failed(err.to_string()));
            if let Some(tx) = first.take() {
                let _ = tx.send(Err(err));
            }
        }
        Ok(enumerator) => {
            while !stop.load(Ordering::Acquire) {
                let mut stream = match open(&enumerator) {
                    Ok(s) => {
                        set(
                            status,
                            CaptureStatus::Running {
                                device: s.device_id.clone(),
                                engine_converts: s.converter.is_none(),
                            },
                        );
                        if let Some(tx) = first.take() {
                            let _ = tx.send(Ok(()));
                        }
                        s
                    }
                    Err(e) => {
                        set(
                            status,
                            if e == AudioError::NoDevice {
                                CaptureStatus::NoDevice
                            } else {
                                CaptureStatus::Failed(e.to_string())
                            },
                        );
                        if let Some(tx) = first.take() {
                            let _ = tx.send(Err(e));
                        }
                        // Keep the PCM clock running while there is nothing to capture.
                        wait_with_silence(stop, &mut silence, &mut pcm, &mut deliver, RETRY);
                        continue;
                    }
                };
                let mut next_check = now_ns() + DEVICE_CHECK_NS;
                while !stop.load(Ordering::Acquire) {
                    match drain(&mut stream, &mut pcm, &mut deliver) {
                        Ok(true) => silence.data(now_ns()),
                        Ok(false) => emit_silence(&mut silence, &mut pcm, &mut deliver),
                        Err(e) => {
                            let reason = if e.code() == AUDCLNT_E_DEVICE_INVALIDATED {
                                "device removed".to_string()
                            } else {
                                hr_text("reading loopback", &e)
                            };
                            set(status, CaptureStatus::Failed(reason));
                            break;
                        }
                    }
                    let now = now_ns();
                    if now >= next_check {
                        next_check = now + DEVICE_CHECK_NS;
                        let current = default_device(&enumerator).map(|d| device_id(&d));
                        if current.as_deref() != Some(stream.device_id.as_str()) {
                            break;
                        }
                    }
                    thread::sleep(POLL);
                }
            }
        }
    }
    set(status, CaptureStatus::Stopped);
    if com {
        // SAFETY: balances the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
}

fn emit_silence(silence: &mut SilenceFill, pcm: &mut Vec<i16>, deliver: &mut PcmCallback) {
    let frames = silence.due(now_ns());
    if frames > 0 {
        pcm.clear();
        pcm.resize(frames * 2, 0);
        deliver(pcm);
    }
}

fn wait_with_silence(
    stop: &AtomicBool,
    silence: &mut SilenceFill,
    pcm: &mut Vec<i16>,
    deliver: &mut PcmCallback,
    total: Duration,
) {
    let end = now_ns() + total.as_nanos() as i64;
    while !stop.load(Ordering::Acquire) && now_ns() < end {
        emit_silence(silence, pcm, deliver);
        thread::sleep(Duration::from_millis(10));
    }
}
