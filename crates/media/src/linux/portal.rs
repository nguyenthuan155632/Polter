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
use super::dmabuf::{self, DmaBufFrame, Plane, Route};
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

/// Error for a portal failure; its text is meant for the user. A closed shared window is
/// the window going away, not a failure.
pub(crate) fn portal_error(e: polter_portal::Error) -> MediaError {
    match e {
        polter_portal::Error::WindowClosed => MediaError::WindowNotFound,
        e => MediaError::Message(e.to_string()),
    }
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
    /// A picture in GPU memory, its presentation time and its arrival.
    gpu: Option<(Arc<DmaBufFrame>, i64, i64)>,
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
    let (capture, gpu) = match gpu_offer() {
        Some(offer) => {
            let route = Route::new();
            let capture = session
                .capture_gpu(stream, offer, gpu_sink(Arc::clone(&mailbox), &route))
                .map_err(portal_error)?;
            let link = GpuLink::new(capture.gpu_switch(), route);
            (capture, Some(link))
        }
        None => (
            session
                .capture(stream, sink(Arc::clone(&mailbox)))
                .map_err(portal_error)?,
            None,
        ),
    };
    spawn(
        control,
        events,
        mailbox,
        Feed::Portal {
            _capture: capture,
            _session: session,
        },
        Some(stream),
        gpu,
        Points::Monitor(logical),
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
/// ends and the pick is marked ended, so the window watch finds it gone. The end of the
/// window's own session (sharing stopped at the computer) ends it the same way.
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
    let monitors = monitor_scales();
    let points = Points::Window(monitors.clone());
    let capture = pick
        .session()
        .capture(pick.stream(), move |event| {
            // Pictures, not the stream's format, carry the window's size; the pointer moves on
            // the window in points.
            let event = match event {
                CaptureEvent::Frame(f) => {
                    watched.set_size(f.width, f.height);
                    let scale = window_scale(&monitors, (f.width, f.height));
                    watched.set_scale(f64::from(scale) / f64::from(CURSOR_SCALE_ONE));
                    CaptureEvent::Frame(f)
                }
                CaptureEvent::Ended(why) => {
                    watched.end();
                    CaptureEvent::Ended(match why {
                        polter_portal::Error::SessionClosed => polter_portal::Error::WindowClosed,
                        other => other,
                    })
                }
                other => other,
            };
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
        None,
        points,
    )
}

/// What the picture of a capture shows, for the scale of its cursor pictures.
enum Points {
    /// A monitor this many points in size.
    Monitor((u32, u32)),
    /// A window, on one of the monitors of these scales (120ths) and pixel sizes.
    Window(Vec<(u32, (u32, u32))>),
}

impl Points {
    /// Pixels per point (120ths) of a picture `pixels` in size.
    fn scale(&self, pixels: (u32, u32)) -> u32 {
        match self {
            Points::Monitor(logical) => picture_scale(pixels, *logical),
            Points::Window(monitors) => window_scale(monitors, pixels),
        }
    }
}

/// Scale and pixel size of each monitor of the desktop.
fn monitor_scales() -> Vec<(u32, (u32, u32))> {
    polter_desktop::outputs_of(&polter_desktop::Desktop::Portal)
        .unwrap_or_default()
        .iter()
        .map(|o| {
            let pixels = (o.pixel_width, o.pixel_height);
            (picture_scale(pixels, (o.width, o.height)), pixels)
        })
        .collect()
}

/// Pixels per point (120ths) of a window's picture `pixels` in size. A window's stream is in
/// the pixels of the monitor it is on, which the portal does not name: the scale every
/// monitor whose pixel size can hold the picture has, else the highest scale.
fn window_scale(monitors: &[(u32, (u32, u32))], pixels: (u32, u32)) -> u32 {
    let highest = monitors
        .iter()
        .map(|m| m.0)
        .max()
        .unwrap_or(CURSOR_SCALE_ONE);
    let mut holding = monitors
        .iter()
        .filter(|(_, (w, h))| pixels.0 <= *w && pixels.1 <= *h)
        .map(|m| m.0);
    match holding.next() {
        Some(first) if holding.all(|s| s == first) => first,
        _ => highest,
    }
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
        None,
        Points::Monitor(logical),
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
        None,
        Points::Monitor(logical),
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
            // Only a capture started with a GPU offer sends these (see `gpu_sink`).
            CaptureEvent::GpuFrame(_) => {}
        }
        drop(inbox);
        mailbox.ready.notify_all();
    }
}

/// Starts the delivery thread of a capture of portal stream `stream` (`None` for a virtual
/// display or a picked window) showing `points`.
fn spawn(
    control: Arc<Control>,
    events: Arc<dyn SourceEvents>,
    mailbox: Arc<Mailbox>,
    feed: Feed,
    stream: Option<u32>,
    gpu: Option<GpuLink>,
    points: Points,
) -> Result<Box<dyn CaptureSource>, MediaError> {
    let thread_box = Arc::clone(&mailbox);
    let thread_control = Arc::clone(&control);
    let worker = Worker::spawn("portal-capture", control, move || {
        deliver(&thread_control, &thread_box, &*events, stream, gpu, &points);
    })?;
    Ok(Box::new(PortalSource {
        worker,
        mailbox,
        feed: Some(feed),
    }))
}

/// The delivery thread: hands the newest picture to `events`, at most at the frame rate, with
/// the cursor drawn in when it goes into the video (then cursor moves on a still screen redraw
/// the last picture); otherwise reports the cursor picture for the viewer.
/// With `gpu`, pictures may come in GPU memory: they are sent as they are while the cursor
/// stays out of the video, and shared memory is asked for while it goes in (the CPU cannot
/// draw into a GPU buffer) or once the encoder refused GPU pictures. The compositor gives the
/// cursor picture at the stream's scale (pixels per point of what `points` shows), which goes
/// with it to the viewer.
fn deliver(
    control: &Control,
    mailbox: &Mailbox,
    events: &dyn SourceEvents,
    stream: Option<u32>,
    mut gpu: Option<GpuLink>,
    points: &Points,
) {
    let mut cursor = CursorState {
        sprite: stream.and_then(remembered_sprite),
        ..CursorState::default()
    };
    let mut reported = cursor.report();
    events.cursor(reported.clone());
    let mut stamps = FrameStamps::default();
    let mut picture: Option<(Arc<Vec<u8>>, usize, usize)> = None;
    let mut gpu_picture: Option<Arc<DmaBufFrame>> = None;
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
            && inbox.ended.is_none()
            && inbox.gpu.is_none();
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
        let scale = size.map(|(w, h)| points.scale((w as u32, h as u32)));
        let tolerance = control.frame_interval().as_nanos() as i64;
        let memory_arrived = taken.frame.as_ref().map(|f| f.4);
        if let Some((bytes, w, h, presented, arrived)) = taken.frame {
            if size != Some((w, h)) {
                size = Some((w, h));
                events.resized(w, h);
            }
            picture = Some((bytes, w, h));
            gpu_picture = None;
            dirty = Some(stamps.stamp(Some(presented), arrived, tolerance));
        }
        // The newer of the two when the buffers just changed kind.
        if let Some((frame, presented, arrived)) = taken
            .gpu
            .filter(|g| memory_arrived.is_none_or(|at| g.2 > at))
        {
            let (w, h) = (frame.width as usize, frame.height as usize);
            if size != Some((w, h)) {
                size = Some((w, h));
                events.resized(w, h);
            }
            gpu_picture = Some(frame);
            // A late GPU picture after the switch to memory leaves the picture in memory.
            if gpu.as_ref().is_some_and(|link| link.on_gpu) {
                picture = None;
            }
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
        if let Some(memory) = gpu
            .as_mut()
            .and_then(|link| link.steer(draw_in, &mut gpu_picture))
        {
            // The last GPU picture read back: it takes the cursor like any picture in memory.
            picture = Some(memory);
            if dirty.is_none() {
                dirty = Some(stamps.stamp(None, monotonic_host_ns(), tolerance));
            }
        }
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
        if let Some(frame) = &gpu_picture {
            // Sent only while GPU pictures are wanted; else it waits for shared memory.
            dirty = None;
            if gpu.as_ref().is_some_and(|link| link.on_gpu) {
                next_at = now + control.frame_interval();
                drawn_in = draw_in;
                events.frame(PixelBuffer::from_dmabuf(Arc::clone(frame)), stamp);
            }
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

/// What the encoder imports, as an offer to the producer: only when this is the machine's
/// only GPU, because PipeWire does not say which GPU its buffers come from.
fn gpu_offer() -> Option<polter_portal::GpuOffer> {
    let caps = dmabuf::import_caps()?;
    if !caps.only_gpu {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            eprintln!(
                "Screen capture uses shared memory: PipeWire does not say which of the GPUs \
                 its buffers are on"
            )
        });
        return None;
    }
    let formats: Vec<(u32, Vec<u64>)> = caps
        .fourccs()
        .into_iter()
        .map(|f| (f, caps.modifiers(f)))
        .collect();
    (!formats.is_empty()).then_some(polter_portal::GpuOffer { formats })
}

/// The capture callback of a capture with a GPU offer: GPU pictures become [`DmaBufFrame`]s
/// of the capture's route; everything else goes to [`sink`].
fn gpu_sink(
    mailbox: Arc<Mailbox>,
    route: &Arc<Route>,
) -> impl FnMut(CaptureEvent) + Send + 'static {
    let route = Arc::clone(route);
    let mut rest = sink(Arc::clone(&mailbox));
    move |event| match event {
        CaptureEvent::GpuFrame(frame) => {
            let presented = frame.timestamp_ns;
            let Some(frame) = dmabuf_frame(frame, &route) else {
                return;
            };
            let arrived = monotonic_host_ns();
            let mut inbox = lock(&mailbox.inbox);
            // The picture this one replaces gives its buffer back here.
            inbox.gpu = Some((frame, presented, arrived));
            drop(inbox);
            mailbox.ready.notify_all();
        }
        other => rest(other),
    }
}

/// A portal GPU picture as a [`DmaBufFrame`] of `route`.
fn dmabuf_frame(
    frame: Arc<polter_portal::GpuFrame>,
    route: &Arc<Route>,
) -> Option<Arc<DmaBufFrame>> {
    let (width, height, fourcc, modifier) =
        (frame.width, frame.height, frame.fourcc, frame.modifier);
    // Normally the only reference; if a clone was kept, the descriptors are duplicated and
    // the clone holds the buffer.
    let (planes, hold): (Vec<Plane>, Box<dyn Send + Sync>) = match Arc::try_unwrap(frame) {
        Ok(f) => (
            f.planes
                .into_iter()
                .map(|p| Plane {
                    fd: p.fd,
                    offset: p.offset,
                    pitch: p.stride,
                })
                .collect(),
            f.hold,
        ),
        Err(shared) => {
            let planes = shared
                .planes
                .iter()
                .map(|p| {
                    Some(Plane {
                        fd: p.fd.try_clone().ok()?,
                        offset: p.offset,
                        pitch: p.stride,
                    })
                })
                .collect::<Option<_>>()?;
            (planes, Box::new(shared))
        }
    };
    Some(Arc::new(DmaBufFrame {
        width,
        height,
        fourcc,
        modifier,
        planes,
        device: None,
        route: Arc::clone(route),
        hold: Some(hold),
    }))
}

/// The GPU side of a capture: which buffers it asks for, and the way back from the encoder.
struct GpuLink {
    /// Asks the capture for GPU buffers (`true`) or shared memory.
    switch: Box<dyn Fn(bool) + Send>,
    route: Arc<Route>,
    /// GPU buffers are asked for.
    on_gpu: bool,
}

impl GpuLink {
    fn new(switch: polter_portal::GpuSwitch, route: Arc<Route>) -> GpuLink {
        GpuLink {
            switch: Box::new(move |gpu| {
                if gpu {
                    switch.use_gpu()
                } else {
                    switch.use_memory()
                }
            }),
            route,
            on_gpu: true,
        }
    }

    /// Asks for GPU buffers while they can be sent (cursor out of the video, route not
    /// refused), else for shared memory. While they cannot be sent, the last GPU picture is
    /// read back when the CPU can read its layout (the result); a tiled one waits for the first
    /// picture in shared memory (the compositor sends one when the screen changes), or is
    /// dropped when the route was refused.
    fn steer(
        &mut self,
        draw_in: bool,
        gpu_picture: &mut Option<Arc<DmaBufFrame>>,
    ) -> Option<(Arc<Vec<u8>>, usize, usize)> {
        let refused = self.route.refused();
        let want = !refused && !draw_in;
        if want != self.on_gpu {
            self.on_gpu = want;
            (self.switch)(want);
        }
        if self.on_gpu {
            return None;
        }
        let frame = gpu_picture.as_ref()?;
        let memory = PixelBuffer::from_dmabuf(Arc::clone(frame))
            .to_memory()
            .filter(|m| m.stride() == m.width() * 4);
        if memory.is_some() || refused {
            *gpu_picture = None;
        }
        memory.map(|m| (Arc::clone(m.shared_bytes()), m.width(), m.height()))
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

    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::source::SourceOptions;

    /// What the delivery thread reported.
    #[derive(Default)]
    struct Seen {
        frames: Mutex<Vec<PixelBuffer>>,
    }

    impl SourceEvents for Seen {
        fn frame(&self, image: PixelBuffer, _timestamp_ns: i64) {
            lock(&self.frames).push(image);
        }
        fn cursor(&self, _report: CursorReport) {}
        fn resized(&self, _width: usize, _height: usize) {}
        fn failed(&self, _error: MediaError) {}
    }

    /// Counts the buffers given back to the producer.
    struct Returned(Arc<AtomicUsize>);

    impl Drop for Returned {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn memfd(bytes: &[u8]) -> OwnedFd {
        // SAFETY: memfd_create with a valid name; checked below.
        let fd = unsafe { libc::memfd_create(c"portal-test".as_ptr(), libc::MFD_CLOEXEC) };
        assert!(fd >= 0);
        // SAFETY: a new descriptor owned by nothing else.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: writes from a live slice into our memfd.
        let n = unsafe { libc::write(fd.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
        assert_eq!(n as usize, bytes.len());
        fd
    }

    /// A 2x2 GPU picture of one colour, as the portal crate hands it out.
    fn gpu_frame(modifier: u64, colour: u8, returned: &Arc<AtomicUsize>) -> CaptureEvent {
        CaptureEvent::GpuFrame(Arc::new(polter_portal::GpuFrame {
            stream: 1,
            width: 2,
            height: 2,
            fourcc: dmabuf::DRM_FORMAT_XRGB8888,
            modifier,
            planes: vec![polter_portal::GpuPlane {
                fd: memfd(&[colour; 16]),
                offset: 0,
                stride: 8,
            }],
            timestamp_ns: monotonic_host_ns(),
            hold: Box::new(Returned(Arc::clone(returned))),
        }))
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < until, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn gpu_pictures_go_out_until_the_cursor_or_the_encoder_needs_memory() {
        let control = Control::new(SourceOptions {
            fps: 1000,
            show_cursor: false,
        })
        .unwrap();
        let mailbox = new_mailbox();
        let seen = Arc::new(Seen::default());
        let route = Route::new();
        let asked: Arc<Mutex<Vec<bool>>> = Arc::default();
        let link = GpuLink {
            switch: Box::new({
                let asked = Arc::clone(&asked);
                move |gpu| lock(&asked).push(gpu)
            }),
            route: Arc::clone(&route),
            on_gpu: true,
        };
        let thread = {
            let (control, mailbox, seen) = (control.clone(), mailbox.clone(), seen.clone());
            std::thread::spawn(move || {
                deliver(
                    &control,
                    &mailbox,
                    &*seen,
                    None,
                    Some(link),
                    &Points::Monitor((0, 0)),
                )
            })
        };
        let returned = Arc::new(AtomicUsize::new(0));
        let mut feed = gpu_sink(Arc::clone(&mailbox), &route);
        let count = || lock(&seen.frames).len();

        // Cursor out of the video: the GPU picture goes out as it is.
        feed(gpu_frame(dmabuf::DRM_FORMAT_MOD_LINEAR, 7, &returned));
        wait_for("a GPU picture", || count() == 1);
        assert!(lock(&seen.frames)[0].dmabuf().is_some());
        // A newer picture replaces it; the encoder side drops what it was given.
        feed(gpu_frame(dmabuf::DRM_FORMAT_MOD_LINEAR, 9, &returned));
        wait_for("the second GPU picture", || count() == 2);
        lock(&seen.frames).clear();
        wait_for("the first buffer back", || {
            returned.load(Ordering::SeqCst) == 1
        });

        // The cursor goes into the video: shared memory is asked for, and the last (linear)
        // picture is read back and sent from memory right away.
        control.set_show_cursor(true);
        mailbox.ready.notify_all();
        wait_for("a picture read back", || count() == 1);
        assert_eq!(*lock(&asked), [false]);
        {
            let frames = lock(&seen.frames);
            assert!(frames[0].dmabuf().is_none());
            assert_eq!(frames[0].bytes(), &[9; 16]);
        }
        // Its buffer went back once it was read.
        wait_for("the second buffer back", || {
            returned.load(Ordering::SeqCst) == 2
        });

        // A tiled picture still in flight cannot be read: nothing goes out until shared memory
        // brings one.
        feed(gpu_frame(0x0100_0000_0000_0002, 3, &returned));
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(count(), 1);
        feed(CaptureEvent::Frame(polter_portal::Frame {
            stream: 1,
            width: 2,
            height: 2,
            stride: 8,
            bytes: vec![5; 16],
            timestamp_ns: monotonic_host_ns(),
        }));
        wait_for("the picture in memory", || count() == 2);
        assert_eq!(
            returned.load(Ordering::SeqCst),
            3,
            "the tiled buffer went back"
        );

        // Cursor out again: GPU buffers are asked for again.
        control.set_show_cursor(false);
        mailbox.ready.notify_all();
        wait_for("the switch back", || lock(&asked).len() == 2);
        assert_eq!(*lock(&asked), [false, true]);
        feed(gpu_frame(0x0100_0000_0000_0002, 4, &returned));
        wait_for("a tiled GPU picture", || count() == 4);
        assert!(lock(&seen.frames)[3].dmabuf().is_some());

        // The encoder refuses the route: shared memory for good, and the held tiled picture
        // is let go.
        lock(&seen.frames).clear();
        route.refuse("test");
        feed(gpu_frame(0x0100_0000_0000_0002, 6, &returned));
        wait_for("memory after the refusal", || lock(&asked).len() == 3);
        assert_eq!(*lock(&asked), [false, true, false]);
        control.set_show_cursor(true);
        control.set_show_cursor(false);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(lock(&asked).len(), 3, "no way back after a refusal");
        assert!(lock(&seen.frames).iter().all(|f| f.dmabuf().is_none()));

        control.stop();
        mailbox.ready.notify_all();
        thread.join().unwrap();
    }

    #[test]
    fn a_window_takes_the_scale_of_the_monitors_that_can_hold_it() {
        let one = |w, h| (CURSOR_SCALE_ONE, (w, h));
        let two = |w, h| (240, (w, h));
        // Monitors of one scale: that scale, whatever the window's size.
        assert_eq!(window_scale(&[two(3840, 2160)], (800, 600)), 240);
        assert_eq!(window_scale(&[two(3840, 2160)], (5000, 600)), 240);
        assert_eq!(
            window_scale(&[one(1920, 1080)], (800, 600)),
            CURSOR_SCALE_ONE
        );
        // Mixed: the scale of the only monitors large enough for the picture...
        let mixed = [one(1920, 1080), two(3840, 2160)];
        assert_eq!(window_scale(&mixed, (2400, 1400)), 240);
        let mixed = [two(2560, 1600), one(3840, 2160)];
        assert_eq!(window_scale(&mixed, (3000, 1800)), CURSOR_SCALE_ONE);
        // ...else the highest.
        assert_eq!(window_scale(&mixed, (800, 600)), 240);
        assert_eq!(window_scale(&mixed, (5000, 3000)), 240);
        // Nothing known: 1:1.
        assert_eq!(window_scale(&[], (800, 600)), CURSOR_SCALE_ONE);
        assert_eq!(
            Points::Window(mixed.to_vec()).scale((3000, 1800)),
            CURSOR_SCALE_ONE
        );
        assert_eq!(Points::Monitor((1280, 720)).scale((2560, 1440)), 240);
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
