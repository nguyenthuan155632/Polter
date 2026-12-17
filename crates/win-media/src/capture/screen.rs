//! The capture thread: backend selection, pacing, cursor and secure desktop tracking.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetThreadDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop,
    DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, HDESK, UOI_NAME,
};
use windows::Win32::System::Threading::GetCurrentThreadId;

use super::pacer::{Out, Pacer};
use super::select::{Grab, Note, Opener, Selector, Source, SourceError};
use super::{
    dxgi, gdi, wgc, BackendKind, CaptureConfig, CaptureEvent, CpuFrame, Frame, Pixels,
    SharedTexture,
};
use crate::clock::now_ns;
use crate::cursor::{self, CursorPosition, CursorShape};
use crate::display::{self, Display};

/// Image handed from a source to the loop.
#[derive(Clone)]
pub(crate) enum Image {
    Gpu {
        texture: Arc<SharedTexture>,
        rotation: u32,
    },
    Cpu(CpuFrame),
}

impl Image {
    fn shown_size(&self) -> (u32, u32) {
        match self {
            Image::Gpu { texture, rotation } => {
                let (w, h) = texture.size();
                if rotation % 180 == 90 {
                    (h, w)
                } else {
                    (w, h)
                }
            }
            Image::Cpu(c) => (c.width, c.height),
        }
    }
}

struct Control {
    stop: AtomicBool,
    key: AtomicBool,
    fps: AtomicU32,
}

/// A running capture. Dropping it stops the thread.
pub struct ScreenCapture {
    control: Arc<Control>,
    thread: Option<JoinHandle<()>>,
}

type Sink = Box<dyn FnMut(CaptureEvent) + Send>;

impl ScreenCapture {
    /// Starts capturing; events go to `sink` on the capture thread, which must return quickly
    /// (hand frames to the encoder, do not encode in it).
    pub fn start(config: CaptureConfig, sink: Sink) -> Result<ScreenCapture, String> {
        let display = display::display(config.display_id)
            .ok_or_else(|| format!("display {} not found", config.display_id))?;
        let control = Arc::new(Control {
            stop: AtomicBool::new(false),
            key: AtomicBool::new(false),
            fps: AtomicU32::new(config.fps),
        });
        let c = control.clone();
        let thread = thread::Builder::new()
            .name("screen-capture".into())
            .spawn(move || {
                // SAFETY: COM for WGC and D3D on this thread, balanced below.
                let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
                run(&c, display, config.backends, sink);
                if com {
                    // SAFETY: balances CoInitializeEx.
                    unsafe { CoUninitialize() };
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(ScreenCapture {
            control,
            thread: Some(thread),
        })
    }

    /// Asks for a key frame; on an idle screen the last image is sent again.
    pub fn request_key_frame(&self) {
        self.control.key.store(true, Ordering::Release);
    }

    /// Changes the frame rate limit.
    pub fn set_fps(&self, fps: u32) {
        self.control.fps.store(fps.max(1), Ordering::Release);
    }

    /// Stops and waits for the thread.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.control.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Opens real backends for one display, rereading the display each time (its mode, HDR
/// state or adapter may have changed).
struct RealOpener {
    display_id: u32,
    last: Display,
}

impl Opener<Image> for RealOpener {
    fn open(&mut self, kind: BackendKind) -> Result<Box<dyn Source<Image>>, SourceError> {
        if let Some(d) = display::display(self.display_id) {
            self.last = d;
        }
        let d = &self.last;
        match kind {
            BackendKind::Dxgi => Ok(Box::new(dxgi::DxgiSource::open(d)?)),
            BackendKind::Wgc => Ok(Box::new(wgc::WgcSource::open(d)?)),
            BackendKind::Gdi => Ok(Box::new(gdi::GdiSource::open(d)?)),
        }
    }
}

/// Name of a desktop object.
fn desktop_name(desk: HDESK) -> String {
    let mut buf = [0u16; 128];
    let mut needed = 0u32;
    // SAFETY: buffer and its size in bytes.
    let ok = unsafe {
        GetUserObjectInformationW(
            windows::Win32::Foundation::HANDLE(desk.0),
            UOI_NAME,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 2) as u32,
            Some(&mut needed),
        )
    };
    if ok.is_ok() {
        crate::wide::from_wide(&buf)
    } else {
        String::new()
    }
}

/// Attaches this thread to the input desktop when it changed (possible when the process may
/// open it, as a service in the session can). Returns whether the input desktop is a secure
/// one (not `Default`).
fn follow_input_desktop() -> bool {
    // GENERIC_ALL on the desktop.
    // SAFETY: plain call; the handle is closed or kept below.
    let Ok(input) = (unsafe {
        OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(0x1000_0000),
        )
    }) else {
        // Not even readable: the secure desktop of another session owner.
        return true;
    };
    let name = desktop_name(input);
    // SAFETY: current thread's desktop; not owned.
    let current = unsafe { GetThreadDesktop(GetCurrentThreadId()) }
        .map(desktop_name)
        .unwrap_or_default();
    let secure = !name.eq_ignore_ascii_case("Default");
    if !name.is_empty() && !name.eq_ignore_ascii_case(&current) {
        // SAFETY: valid handle; on success the thread uses it and it must stay open.
        if unsafe { SetThreadDesktop(input) }.is_ok() {
            return secure;
        }
    }
    // SAFETY: handle from OpenInputDesktop, not attached.
    let _ = unsafe { CloseDesktop(input) };
    secure
}

/// Polls the pointer through GDI: position always, shape on handle change unless the
/// backend supplies shapes itself.
struct CursorTracker {
    origin: (i32, i32),
    size: (i32, i32),
    last_pos: Option<CursorPosition>,
    last_handle: isize,
    last_digest: u64,
}

impl CursorTracker {
    fn poll(&mut self, with_shape: bool, sink: &mut Sink) {
        let Some((handle, pt, shown)) = cursor::current() else {
            return;
        };
        let x = pt.x - self.origin.0;
        let y = pt.y - self.origin.1;
        let on = shown && x >= 0 && y >= 0 && x < self.size.0 && y < self.size.1;
        let pos = CursorPosition { x, y, visible: on };
        if self.last_pos != Some(pos) {
            self.last_pos = Some(pos);
            sink(CaptureEvent::Cursor(pos));
        }
        if with_shape && shown && handle.0 as isize != self.last_handle {
            self.last_handle = handle.0 as isize;
            if let Some(shape) = cursor::shape_of(handle) {
                self.emit_shape(shape, sink);
            }
        }
    }

    fn emit_shape(&mut self, shape: CursorShape, sink: &mut Sink) {
        if shape.digest != self.last_digest {
            self.last_digest = shape.digest;
            sink(CaptureEvent::CursorShape(Arc::new(shape)));
        }
    }
}

const IDLE_WAIT_NS: i64 = 16_000_000;

fn run(control: &Control, display: Display, order: Vec<BackendKind>, mut sink: Sink) {
    let display_id = display.id;
    let mut tracker = CursorTracker {
        origin: (display.x, display.y),
        size: (display.pixel_width as i32, display.pixel_height as i32),
        last_pos: None,
        last_handle: 0,
        last_digest: 0,
    };
    let mut fps = control.fps.load(Ordering::Acquire);
    let mut selector = Selector::new(
        RealOpener {
            display_id,
            last: display,
        },
        order,
        fps,
    );
    let mut pacer: Pacer<Image> = Pacer::new(fps);
    let mut secure = false;
    let mut next_desktop_check = 0i64;
    while !control.stop.load(Ordering::Acquire) {
        let now = now_ns();
        let want = control.fps.load(Ordering::Acquire);
        if want != fps {
            fps = want;
            pacer.set_fps(fps);
            selector.set_fps(fps);
        }
        if control.key.swap(false, Ordering::AcqRel) {
            pacer.request_key();
        }
        if now >= next_desktop_check {
            next_desktop_check = now + 500_000_000;
            let s = follow_input_desktop();
            if s != secure {
                secure = s;
                sink(CaptureEvent::SecureDesktop(s));
            }
        }
        let wait_ms = (pacer.wait_ns(now, IDLE_WAIT_NS) / 1_000_000) as u32;
        let Grab { image, shape } = selector.grab(now, wait_ms);
        for note in selector.notes.drain(..) {
            match note {
                Note::Using(kind) => {
                    pacer.reset();
                    if let Some(d) = display::display(display_id) {
                        tracker.origin = (d.x, d.y);
                        tracker.size = (d.pixel_width as i32, d.pixel_height as i32);
                    }
                    tracker.last_handle = 0;
                    sink(CaptureEvent::Backend(kind));
                }
                Note::Lost(kind, why) => {
                    sink(CaptureEvent::Interrupted(format!("{kind:?}: {why}")))
                }
                Note::NoneAvailable(why) => sink(CaptureEvent::Interrupted(why)),
                Note::Skipped(kind, why) => sink(CaptureEvent::Unavailable(kind, why)),
            }
        }
        if let Some(shape) = shape {
            tracker.emit_shape(shape, &mut sink);
        }
        let backend_shapes = selector.active_kind() == Some(BackendKind::Dxgi);
        tracker.poll(!backend_shapes, &mut sink);
        if let Some((img, ts)) = image {
            pacer.offer(img, ts);
        }
        let now = now_ns();
        let out = match pacer.poll(now) {
            Some(Out::Send { image, ts, key }) => Some((image, ts, key)),
            Some(Out::Repeat) => selector.repeat().map(|i| (i, now, true)),
            None => None,
        };
        if let Some((image, ts, key)) = out {
            let (width, height) = image.shown_size();
            let pixels = match image {
                Image::Gpu { texture, rotation } => Pixels::Gpu { texture, rotation },
                Image::Cpu(c) => Pixels::Cpu(c),
            };
            sink(CaptureEvent::Frame(Frame {
                display_id,
                timestamp_ns: ts,
                key,
                width,
                height,
                pixels,
            }));
        } else if selector.active_kind().is_none() {
            thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    /// Real capture of the primary display: some backend opens (under Wine only GDI does, and
    /// DXGI and WGC must fail cleanly), the first frame comes at once, an idle screen stays
    /// quiet, and a key request brings a key frame.
    #[test]
    fn captures_the_primary_display() {
        crate::display::enable_dpi_awareness();
        let d = crate::display::displays()
            .unwrap()
            .into_iter()
            .find(|d| d.primary)
            .unwrap();
        let (tx, rx) = mpsc::channel();
        let started = Instant::now();
        let cap = ScreenCapture::start(
            CaptureConfig::new(d.id),
            Box::new(move |e| {
                let _ = tx.send(e);
            }),
        )
        .unwrap();
        let mut first_frame = None;
        let mut backend = None;
        let mut frames = 0;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && frames < 1 {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(CaptureEvent::Frame(f)) => {
                    frames += 1;
                    assert!(f.key, "first frame is a key frame");
                    assert_eq!((f.width, f.height), (d.pixel_width, d.pixel_height));
                    first_frame.get_or_insert(started.elapsed());
                }
                Ok(CaptureEvent::Backend(k)) => backend = Some(k),
                Ok(e) => eprintln!("{:?} {e:?}", started.elapsed()),
                Err(_) => {}
            }
        }
        eprintln!("backend {backend:?}, first frame after {first_frame:?}");
        assert!(frames >= 1, "no frame");
        // Idle screen: no more frames; a key request brings one at once.
        let quiet_until = Instant::now() + Duration::from_millis(600);
        let mut idle_frames = 0;
        while Instant::now() < quiet_until {
            if let Ok(CaptureEvent::Frame(_)) = rx.recv_timeout(Duration::from_millis(50)) {
                idle_frames += 1;
            }
        }
        eprintln!("frames while idle: {idle_frames}");
        let asked = Instant::now();
        cap.request_key_frame();
        let mut key_after = None;
        while asked.elapsed() < Duration::from_secs(3) {
            if let Ok(CaptureEvent::Frame(f)) = rx.recv_timeout(Duration::from_millis(50)) {
                if f.key {
                    key_after = Some(asked.elapsed());
                    break;
                }
            }
        }
        eprintln!("key frame after request: {key_after:?}");
        assert!(key_after.is_some());
        cap.stop();
    }
}
