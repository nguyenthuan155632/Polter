//! Capture through the desktop portal (GNOME, KDE Plasma on Wayland), on the process's shared
//! portal session. PipeWire delivers a picture only when the screen changed, so an idle screen
//! costs nothing; the frame queue keeps the last picture for key frames. The cursor comes as
//! metadata: its picture goes to the viewer, which draws it as its own cursor, and it is drawn
//! into the video only when the viewer asks for that or the picture is too large for a viewer
//! cursor. Frames carry the compositor's presentation time when it is on our clock.
//! A virtual display GNOME or KDE made for this host is not part of the portal session: its
//! pictures come from the stream that keeps it alive (`polter_portal::mutter`,
//! `polter_portal::kwin`).

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use polter_desktop::Output;
use polter_portal::mutter::{Viewer, VirtualMonitor};
use polter_portal::{Capture, CaptureEvent, CursorUpdate, Session, Stream};

use super::clock::FrameStamps;
use super::convert::{blend_cursor, BufferPool, CursorSprite};
use super::cursor::{cursor_image, picture_scale};
use super::source::{CaptureSource, Control, SourceEvents, SourceOptions, Worker};
use crate::clock::monotonic_host_ns;
use crate::error::MediaError;
use crate::pixel::PixelBuffer;
use crate::policy::{CursorImage, CursorReport, CURSOR_SCALE_ONE};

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

/// The cursor's picture: drawn into the video, or sent to the viewer.
#[derive(Clone)]
struct Sprite {
    hotspot: (i32, i32),
    size: (usize, usize),
    argb: Arc<Vec<u32>>,
    /// The picture for the viewer's own cursor; `None` when it cannot draw this one.
    image: Option<Arc<CursorImage>>,
    /// Pixels per host point `image` was made for (120ths).
    scale: u32,
}

impl Sprite {
    /// A sprite of `width` x `height` premultiplied BGRA at `scale` pixels per point.
    fn new(width: u32, height: u32, hotspot: (i32, i32), bgra: &[u8], scale: u32) -> Sprite {
        Sprite {
            hotspot,
            size: (width as usize, height as usize),
            argb: Arc::new(
                bgra.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|p| u32::from_le_bytes(*p))
                    .collect(),
            ),
            image: cursor_image(width, height, hotspot.0, hotspot.1, bgra, true, scale),
            scale,
        }
    }

    /// The viewer's picture remade for `scale` when the display's scale changed.
    fn rescale(&mut self, scale: u32) {
        if scale == self.scale || self.image.is_none() {
            self.scale = scale;
            return;
        }
        let bgra: Vec<u8> = self.argb.iter().flat_map(|p| p.to_le_bytes()).collect();
        let (w, h) = (self.size.0 as u32, self.size.1 as u32);
        self.image = cursor_image(w, h, self.hotspot.0, self.hotspot.1, &bgra, true, scale);
        self.scale = scale;
    }
}

/// The last cursor picture of each portal stream. The compositor sends the picture only when
/// it changes, so a new capture of the same stream starts from it.
static SPRITES: Mutex<Vec<(u32, Sprite)>> = Mutex::new(Vec::new());

fn remember_sprite(stream: u32, sprite: &Sprite) {
    let mut sprites = lock(&SPRITES);
    sprites.retain(|(id, _)| *id != stream);
    if sprites.len() >= 16 {
        sprites.remove(0);
    }
    sprites.push((stream, sprite.clone()));
}

fn remembered_sprite(stream: u32) -> Option<Sprite> {
    lock(&SPRITES)
        .iter()
        .find(|(id, _)| *id == stream)
        .map(|(_, sprite)| sprite.clone())
}

#[derive(Default)]
struct CursorState {
    visible: bool,
    x: i32,
    y: i32,
    sprite: Option<Sprite>,
}

impl CursorState {
    /// Whether the cursor goes into the video: when the viewer asks for it, or when the
    /// viewer cannot draw it.
    fn in_video(&self, show_cursor: bool) -> bool {
        show_cursor || self.sprite.as_ref().is_some_and(|s| s.image.is_none())
    }

    /// What the viewer should do: draw the cursor picture, or show the one in the video.
    fn report(&self) -> CursorReport {
        match self.sprite.as_ref().and_then(|s| s.image.as_ref()) {
            Some(image) => CursorReport::Image(Arc::clone(image)),
            None => CursorReport::InVideo,
        }
    }
}

/// A picture with its size, its presentation time and its arrival (host time).
type Arrival = (Arc<Vec<u8>>, usize, usize, i64, i64);

#[derive(Default)]
struct Inbox {
    frame: Option<Arrival>,
    resized: Option<(usize, usize)>,
    cursor: Option<CursorUpdate>,
    ended: Option<polter_portal::Error>,
}

struct Mailbox {
    inbox: Mutex<Inbox>,
    ready: Condvar,
}

/// Where the pictures come from.
enum Feed {
    /// A stream of the shared portal session, which this keeps open.
    Portal {
        _capture: Capture,
        _session: Arc<Session>,
    },
    /// The stream of a GNOME virtual display made by this host.
    Virtual { _viewer: Viewer },
    /// The stream of a KDE virtual display made by this host.
    KwinVirtual {
        _viewer: polter_portal::kwin::Viewer,
    },
}

struct PortalSource {
    worker: Worker,
    mailbox: Arc<Mailbox>,
    feed: Option<Feed>,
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
        drop(self.feed.take());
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
    let logical = (output.width, output.height);
    if let Some(monitor) = polter_portal::mutter::virtual_monitor(&output.name) {
        return start_virtual(&monitor, control, events, logical);
    }
    if let Some(output) = polter_portal::kwin::virtual_output(&output.name) {
        return start_kwin_virtual(&output, control, events, logical);
    }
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
    let mailbox = new_mailbox();
    let capture = session
        .capture(stream, sink(Arc::clone(&mailbox)))
        .map_err(portal_error)?;
    spawn(
        control,
        events,
        mailbox,
        Feed::Portal {
            _capture: capture,
            _session: session,
        },
        Some(stream),
        logical,
    )
}

/// Pixel size of a window picked at the computer, while it is shown.
pub(crate) fn window_size(window: u32) -> Option<(u32, u32)> {
    polter_portal::window_picker()
        .get(window)
        .map(|pick| pick.size())
}

/// Starts capturing a window picked at the computer (`polter_portal::window_picker`), in
/// its own portal session. Its size follows the window; when the window closes the stream
/// ends and the pick is marked ended, so the window watch finds it gone.
pub(crate) fn start_window(
    window: u32,
    options: SourceOptions,
    events: Arc<dyn SourceEvents>,
) -> Result<Box<dyn CaptureSource>, MediaError> {
    let pick = polter_portal::window_picker()
        .get(window)
        .ok_or(MediaError::WindowNotFound)?;
    let control = Control::new(options)?;
    let mailbox = new_mailbox();
    let mut inner = sink(Arc::clone(&mailbox));
    let watched = Arc::clone(&pick);
    let capture = pick
        .session()
        .capture(pick.stream(), move |event| {
            // Pictures, not the stream's format, carry the window's size.
            match &event {
                CaptureEvent::Frame(f) => watched.set_size(f.width, f.height),
                CaptureEvent::Ended(_) => watched.end(),
                _ => {}
            }
            inner(event);
        })
        .map_err(portal_error)?;
    capture.end_when_unlinked();
    spawn(
        control,
        events,
        mailbox,
        Feed::Portal {
            _capture: capture,
            _session: Arc::clone(pick.session()),
        },
        // Its own session, new at every pick: no earlier cursor picture to start from.
        None,
        // The window's size in points is not known here: the cursor picture is taken as 1:1.
        (0, 0),
    )
}

/// Starts capturing a GNOME virtual display made by this host.
fn start_virtual(
    monitor: &Arc<VirtualMonitor>,
    control: Arc<Control>,
    events: Arc<dyn SourceEvents>,
    logical: (u32, u32),
) -> Result<Box<dyn CaptureSource>, MediaError> {
    let mailbox = new_mailbox();
    let viewer = monitor.view(Box::new(sink(Arc::clone(&mailbox))));
    spawn(
        control,
        events,
        mailbox,
        Feed::Virtual { _viewer: viewer },
        None,
        logical,
    )
}

/// Starts capturing a KDE virtual display made by this host.
fn start_kwin_virtual(
    output: &Arc<polter_portal::kwin::VirtualOutput>,
    control: Arc<Control>,
    events: Arc<dyn SourceEvents>,
    logical: (u32, u32),
) -> Result<Box<dyn CaptureSource>, MediaError> {
    let mailbox = new_mailbox();
    let viewer = output.view(Box::new(sink(Arc::clone(&mailbox))));
    spawn(
        control,
        events,
        mailbox,
        Feed::KwinVirtual { _viewer: viewer },
        None,
        logical,
    )
}

fn new_mailbox() -> Arc<Mailbox> {
    Arc::new(Mailbox {
        inbox: Mutex::new(Inbox::default()),
        ready: Condvar::new(),
    })
}

/// The capture callback: puts each event in the mailbox for the delivery thread.
fn sink(mailbox: Arc<Mailbox>) -> impl FnMut(CaptureEvent) + Send + 'static {
    move |event| {
        let mut inbox = lock(&mailbox.inbox);
        match event {
            CaptureEvent::Frame(f) => {
                let (w, h) = (f.width as usize, f.height as usize);
                let arrived = monotonic_host_ns();
                inbox.frame = Some((Arc::new(f.bytes), w, h, f.timestamp_ns, arrived));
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
        mailbox.ready.notify_all();
    }
}

/// Starts the delivery thread of a capture of portal stream `stream` (`None` for a virtual
/// display) showing a monitor `logical` points in size.
fn spawn(
    control: Arc<Control>,
    events: Arc<dyn SourceEvents>,
    mailbox: Arc<Mailbox>,
    feed: Feed,
    stream: Option<u32>,
    logical: (u32, u32),
) -> Result<Box<dyn CaptureSource>, MediaError> {
    let thread_box = Arc::clone(&mailbox);
    let thread_control = Arc::clone(&control);
    let worker = Worker::spawn("portal-capture", control, move || {
        deliver(&thread_control, &thread_box, &*events, stream, logical);
    })?;
    Ok(Box::new(PortalSource {
        worker,
        mailbox,
        feed: Some(feed),
    }))
}

/// The delivery thread: hands the newest picture to `events`, at most at the frame rate, with
/// the cursor drawn in when it goes into the video (then cursor moves on a still screen redraw
/// the last picture); otherwise reports the cursor picture for the viewer. The compositor
/// gives the cursor picture at the stream's scale (pixels per point of the monitor, `logical`
/// points in size), which goes with it to the viewer.
fn deliver(
    control: &Control,
    mailbox: &Mailbox,
    events: &dyn SourceEvents,
    stream: Option<u32>,
    logical: (u32, u32),
) {
    let mut cursor = CursorState {
        sprite: stream.and_then(remembered_sprite),
        ..CursorState::default()
    };
    let mut reported = cursor.report();
    events.cursor(reported.clone());
    let mut stamps = FrameStamps::default();
    let mut picture: Option<(Arc<Vec<u8>>, usize, usize)> = None;
    let mut size: Option<(usize, usize)> = None;
    let mut pool = BufferPool::default();
    let mut dirty: Option<i64> = None;
    let mut drawn_in = cursor.in_video(control.show_cursor());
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
        // Until the stream has a size, the cursor keeps the scale it was made for.
        let scale = size.map(|(w, h)| picture_scale((w as u32, h as u32), logical));
        let tolerance = control.frame_interval().as_nanos() as i64;
        if let Some((bytes, w, h, presented, arrived)) = taken.frame {
            if size != Some((w, h)) {
                size = Some((w, h));
                events.resized(w, h);
            }
            picture = Some((bytes, w, h));
            dirty = Some(stamps.stamp(Some(presented), arrived, tolerance));
        }
        let mut moved = false;
        if let Some(update) = taken.cursor {
            moved = update.visible != cursor.visible
                || (update.visible && (update.x, update.y) != (cursor.x, cursor.y))
                || update.shape.is_some();
            cursor.visible = update.visible;
            cursor.x = update.x;
            cursor.y = update.y;
            // An empty shape hides the cursor; the viewer keeps the last one it was given.
            if let Some(shape) = update.shape.filter(|s| !s.bgra.is_empty()) {
                let sprite = Sprite::new(
                    shape.width,
                    shape.height,
                    (shape.hotspot_x, shape.hotspot_y),
                    &shape.bgra,
                    scale.unwrap_or(CURSOR_SCALE_ONE),
                );
                remember_sprite(update.stream, &sprite);
                cursor.sprite = Some(sprite);
            }
        }
        if let (Some(scale), Some(sprite)) = (scale, cursor.sprite.as_mut()) {
            if sprite.scale != scale {
                sprite.rescale(scale);
                if let Some(stream) = stream {
                    remember_sprite(stream, sprite);
                }
            }
        }
        let report = cursor.report();
        if report != reported {
            reported = report;
            events.cursor(reported.clone());
        }
        let draw_in = cursor.in_video(control.show_cursor());
        // Redraw the still picture when the cursor in it moved, or it goes in or out.
        if ((draw_in && moved) || draw_in != drawn_in) && picture.is_some() && dirty.is_none() {
            dirty = Some(stamps.stamp(None, monotonic_host_ns(), tolerance));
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
        drawn_in = draw_in;
        let sprite = cursor.sprite.as_ref().filter(|_| draw_in && cursor.visible);
        let image = if let Some(sprite) = sprite {
            let mut storage = pool.take(bytes.len());
            if let Some(dst) = Arc::get_mut(&mut storage) {
                dst.copy_from_slice(bytes);
                blend_cursor(
                    dst,
                    *w,
                    *h,
                    w * 4,
                    &CursorSprite {
                        pixels: &sprite.argb,
                        width: sprite.size.0,
                        height: sprite.size.1,
                        left: i64::from(cursor.x - sprite.hotspot.0),
                        top: i64::from(cursor.y - sprite.hotspot.1),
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
    fn the_cursor_goes_into_the_video_only_when_needed() {
        let mut cursor = CursorState::default();
        assert_eq!(cursor.report(), CursorReport::InVideo);
        assert!(!cursor.in_video(false), "nothing to draw yet");
        assert!(cursor.in_video(true));
        // A picture too large for a viewer cursor is drawn into the video.
        let large = Sprite {
            hotspot: (0, 0),
            size: (200, 200),
            argb: Arc::new(vec![0xffff_ffff; 200 * 200]),
            image: None,
            scale: CURSOR_SCALE_ONE,
        };
        cursor.sprite = Some(large.clone());
        assert!(cursor.in_video(false));
        assert_eq!(cursor.report(), CursorReport::InVideo);
        let small = Sprite {
            size: (2, 2),
            argb: Arc::new(vec![0xffff_ffff; 4]),
            image: cursor_image(2, 2, 0, 0, &[255; 16], true, CURSOR_SCALE_ONE),
            ..large
        };
        cursor.sprite = Some(small.clone());
        assert!(!cursor.in_video(false));
        assert!(cursor.in_video(true));
        assert!(matches!(cursor.report(), CursorReport::Image(_)));
        // A new capture of the stream starts from its last picture.
        remember_sprite(9001, &small);
        assert!(remembered_sprite(9001).is_some_and(|s| s.image == small.image));
        assert!(remembered_sprite(9002).is_none());
        // On a scale 2 monitor the picture goes with its scale; a scale change remakes it.
        let mut twice = Sprite::new(2, 2, (0, 0), &[255; 16], 240);
        let image = twice.image.clone().unwrap();
        assert_eq!(image.scale, 240);
        assert_ne!(Some(image.id), small.image.as_ref().map(|i| i.id));
        twice.rescale(CURSOR_SCALE_ONE);
        assert_eq!(twice.image, small.image);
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
