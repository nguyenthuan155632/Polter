//! Capture of one window on wlroots compositors that offer toplevel capture sources (Sway 1.12
//! and later; Sway 1.11 copies whole outputs only):
//! ext-image-copy-capture-v1 copies a toplevel, made a capture source by
//! ext-image-capture-source-v1, into shared-memory buffers. The window is found by its number
//! among the toplevels of ext-foreign-toplevel-list-v1 (see `toplevel.rs`). The compositor
//! answers a frame only once the window changed, so an idle window costs nothing. As with the
//! screencopy of a whole output, the compositor draws the cursor into the picture.

use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::time::{Duration, Instant};

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_buffer, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{
    event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1 as ext_handle, ext_foreign_toplevel_list_v1 as ext_list,
};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_foreign_toplevel_image_capture_source_manager_v1 as source_manager,
    ext_image_capture_source_v1 as capture_source,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1 as copy_frame,
    ext_image_copy_capture_manager_v1 as copy_manager,
    ext_image_copy_capture_session_v1 as copy_session,
};

use super::convert::{picture_from_buffer, BufferPool, ByteOrder, Transform};
use super::source::{CaptureSource, Control, SourceEvents, SourceOptions, Worker};
use super::toplevel::id_of;
use super::wlr::{order_of, ShmBuffer};
use crate::clock::monotonic_host_ns;
use crate::error::MediaError;
use crate::pixel::PixelBuffer;
use crate::policy::CursorReport;

/// Consecutive failed copies before the capture gives up.
const FAILURE_LIMIT: u32 = 8;
/// Round trips waited for the toplevel list and the session's first buffer constraints.
const ROUND_TRIPS: usize = 4;
/// Longest wait for one picture of a still.
const STILL_LIMIT: Duration = Duration::from_secs(2);

fn lost(e: impl std::fmt::Display) -> MediaError {
    MediaError::Message(format!("The Wayland compositor connection was lost: {e}"))
}

/// Starts capturing toplevel `window` (a number from `toplevel::list`) on its own thread.
/// [`MediaError::WindowNotFound`] when the compositor does not list it.
pub(crate) fn start(
    window: u32,
    options: SourceOptions,
    events: Arc<dyn SourceEvents>,
) -> Result<Box<dyn CaptureSource>, MediaError> {
    let control = Control::new(options)?;
    let session = Session::open(window, Arc::clone(&control))?;
    let worker = Worker::spawn("ext-window-capture", Arc::clone(&control), move || {
        let mut session = session;
        if let Err(error) = session.run(&*events) {
            if !session.control.stopped() {
                events.failed(error);
            }
        }
    })?;
    Ok(Box::new(worker))
}

/// The pixel size of toplevel `window`; `None` when the compositor does not list it.
pub(crate) fn window_size(window: u32) -> Result<Option<(u32, u32)>, MediaError> {
    let control = Control::new(SourceOptions {
        fps: 1,
        show_cursor: false,
    })?;
    match Session::open(window, control) {
        Ok(session) => Ok(session.state.constraints.size),
        Err(MediaError::WindowNotFound) => Ok(None),
        Err(e) => Err(e),
    }
}

/// One picture of toplevel `window` at its own size, without the cursor.
/// [`MediaError::WindowNotFound`] when it is not listed or the compositor stops its capture.
pub(crate) fn window_picture(window: u32) -> Result<PixelBuffer, MediaError> {
    let control = Control::new(SourceOptions {
        fps: 1,
        show_cursor: false,
    })?;
    let mut session = Session::open(window, Arc::clone(&control))?;
    let grab = Grab::default();
    let _ = grab.control.set(Arc::clone(&control));
    let deadline = Instant::now() + STILL_LIMIT;
    let watchdog = {
        let control = Arc::clone(&control);
        let grab = grab.clone();
        std::thread::spawn(move || {
            while Instant::now() < deadline {
                if grab.taken() || control.stopped() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            control.stop();
        })
    };
    let result = session.run(&grab);
    control.stop();
    let _ = watchdog.join();
    result?;
    grab.take().ok_or_else(|| {
        MediaError::Message("The compositor did not copy the window in time.".into())
    })
}

/// Keeps the first picture and stops the capture.
#[derive(Clone, Default)]
struct Grab {
    picture: Arc<std::sync::Mutex<Option<PixelBuffer>>>,
    control: Arc<std::sync::OnceLock<Arc<Control>>>,
}

impl Grab {
    fn taken(&self) -> bool {
        self.picture.lock().map(|p| p.is_some()).unwrap_or(true)
    }

    fn take(&self) -> Option<PixelBuffer> {
        self.picture.lock().ok()?.take()
    }
}

impl SourceEvents for Grab {
    fn frame(&self, image: PixelBuffer, _: i64) {
        if let Ok(mut picture) = self.picture.lock() {
            picture.get_or_insert(image);
        }
        if let Some(control) = self.control.get() {
            control.stop();
        }
    }
    fn cursor(&self, _: CursorReport) {}
    fn resized(&self, _: usize, _: usize) {}
    fn failed(&self, _: MediaError) {}
}

/// What the session says the buffers must be.
#[derive(Default, Clone)]
struct Constraints {
    size: Option<(u32, u32)>,
    formats: Vec<wl_shm::Format>,
    /// A full set arrived (`done`).
    done: bool,
}

#[derive(Default)]
struct FrameState {
    transform: u32,
    ready: bool,
    failed: Option<WEnum<copy_frame::FailureReason>>,
}

#[derive(Default)]
struct State {
    /// Toplevels by identifier, and their handles.
    toplevels: Vec<(Option<String>, ext_handle::ExtForeignToplevelHandleV1)>,
    closed: Vec<wayland_client::backend::ObjectId>,
    /// Being filled by the session's events.
    pending: Constraints,
    /// The last complete set.
    constraints: Constraints,
    /// A new complete set arrived since the buffer was made.
    renewed: bool,
    stopped: bool,
    frame: FrameState,
}

struct Session {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    shm: wl_shm::WlShm,
    session: copy_session::ExtImageCopyCaptureSessionV1,
    _source: capture_source::ExtImageCaptureSourceV1,
    control: Arc<Control>,
}

impl Session {
    fn open(window: u32, control: Arc<Control>) -> Result<Session, MediaError> {
        let conn = Connection::connect_to_env().map_err(|e| {
            MediaError::Message(format!("Cannot connect to the Wayland compositor: {e}"))
        })?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(lost)?;
        let qh = queue.handle();
        let missing =
            |what: &str| MediaError::Message(format!("The compositor does not offer {what}."));
        let list: ext_list::ExtForeignToplevelListV1 = globals
            .bind(&qh, 1..=1, ())
            .map_err(|_| missing("ext-foreign-toplevel-list"))?;
        let sources: source_manager::ExtForeignToplevelImageCaptureSourceManagerV1 = globals
            .bind(&qh, 1..=1, ())
            .map_err(|_| missing("toplevel capture sources"))?;
        let copies: copy_manager::ExtImageCopyCaptureManagerV1 = globals
            .bind(&qh, 1..=1, ())
            .map_err(|_| missing("ext-image-copy-capture"))?;
        let shm: wl_shm::WlShm = globals
            .bind(&qh, 1..=1, ())
            .map_err(|_| missing("wl_shm"))?;
        let mut state = State::default();
        for _ in 0..ROUND_TRIPS {
            queue.roundtrip(&mut state).map_err(lost)?;
            if state
                .toplevels
                .iter()
                .all(|(identifier, _)| identifier.is_some())
            {
                break;
            }
        }
        list.stop();
        let handle = state
            .toplevels
            .iter()
            .find(|(identifier, handle)| {
                identifier.as_deref().map(id_of) == Some(window)
                    && !state.closed.contains(&handle.id())
            })
            .map(|(_, handle)| handle.clone())
            .ok_or(MediaError::WindowNotFound)?;
        let source = sources.create_source(&handle, &qh, ());
        // The cursor is drawn by the compositor, as for a whole output.
        let session = copies.create_session(&source, copy_manager::Options::PaintCursors, &qh, ());
        for _ in 0..ROUND_TRIPS {
            queue.roundtrip(&mut state).map_err(lost)?;
            if state.constraints.done || state.stopped {
                break;
            }
        }
        if state.stopped || !state.constraints.done {
            return Err(MediaError::WindowNotFound);
        }
        Ok(Session {
            conn,
            queue,
            state,
            shm,
            session,
            _source: source,
            control,
        })
    }

    /// The shared-memory format to copy into: the first offered one the conversion reads.
    fn format(&self) -> Result<(wl_shm::Format, ByteOrder), MediaError> {
        self.state
            .constraints
            .formats
            .iter()
            .find_map(|&f| order_of(f).map(|order| (f, order)))
            .ok_or_else(|| {
                MediaError::Message(
                    "The compositor offers no picture format that is supported for windows.".into(),
                )
            })
    }

    fn run(&mut self, events: &dyn SourceEvents) -> Result<(), MediaError> {
        let qh = self.queue.handle();
        let mut pool = BufferPool::default();
        let mut buffer: Option<ShmBuffer> = None;
        let mut frame: Option<copy_frame::ExtImageCopyCaptureFrameV1> = None;
        let mut fresh_buffer = true;
        let mut next_request = Instant::now();
        let mut requested_at = Instant::now();
        let mut failures = 0u32;
        let mut size: Option<(usize, usize)> = None;
        events.cursor(CursorReport::InVideo);
        loop {
            if self.control.stopped() {
                if let Some(f) = frame.take() {
                    f.destroy();
                }
                self.session.destroy();
                let _ = self.conn.flush();
                return Ok(());
            }
            self.queue.dispatch_pending(&mut self.state).map_err(lost)?;
            if self.state.stopped {
                // The window was closed (or can no longer be captured).
                return Err(MediaError::WindowNotFound);
            }
            if let Some(f) = &frame {
                let fs = &self.state.frame;
                if fs.ready {
                    let stamp = monotonic_host_ns();
                    let transform = Transform::from_wayland(fs.transform);
                    f.destroy();
                    frame = None;
                    failures = 0;
                    fresh_buffer = false;
                    if let Some(b) = &buffer {
                        let (format, w, h, stride) = b.key;
                        let order = wl_shm::Format::try_from(format)
                            .ok()
                            .and_then(order_of)
                            .unwrap_or(ByteOrder::Bgrx);
                        let picture = picture_from_buffer(
                            b.bytes(),
                            w as usize,
                            h as usize,
                            stride as usize,
                            order,
                            transform,
                            false,
                            &mut pool,
                        );
                        if let Some(picture) = picture {
                            let dims = (picture.width(), picture.height());
                            if size != Some(dims) {
                                size = Some(dims);
                                events.resized(dims.0, dims.1);
                            }
                            events.frame(picture, stamp);
                        }
                    }
                    // Pace from the request: the wait for damage already counts as frame time.
                    next_request = requested_at + self.control.frame_interval();
                } else if let Some(reason) = fs.failed {
                    f.destroy();
                    frame = None;
                    match reason {
                        WEnum::Value(copy_frame::FailureReason::Stopped) => {
                            return Err(MediaError::WindowNotFound);
                        }
                        // New constraints follow (the window changed size): the next copy
                        // uses them, at once.
                        WEnum::Value(copy_frame::FailureReason::BufferConstraints) => {
                            next_request = Instant::now();
                        }
                        _ => {
                            failures += 1;
                            if failures >= FAILURE_LIMIT {
                                return Err(MediaError::Message(
                                    "The compositor keeps refusing to copy the window.".into(),
                                ));
                            }
                            next_request =
                                Instant::now() + Duration::from_millis(50 * u64::from(failures));
                        }
                    }
                }
            }
            let now = Instant::now();
            if frame.is_none() && now >= next_request {
                if let Some((w, h)) = self.state.constraints.size {
                    let (format, _) = self.format()?;
                    let key = (u32::from(format), w, h, w * 4);
                    if self.state.renewed || buffer.as_ref().is_none_or(|b| b.key != key) {
                        drop(buffer.take());
                        buffer = Some(ShmBuffer::create(&self.shm, &qh, format, w, h, w * 4)?);
                        self.state.renewed = false;
                        fresh_buffer = true;
                    }
                    if let Some(b) = &buffer {
                        self.state.frame = FrameState::default();
                        let f = self.session.create_frame(&qh, ());
                        f.attach_buffer(&b.buffer);
                        if fresh_buffer {
                            f.damage_buffer(0, 0, w as i32, h as i32);
                        }
                        f.capture();
                        requested_at = now;
                        frame = Some(f);
                        continue;
                    }
                }
            }
            // While a copy waits for damage, only the compositor or a stop wakes us.
            let timeout = frame.is_none().then(|| {
                next_request
                    .saturating_duration_since(now)
                    .max(Duration::from_millis(1))
            });
            self.queue.flush().map_err(lost)?;
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };
            let fd = guard.connection_fd().as_raw_fd();
            if self.control.wait(fd, timeout)? {
                match guard.read() {
                    Ok(_) => {}
                    Err(wayland_client::backend::WaylandError::Io(e))
                        if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(lost(e)),
                }
            }
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ext_list::ExtForeignToplevelListV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ext_list::ExtForeignToplevelListV1,
        event: ext_list::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_list::Event::Toplevel { toplevel } = event {
            state.toplevels.push((None, toplevel));
        }
    }

    event_created_child!(State, ext_list::ExtForeignToplevelListV1, [
        ext_list::EVT_TOPLEVEL_OPCODE => (ext_handle::ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ext_handle::ExtForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &ext_handle::ExtForeignToplevelHandleV1,
        event: ext_handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_handle::Event::Identifier { identifier } => {
                if let Some(entry) = state.toplevels.iter_mut().find(|(_, h)| h == handle) {
                    entry.0 = Some(identifier);
                }
            }
            ext_handle::Event::Closed => state.closed.push(handle.id()),
            _ => {}
        }
    }
}

impl Dispatch<source_manager::ExtForeignToplevelImageCaptureSourceManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &source_manager::ExtForeignToplevelImageCaptureSourceManagerV1,
        _: source_manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<capture_source::ExtImageCaptureSourceV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &capture_source::ExtImageCaptureSourceV1,
        _: capture_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<copy_manager::ExtImageCopyCaptureManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &copy_manager::ExtImageCopyCaptureManagerV1,
        _: copy_manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<copy_session::ExtImageCopyCaptureSessionV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &copy_session::ExtImageCopyCaptureSessionV1,
        event: copy_session::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            copy_session::Event::BufferSize { width, height } => {
                state.pending.size = Some((width, height));
            }
            copy_session::Event::ShmFormat {
                format: WEnum::Value(format),
            } => state.pending.formats.push(format),
            copy_session::Event::Done => {
                let mut done = std::mem::take(&mut state.pending);
                done.done = true;
                state.renewed = state.constraints.done;
                state.constraints = done;
            }
            copy_session::Event::Stopped => state.stopped = true,
            _ => {}
        }
    }
}

impl Dispatch<copy_frame::ExtImageCopyCaptureFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &copy_frame::ExtImageCopyCaptureFrameV1,
        event: copy_frame::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let fs = &mut state.frame;
        match event {
            copy_frame::Event::Transform { transform } => {
                fs.transform = match transform {
                    WEnum::Value(t) => u32::from(t),
                    WEnum::Unknown(v) => v,
                };
            }
            copy_frame::Event::Ready => fs.ready = true,
            copy_frame::Event::Failed { reason } => fs.failed = Some(reason),
            _ => {}
        }
    }
}

impl Dispatch<wl_shm::WlShm, ()> for State {
    fn event(
        _: &mut Self,
        _: &wl_shm::WlShm,
        _: wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_shm_pool::WlShmPool, ()> for State {
    fn event(
        _: &mut Self,
        _: &wl_shm_pool::WlShmPool,
        _: wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for State {
    fn event(
        _: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
