//! Capture through the desktop portal (GNOME, KDE Plasma on Wayland), on the process's shared
//! portal session. PipeWire delivers a picture only when the screen changed, so an idle screen
//! costs nothing; the frame queue keeps the last picture for key frames. The cursor comes as
//! metadata and is drawn into the picture here, because the portal does not name its shape.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use polter_desktop::Output;
use polter_portal::{Capture, CaptureEvent, CursorUpdate, Session, Stream};

use super::convert::{blend_cursor, BufferPool, CursorSprite};
use super::source::{CaptureSource, Control, SourceEvents, SourceOptions, Worker};
use crate::clock::monotonic_host_ns;
use crate::error::MediaError;
use crate::pixel::PixelBuffer;
use crate::policy::CursorReport;

/// Longest sleep of the delivery thread between checks of the stop flag.
const IDLE_WAIT: Duration = Duration::from_millis(100);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Error for a portal failure; its text is meant for the user.
pub(crate) fn portal_error(e: polter_portal::Error) -> MediaError {
    MediaError::Message(e.to_string())
}

/// The shared stream showing `output`: same position and logical size; else the one at the
/// same position; else the only stream when there is one output.
pub(crate) fn pick_stream<'a>(
    streams: &'a [Stream],
    output: &Output,
    outputs: usize,
) -> Option<&'a Stream> {
    polter_portal::stream_for_monitor(
        streams,
        (output.x, output.y, output.width, output.height),
        outputs,
    )
}

#[derive(Default)]
struct CursorState {
    visible: bool,
    x: i32,
    y: i32,
    hotspot: (i32, i32),
    size: (usize, usize),
    argb: Vec<u32>,
}

#[derive(Default)]
struct Inbox {
    frame: Option<(Arc<Vec<u8>>, usize, usize, i64)>,
    resized: Option<(usize, usize)>,
    cursor: Option<CursorUpdate>,
    ended: Option<polter_portal::Error>,
}

struct Mailbox {
    inbox: Mutex<Inbox>,
    ready: Condvar,
}

struct PortalSource {
    worker: Worker,
    mailbox: Arc<Mailbox>,
    capture: Option<Capture>,
    /// Keeps the shared session open while this capture runs.
    _session: Arc<Session>,
}

impl CaptureSource for PortalSource {
    fn set_fps(&self, fps: i64) {
        self.worker.set_fps(fps);
        self.mailbox.ready.notify_all();
    }

    fn set_show_cursor(&self, show: bool) {
        self.worker.set_show_cursor(show);
    }

    fn stop(&mut self) {
        drop(self.capture.take());
        self.mailbox.ready.notify_all();
        self.worker.stop();
    }
}

impl Drop for PortalSource {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Starts capturing `output` through the shared portal session; opening the session may wait
/// for the user at the computer to approve it.
pub(crate) fn start(
    output: &Output,
    options: SourceOptions,
    events: Arc<dyn SourceEvents>,
) -> Result<Box<dyn CaptureSource>, MediaError> {
    let control = Control::new(options)?;
    let session = polter_portal::shared()
        .get_retrying()
        .map_err(portal_error)?;
    let outputs = polter_desktop::outputs_of(&polter_desktop::Desktop::Portal)
        .map(|list| list.len())
        .unwrap_or(1);
    let stream = pick_stream(session.streams(), output, outputs)
        .ok_or_else(|| {
            MediaError::Message(format!(
                "The screen {} was not shared when screen sharing was approved on the computer. \
                 Approve it again and include this screen.",
                output.name
            ))
        })?
        .id;
    let mailbox = Arc::new(Mailbox {
        inbox: Mutex::new(Inbox::default()),
        ready: Condvar::new(),
    });
    let sink_box = Arc::clone(&mailbox);
    let capture = session
        .capture(stream, move |event| {
            let mut inbox = lock(&sink_box.inbox);
            match event {
                CaptureEvent::Frame(f) => {
                    let (w, h) = (f.width as usize, f.height as usize);
                    inbox.frame = Some((Arc::new(f.bytes), w, h, f.timestamp_ns));
                }
                CaptureEvent::Resized { width, height, .. } => {
                    inbox.resized = Some((width as usize, height as usize));
                }
                CaptureEvent::Cursor(c) => {
                    // A shape is kept even when a later position update replaces this one.
                    let shape = c.shape.clone().or_else(|| {
                        inbox
                            .cursor
                            .as_mut()
                            .and_then(|previous| previous.shape.take())
                    });
                    inbox.cursor = Some(CursorUpdate { shape, ..c });
                }
                CaptureEvent::Ended(e) => inbox.ended = Some(e),
            }
            drop(inbox);
            sink_box.ready.notify_all();
        })
        .map_err(portal_error)?;
    let thread_box = Arc::clone(&mailbox);
    let thread_control = Arc::clone(&control);
    let worker = Worker::spawn("portal-capture", Arc::clone(&control), move || {
        deliver(&thread_control, &thread_box, &*events);
    })?;
    Ok(Box::new(PortalSource {
        worker,
        mailbox,
        capture: Some(capture),
        _session: session,
    }))
}

/// The delivery thread: hands the newest picture, with the cursor drawn in, to `events`, at
/// most at the frame rate. Cursor moves on a still screen redraw the last picture.
fn deliver(control: &Control, mailbox: &Mailbox, events: &dyn SourceEvents) {
    events.cursor(CursorReport::InVideo);
    let mut cursor = CursorState::default();
    let mut picture: Option<(Arc<Vec<u8>>, usize, usize)> = None;
    let mut size: Option<(usize, usize)> = None;
    let mut pool = BufferPool::default();
    let mut dirty: Option<i64> = None;
    let mut next_at = Instant::now();
    loop {
        if control.stopped() {
            return;
        }
        let wait = if dirty.is_some() {
            next_at
                .saturating_duration_since(Instant::now())
                .min(IDLE_WAIT)
        } else {
            IDLE_WAIT
        };
        let mut inbox = lock(&mailbox.inbox);
        let empty = inbox.frame.is_none()
            && inbox.cursor.is_none()
            && inbox.resized.is_none()
            && inbox.ended.is_none();
        if empty && !wait.is_zero() {
            inbox = mailbox
                .ready
                .wait_timeout(inbox, wait)
                .map(|(g, _)| g)
                .unwrap_or_else(|e| e.into_inner().0);
        }
        let taken = std::mem::take(&mut *inbox);
        drop(inbox);
        if control.stopped() {
            return;
        }
        if let Some(error) = taken.ended {
            events.failed(portal_error(error));
            return;
        }
        if let Some((w, h)) = taken.resized {
            if size != Some((w, h)) {
                size = Some((w, h));
                events.resized(w, h);
            }
        }
        if let Some((bytes, w, h, stamp)) = taken.frame {
            if size != Some((w, h)) {
                size = Some((w, h));
                events.resized(w, h);
            }
            picture = Some((bytes, w, h));
            dirty = Some(stamp);
        }
        if let Some(update) = taken.cursor {
            let moved = update.visible != cursor.visible
                || (update.visible && (update.x, update.y) != (cursor.x, cursor.y))
                || update.shape.is_some();
            cursor.visible = update.visible;
            cursor.x = update.x;
            cursor.y = update.y;
            if let Some(shape) = update.shape {
                cursor.hotspot = (shape.hotspot_x, shape.hotspot_y);
                cursor.size = (shape.width as usize, shape.height as usize);
                cursor.argb = shape
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|p| u32::from_le_bytes(*p))
                    .collect();
            }
            if moved && picture.is_some() && dirty.is_none() {
                dirty = Some(monotonic_host_ns());
            }
        }
        let Some(stamp) = dirty else {
            continue;
        };
        let now = Instant::now();
        if now < next_at {
            continue;
        }
        let Some((bytes, w, h)) = &picture else {
            dirty = None;
            continue;
        };
        dirty = None;
        next_at = now + control.frame_interval();
        let image = if cursor.visible && !cursor.argb.is_empty() {
            let mut storage = pool.take(bytes.len());
            if let Some(dst) = Arc::get_mut(&mut storage) {
                dst.copy_from_slice(bytes);
                blend_cursor(
                    dst,
                    *w,
                    *h,
                    w * 4,
                    &CursorSprite {
                        pixels: &cursor.argb,
                        width: cursor.size.0,
                        height: cursor.size.1,
                        left: i64::from(cursor.x - cursor.hotspot.0),
                        top: i64::from(cursor.y - cursor.hotspot.1),
                    },
                );
            }
            pool.keep(&storage);
            PixelBuffer::from_bgrx(*w, *h, w * 4, storage)
        } else {
            PixelBuffer::from_bgrx(*w, *h, w * 4, Arc::clone(bytes))
        };
        events.frame(image, stamp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(id: u32, x: i32, y: i32, w: u32, h: u32) -> Stream {
        Stream {
            id,
            name: format!("Screen {id}"),
            x,
            y,
            width: w,
            height: h,
            pixel_width: w,
            pixel_height: h,
        }
    }

    fn output(x: i32, y: i32, w: u32, h: u32) -> Output {
        Output {
            id: 7,
            name: "Meta-0".into(),
            x,
            y,
            width: w,
            height: h,
            pixel_width: w,
            pixel_height: h,
            refresh_mhz: 60_000,
            primary: true,
        }
    }

    #[test]
    fn streams_match_outputs_by_geometry() {
        let streams = [stream(40, 0, 0, 1920, 1080), stream(41, 1920, 0, 1280, 720)];
        assert_eq!(
            pick_stream(&streams, &output(1920, 0, 1280, 720), 2).map(|s| s.id),
            Some(41)
        );
        assert_eq!(
            pick_stream(&streams, &output(0, 0, 1920, 1080), 2).map(|s| s.id),
            Some(40)
        );
        // A scale change leaves the position: still the same monitor.
        assert_eq!(
            pick_stream(&streams, &output(1920, 0, 640, 360), 2).map(|s| s.id),
            Some(41)
        );
        assert_eq!(pick_stream(&streams, &output(0, 1080, 800, 600), 2), None);
        // One stream and one output: they are the same monitor even if the sizes disagree.
        let one = [stream(50, 0, 0, 0, 0)];
        assert_eq!(
            pick_stream(&one, &output(10, 10, 800, 600), 1).map(|s| s.id),
            Some(50)
        );
        assert_eq!(pick_stream(&one, &output(10, 10, 800, 600), 2), None);
    }
}
