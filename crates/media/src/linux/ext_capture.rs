//! Capture through ext-image-copy-capture-v1 into shared-memory buffers, of one window (a
//! toplevel made a capture source by ext-image-capture-source-v1, found by its number among the
//! toplevels of ext-foreign-toplevel-list-v1, see `toplevel.rs`) or of a whole output. Sway
//! offers toplevel sources from 1.12 and output sources from 1.11; `wlr.rs` uses this for whole
//! outputs where it can. The compositor answers a frame only once the picture changed, so an
//! idle screen costs nothing.
//!
//! The cursor: when the viewer wants it in the picture, the session asks the compositor to
//! paint it (`paint_cursors`). Otherwise a cursor session on the seat's pointer copies the
//! cursor picture, which goes to the viewer as its own cursor. wlroots hands out the cursor
//! picture of an output only while the output shows a hardware cursor; a software cursor is part
//! of the output's picture whatever the options say, so without a cursor picture an output
//! reports the cursor in the video. wlroots never paints the
//! cursor into a window's picture and gives windows no cursor picture: the viewer then shows
//! its default cursor.
//!
//! A stream copies into GPU buffers (DMA-BUF) instead of shared memory where the encoder
//! imports them and the session offers a common layout on the same GPU (`wl_dmabuf.rs`); the
//! cursor copy and the stills of a window stay in shared memory.

use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::time::{Duration, Instant};

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{
    wl_buffer, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool,
};
use wayland_client::{
    delegate_dispatch, event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    WEnum,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1 as ext_handle, ext_foreign_toplevel_list_v1 as ext_list,
};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_foreign_toplevel_image_capture_source_manager_v1 as source_manager,
    ext_image_capture_source_v1 as capture_source,
    ext_output_image_capture_source_manager_v1 as output_source_manager,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_cursor_session_v1 as cursor_session,
    ext_image_copy_capture_frame_v1 as copy_frame,
    ext_image_copy_capture_manager_v1 as copy_manager,
    ext_image_copy_capture_session_v1 as copy_session,
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_feedback_v1, zwp_linux_dmabuf_v1,
};

use super::clock::{wayland_time_ns, FrameStamps};
use super::convert::{picture_from_buffer, BufferPool, ByteOrder, Transform};
use super::cursor::{cursor_from_buffer, picture_scale};
use super::source::{CaptureSource, Control, SourceEvents, SourceOptions, Worker};
use super::toplevel::id_of;
use super::wl_dmabuf::{
    parse_dev_t, parse_modifiers, union, DmabufEvents, DmabufHandler, DmabufState, GpuCapture,
    Offer, Rect, Target as GpuTarget, ZwpLinuxDmabufV1, BUSY_RETRY, ROUTE_CHECK,
};
use super::wlr::{connect, order_of, ShmBuffer};
use crate::clock::monotonic_host_ns;
use crate::error::MediaError;
use crate::pixel::PixelBuffer;
use crate::policy::{CursorImage, CursorReport, CURSOR_SCALE_ONE};

/// Consecutive failed copies before the capture gives up.
const FAILURE_LIMIT: u32 = 8;
/// Round trips waited for the toplevel list and the session's first buffer constraints.
const ROUND_TRIPS: usize = 4;
/// Longest wait for one picture of a still.
const STILL_LIMIT: Duration = Duration::from_secs(2);
/// Wait before the cursor picture is asked for again after a failed copy.
const CURSOR_RETRY: Duration = Duration::from_millis(250);

fn lost(e: impl std::fmt::Display) -> MediaError {
    MediaError::Message(format!("The Wayland compositor connection was lost: {e}"))
}

/// What a capture copies.
#[derive(Clone, Copy)]
enum Target<'a> {
    /// A toplevel by its number from `toplevel::list`.
    Window(u32),
    /// An output by its name.
    Output(&'a str),
}

/// Starts capturing toplevel `window` (a number from `toplevel::list`) on its own thread.
/// [`MediaError::WindowNotFound`] when the compositor does not list it.
pub(crate) fn start(
    window: u32,
    options: SourceOptions,
    events: Arc<dyn SourceEvents>,
) -> Result<Box<dyn CaptureSource>, MediaError> {
    let control = Control::new(options)?;
    let session = Session::open(Target::Window(window), Arc::clone(&control))?
        .ok_or(MediaError::WindowNotFound)?;
    spawn("ext-window-capture", session, control, events)
}

/// Starts capturing `output` on its own thread; `None` when the compositor cannot copy outputs
/// through ext-image-copy-capture (the caller uses wlr-screencopy then).
pub(crate) fn start_output(
    output: &polter_desktop::Output,
    options: SourceOptions,
    events: Arc<dyn SourceEvents>,
) -> Result<Option<Box<dyn CaptureSource>>, MediaError> {
    let control = Control::new(options)?;
    match Session::open(Target::Output(&output.name), Arc::clone(&control))? {
        Some(mut session) => {
            session.logical = Some((output.width, output.height));
            spawn("ext-output-capture", session, control, events).map(Some)
        }
        None => Ok(None),
    }
}

fn spawn(
    name: &str,
    session: Session,
    control: Arc<Control>,
    events: Arc<dyn SourceEvents>,
) -> Result<Box<dyn CaptureSource>, MediaError> {
    let worker = Worker::spawn(name, Arc::clone(&control), move || {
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
    match Session::open(Target::Window(window), control) {
        Ok(session) => Ok(session.and_then(|s| s.state.main.constraints.size)),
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
    let mut session = Session::open(Target::Window(window), Arc::clone(&control))?
        .ok_or(MediaError::WindowNotFound)?;
    session.gpu_allowed = false;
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

/// Which copy session an object belongs to: the picture's or the cursor's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Main,
    Cursor,
}

/// What the session says the buffers must be.
#[derive(Default, Clone)]
struct Constraints {
    size: Option<(u32, u32)>,
    formats: Vec<wl_shm::Format>,
    /// The GPU that GPU buffers must be made on (`dev_t`).
    dmabuf_device: Option<u64>,
    /// DRM formats of GPU buffers and their modifiers.
    dmabuf_formats: Vec<(u32, Vec<u64>)>,
    /// A full set arrived (`done`).
    done: bool,
}

#[derive(Default)]
struct FrameState {
    transform: u32,
    /// What changed since the session's previous frame (around all damage rectangles).
    damage: Option<Rect>,
    /// When the compositor says the picture was presented (`CLOCK_MONOTONIC` on wlroots).
    presented: Option<i64>,
    ready: bool,
    failed: Option<WEnum<copy_frame::FailureReason>>,
}

/// One copy session's state.
#[derive(Default)]
struct Copy {
    /// Being filled by the session's events.
    pending: Constraints,
    /// The last complete set.
    constraints: Constraints,
    /// A new complete set arrived since the buffer was made.
    renewed: bool,
    stopped: bool,
    frame: FrameState,
}

impl Copy {
    /// The shared-memory format to copy into: the first offered one the conversion reads.
    fn format(&self) -> Option<(wl_shm::Format, ByteOrder)> {
        self.constraints
            .formats
            .iter()
            .find_map(|&f| order_of(f).map(|order| (f, order)))
    }

    /// What the session offers for GPU buffers.
    fn gpu_offer(&self) -> Offer {
        Offer {
            device: self.constraints.dmabuf_device,
            formats: self
                .constraints
                .dmabuf_formats
                .iter()
                .map(|(f, mods)| (*f, Some(mods.clone())))
                .collect(),
        }
    }
}

#[derive(Default)]
struct State {
    /// Toplevels by identifier, and their handles.
    toplevels: Vec<(Option<String>, ext_handle::ExtForeignToplevelHandleV1)>,
    closed: Vec<wayland_client::backend::ObjectId>,
    /// Outputs by name.
    outputs: Vec<(Option<String>, wl_output::WlOutput)>,
    main: Copy,
    cursor: Copy,
    /// The seat has a pointer.
    pointer_capable: bool,
    /// The cursor is over the source (cursor session `enter`; on a wlroots output: shown as a
    /// hardware cursor, so not in the output's picture).
    entered: bool,
    /// The cursor hot spot in cursor buffer pixels, for the next cursor picture.
    hotspot: (i32, i32),
    dmabuf: DmabufEvents,
}

impl DmabufState for State {
    fn dmabuf(&mut self) -> &mut DmabufEvents {
        &mut self.dmabuf
    }
}

delegate_dispatch!(State: [zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1: ()] => DmabufHandler);
delegate_dispatch!(State: [zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1: ()] => DmabufHandler);
delegate_dispatch!(State: [zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1: u32] => DmabufHandler);

/// The cursor session on the seat's pointer and the copy of its pictures.
struct CursorCopy {
    pointer: wl_pointer::WlPointer,
    session: cursor_session::ExtImageCopyCaptureCursorSessionV1,
    copy: copy_session::ExtImageCopyCaptureSessionV1,
    buffer: Option<ShmBuffer>,
    frame: Option<copy_frame::ExtImageCopyCaptureFrameV1>,
    fresh_buffer: bool,
    next_request: Instant,
}

impl CursorCopy {
    fn destroy(self) {
        if let Some(f) = self.frame {
            f.destroy();
        }
        drop(self.buffer);
        self.copy.destroy();
        self.session.destroy();
        if self.pointer.version() >= 3 {
            self.pointer.release();
        }
    }
}

/// What the cursor copy found.
enum CursorPicture {
    Image(Arc<CursorImage>),
    /// Larger than a viewer cursor may be: drawn into the video instead.
    TooLarge,
}

struct Session {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    shm: wl_shm::WlShm,
    copies: copy_manager::ExtImageCopyCaptureManagerV1,
    source: capture_source::ExtImageCaptureSourceV1,
    session: copy_session::ExtImageCopyCaptureSessionV1,
    /// `session` was made with `paint_cursors`.
    painting: bool,
    seat: Option<wl_seat::WlSeat>,
    cursor: Option<CursorCopy>,
    /// The compositor stopped the cursor copy: no cursor pictures for this capture.
    cursor_off: bool,
    window: bool,
    /// An output's size in points, against which its picture's size gives the cursor's scale.
    logical: Option<(u32, u32)>,
    /// A window's cursor scale, once looked up.
    window_scale: Option<u32>,
    control: Arc<Control>,
    /// Bound only where the encoder imports GPU buffers.
    dmabuf: Option<ZwpLinuxDmabufV1>,
    /// The stream may copy into GPU buffers (not a still).
    gpu_allowed: bool,
}

fn options(paint: bool) -> copy_manager::Options {
    if paint {
        copy_manager::Options::PaintCursors
    } else {
        copy_manager::Options::empty()
    }
}

impl Session {
    /// `None` for an output when the compositor cannot copy outputs this way.
    fn open(target: Target, control: Arc<Control>) -> Result<Option<Session>, MediaError> {
        let conn = connect()?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(lost)?;
        let qh = queue.handle();
        let window = matches!(target, Target::Window(_));
        // A window needs these; an output falls back to wlr-screencopy without them.
        let absent = |what: &str| {
            if window {
                Err(MediaError::Message(format!(
                    "The compositor does not offer {what}."
                )))
            } else {
                Ok(None)
            }
        };
        let Ok(copies) =
            globals.bind::<copy_manager::ExtImageCopyCaptureManagerV1, _, _>(&qh, 1..=1, ())
        else {
            return absent("ext-image-copy-capture");
        };
        let Ok(shm) = globals.bind::<wl_shm::WlShm, _, _>(&qh, 1..=1, ()) else {
            return absent("wl_shm");
        };
        let seat: Option<wl_seat::WlSeat> = globals.bind(&qh, 1..=5, ()).ok();
        let mut state = State::default();
        let source = match target {
            Target::Window(id) => {
                let Ok(list) =
                    globals.bind::<ext_list::ExtForeignToplevelListV1, _, _>(&qh, 1..=1, ())
                else {
                    return absent("ext-foreign-toplevel-list");
                };
                let Ok(sources) = globals
                    .bind::<source_manager::ExtForeignToplevelImageCaptureSourceManagerV1, _, _>(
                    &qh,
                    1..=1,
                    (),
                ) else {
                    return absent("toplevel capture sources");
                };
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
                        identifier.as_deref().map(id_of) == Some(id)
                            && !state.closed.contains(&handle.id())
                    })
                    .map(|(_, handle)| handle.clone())
                    .ok_or(MediaError::WindowNotFound)?;
                sources.create_source(&handle, &qh, ())
            }
            Target::Output(name) => {
                let Ok(sources) = globals
                    .bind::<output_source_manager::ExtOutputImageCaptureSourceManagerV1, _, _>(
                    &qh,
                    1..=1,
                    (),
                ) else {
                    return Ok(None);
                };
                // Output names come with wl_output 4; older outputs go through wlr-screencopy.
                let mut named = true;
                globals.contents().with_list(|list| {
                    for g in list.iter().filter(|g| g.interface == "wl_output") {
                        if g.version < 4 {
                            named = false;
                            continue;
                        }
                        let index = state.outputs.len();
                        let proxy = globals.registry().bind(g.name, 4, &qh, index);
                        state.outputs.push((None, proxy));
                    }
                });
                if !named {
                    return Ok(None);
                }
                queue.roundtrip(&mut state).map_err(lost)?;
                let output = state
                    .outputs
                    .iter()
                    .find(|(n, _)| n.as_deref() == Some(name))
                    .map(|(_, o)| o.clone())
                    .ok_or(MediaError::DisplayUnavailable)?;
                sources.create_source(&output, &qh, ())
            }
        };
        let painting = control.show_cursor();
        let session = copies.create_session(&source, options(painting), &qh, Role::Main);
        for _ in 0..ROUND_TRIPS {
            queue.roundtrip(&mut state).map_err(lost)?;
            if state.main.constraints.done || state.main.stopped {
                break;
            }
        }
        if state.main.stopped || !state.main.constraints.done {
            return Err(if window {
                MediaError::WindowNotFound
            } else {
                MediaError::DisplayUnavailable
            });
        }
        let dmabuf = super::dmabuf::import_caps()
            .and_then(|_| super::wl_dmabuf::bind(&globals, &mut queue, &mut state));
        Ok(Some(Session {
            conn,
            queue,
            state,
            shm,
            copies,
            source,
            session,
            painting,
            seat,
            cursor: None,
            cursor_off: false,
            window,
            logical: None,
            window_scale: None,
            control,
            dmabuf,
            gpu_allowed: true,
        }))
    }

    /// The error when the compositor stops copying the source.
    fn gone(&self) -> MediaError {
        if self.window {
            MediaError::WindowNotFound
        } else {
            MediaError::DisplayUnavailable
        }
    }

    /// Makes the picture's session again, with or without the cursor painted in.
    fn reopen(&mut self, paint: bool) {
        let qh = self.queue.handle();
        self.session.destroy();
        self.state.main = Copy::default();
        self.session = self
            .copies
            .create_session(&self.source, options(paint), &qh, Role::Main);
        self.painting = paint;
    }

    /// Pixels per point (120ths) of the cursor pictures: an output's picture size against its
    /// size in points (both follow scale changes). wlroots draws the cursor of a window at the
    /// scale of its outputs, which the toplevel protocols do not name: the highest output
    /// scale stands for it.
    fn cursor_scale(&mut self) -> u32 {
        if let (Some(logical), Some(pixels)) = (self.logical, self.state.main.constraints.size) {
            return picture_scale(pixels, logical);
        }
        if !self.window {
            return CURSOR_SCALE_ONE;
        }
        *self.window_scale.get_or_insert_with(|| {
            polter_desktop::outputs_of(&polter_desktop::Desktop::Wlroots)
                .unwrap_or_default()
                .iter()
                .map(|o| picture_scale((o.pixel_width, o.pixel_height), (o.width, o.height)))
                .max()
                .unwrap_or(CURSOR_SCALE_ONE)
        })
    }

    /// Follows the seat's pointer with a cursor session, copies new cursor pictures and
    /// returns the one that arrived.
    fn cursor_step(&mut self, now: Instant) -> Result<Option<CursorPicture>, MediaError> {
        let qh = self.queue.handle();
        if !self.state.pointer_capable || self.cursor_off {
            if let Some(c) = self.cursor.take() {
                c.destroy();
            }
            self.state.entered = false;
            return Ok(None);
        }
        if self.cursor.is_none() {
            let Some(seat) = &self.seat else {
                return Ok(None);
            };
            let pointer = seat.get_pointer(&qh, ());
            let session =
                self.copies
                    .create_pointer_cursor_session(&self.source, &pointer, &qh, ());
            let copy = session.get_capture_session(&qh, Role::Cursor);
            self.state.cursor = Copy::default();
            self.state.entered = false;
            self.cursor = Some(CursorCopy {
                pointer,
                session,
                copy,
                buffer: None,
                frame: None,
                fresh_buffer: true,
                next_request: now,
            });
        }
        let Some(c) = &mut self.cursor else {
            return Ok(None);
        };
        let cs = &mut self.state.cursor;
        if cs.stopped {
            self.cursor_off = true;
            if let Some(c) = self.cursor.take() {
                c.destroy();
            }
            return Ok(None);
        }
        let mut found = None;
        let scale = if c.frame.is_some() && cs.frame.ready {
            Some(self.cursor_scale())
        } else {
            None
        };
        let Some(c) = &mut self.cursor else {
            return Ok(None);
        };
        let cs = &mut self.state.cursor;
        if let Some(f) = &c.frame {
            if cs.frame.ready {
                f.destroy();
                c.frame = None;
                c.fresh_buffer = false;
                if let Some(b) = &c.buffer {
                    let (format, w, h, stride) = b.key;
                    let format = wl_shm::Format::try_from(format).ok();
                    let order = format.and_then(order_of).unwrap_or(ByteOrder::Bgrx);
                    let alpha = matches!(
                        format,
                        Some(wl_shm::Format::Argb8888 | wl_shm::Format::Abgr8888)
                    );
                    found = Some(
                        match cursor_from_buffer(
                            b.bytes(),
                            w as usize,
                            h as usize,
                            stride as usize,
                            order,
                            alpha,
                            Transform::from_wayland(cs.frame.transform),
                            self.state.hotspot,
                            scale.unwrap_or(CURSOR_SCALE_ONE),
                        ) {
                            Some(image) => CursorPicture::Image(image),
                            None => CursorPicture::TooLarge,
                        },
                    );
                }
                // The next copy waits until the cursor picture changes.
                c.next_request = now;
            } else if let Some(reason) = cs.frame.failed {
                f.destroy();
                c.frame = None;
                c.next_request = match reason {
                    WEnum::Value(copy_frame::FailureReason::BufferConstraints) => now,
                    // No cursor picture right now (wlroots: no hardware cursor).
                    _ => now + CURSOR_RETRY,
                };
            }
        }
        if c.frame.is_none() && now >= c.next_request && cs.constraints.done {
            let size = cs.constraints.size.filter(|&(w, h)| w > 0 && h > 0);
            if let (Some((w, h)), Some((format, _))) = (size, cs.format()) {
                let key = (u32::from(format), w, h, w * 4);
                if cs.renewed || c.buffer.as_ref().is_none_or(|b| b.key != key) {
                    drop(c.buffer.take());
                    c.buffer = Some(ShmBuffer::create(&self.shm, &qh, format, w, h, w * 4)?);
                    cs.renewed = false;
                    c.fresh_buffer = true;
                }
                if let Some(b) = &c.buffer {
                    cs.frame = FrameState::default();
                    let f = c.copy.create_frame(&qh, Role::Cursor);
                    f.attach_buffer(&b.buffer);
                    if c.fresh_buffer {
                        f.damage_buffer(0, 0, w as i32, h as i32);
                    }
                    f.capture();
                    c.frame = Some(f);
                }
            }
        }
        Ok(found)
    }

    /// When the cursor copy wants to be asked again; `None` while it waits for the compositor.
    fn cursor_deadline(&self) -> Option<Instant> {
        let c = self.cursor.as_ref()?;
        (c.frame.is_none() && self.state.cursor.constraints.done).then_some(c.next_request)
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
        let mut stamps = FrameStamps::default();
        // The newest usable cursor picture, kept when the cursor leaves the source.
        let mut shape: Option<Arc<CursorImage>> = None;
        let mut too_large = false;
        let mut reported: Option<CursorReport> = None;
        let mut gpu = GpuCapture::new(self.gpu_allowed);
        let mut on_gpu = gpu.active();
        // The GPU buffer the copy in flight goes to.
        let mut in_gpu: Option<usize> = None;
        loop {
            if self.control.stopped() {
                if let Some(f) = frame.take() {
                    f.destroy();
                }
                if let Some(c) = self.cursor.take() {
                    c.destroy();
                }
                self.session.destroy();
                let _ = self.conn.flush();
                return Ok(());
            }
            self.queue.dispatch_pending(&mut self.state).map_err(lost)?;
            if self.state.main.stopped {
                // The window was closed or the output went away.
                return Err(self.gone());
            }
            let now = Instant::now();
            match self.cursor_step(now)? {
                Some(CursorPicture::Image(image)) => {
                    too_large = false;
                    shape = Some(image);
                }
                Some(CursorPicture::TooLarge) => too_large = true,
                None => {}
            }
            let paint = self.control.show_cursor() || too_large;
            if paint != self.painting {
                if let Some(f) = frame.take() {
                    f.destroy();
                }
                drop(buffer.take());
                in_gpu = None;
                gpu.drop_ring();
                self.reopen(paint);
                next_request = now;
            }
            // A cursor that left an output is either elsewhere, hidden or drawn in software
            // (wlroots keeps a cursor in software after painting it in, until its shape
            // changes): in the last two cases the picture shows what there is to see. A
            // window's picture never has the cursor: its last shape stays.
            let report = match &shape {
                _ if self.painting => CursorReport::InVideo,
                Some(image) if self.window || self.state.entered => {
                    CursorReport::Image(Arc::clone(image))
                }
                _ if self.window => CursorReport::Shape("default"),
                _ => CursorReport::InVideo,
            };
            if reported.as_ref() != Some(&report) {
                events.cursor(report.clone());
                reported = Some(report);
            }
            // Back to shared memory (the encoder refused the route, or a copy failed): the
            // next copy damages the whole buffer, so an idle screen still brings a picture.
            if on_gpu && !gpu.active() {
                on_gpu = false;
                fresh_buffer = true;
                if in_gpu.take().is_some() {
                    if let Some(f) = frame.take() {
                        f.destroy();
                    }
                    next_request = now;
                }
            }
            if let Some(f) = &frame {
                let fs = &self.state.main.frame;
                if fs.ready {
                    let interval =
                        i64::try_from(self.control.frame_interval().as_nanos()).unwrap_or(i64::MAX);
                    let stamp = stamps.stamp(fs.presented, monotonic_host_ns(), interval);
                    let transform = Transform::from_wayland(fs.transform);
                    let (rotated, damage) = (fs.transform != 0, fs.damage);
                    f.destroy();
                    frame = None;
                    failures = 0;
                    if let Some(slot) = in_gpu.take() {
                        if rotated {
                            gpu.fall_back(
                                "the compositor rotates the picture it copies to the GPU",
                            );
                        }
                        let picture = gpu
                            .active()
                            .then(|| {
                                gpu.filled(slot, damage);
                                gpu.picture(slot)
                            })
                            .flatten();
                        let Some(picture) = picture else {
                            // Back to memory: a whole copy at once instead of this picture.
                            next_request = Instant::now();
                            continue;
                        };
                        let dims = (picture.width(), picture.height());
                        if size != Some(dims) {
                            size = Some(dims);
                            events.resized(dims.0, dims.1);
                        }
                        events.frame(picture, stamp);
                    } else if let Some(b) = &buffer {
                        fresh_buffer = false;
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
                    let gpu_slot = in_gpu.take();
                    match reason {
                        WEnum::Value(copy_frame::FailureReason::Stopped) => {
                            return Err(self.gone());
                        }
                        // New constraints follow (the source changed size): the next copy
                        // uses them, at once.
                        WEnum::Value(copy_frame::FailureReason::BufferConstraints) => {
                            next_request = Instant::now();
                        }
                        // A copy into a GPU buffer that failed: memory from now on, at once.
                        _ if gpu_slot.is_some() => {
                            if let Some(slot) = gpu_slot {
                                gpu.copy_failed(slot);
                            }
                            next_request = Instant::now();
                        }
                        _ => {
                            failures += 1;
                            if failures >= FAILURE_LIMIT {
                                return Err(MediaError::Message(format!(
                                    "The compositor keeps refusing to copy the {}.",
                                    if self.window { "window" } else { "screen" }
                                )));
                            }
                            next_request =
                                Instant::now() + Duration::from_millis(50 * u64::from(failures));
                        }
                    }
                }
            }
            let now = Instant::now();
            if frame.is_none() && now >= next_request && self.state.main.constraints.done {
                if let Some((w, h)) = self.state.main.constraints.size {
                    if on_gpu {
                        if self.state.main.renewed {
                            gpu.drop_ring();
                        }
                        let offer = self.state.main.gpu_offer();
                        if let Some(choice) = gpu.choose(&offer, true) {
                            match gpu.target(
                                &choice,
                                w,
                                h,
                                self.dmabuf.as_ref(),
                                &mut self.queue,
                                &mut self.state,
                            ) {
                                GpuTarget::Gpu(slot, b) => {
                                    self.state.main.renewed = false;
                                    self.state.main.frame = FrameState::default();
                                    let f = self.session.create_frame(&qh, Role::Main);
                                    f.attach_buffer(&b);
                                    if let Some((x, y, w, h)) = gpu.damage(slot) {
                                        f.damage_buffer(x, y, w, h);
                                    }
                                    f.capture();
                                    requested_at = now;
                                    frame = Some(f);
                                    in_gpu = Some(slot);
                                    continue;
                                }
                                // The shared-memory copy below waits for this too.
                                GpuTarget::Busy => next_request = now + BUSY_RETRY,
                                GpuTarget::Memory => {}
                            }
                        }
                        if !gpu.active() {
                            on_gpu = false;
                            fresh_buffer = true;
                        }
                    }
                }
            }
            if frame.is_none() && now >= next_request && self.state.main.constraints.done {
                if let Some((w, h)) = self.state.main.constraints.size {
                    let (format, _) = self.state.main.format().ok_or_else(|| {
                        MediaError::Message(
                            "The compositor offers no picture format that is supported.".into(),
                        )
                    })?;
                    let key = (u32::from(format), w, h, w * 4);
                    if self.state.main.renewed || buffer.as_ref().is_none_or(|b| b.key != key) {
                        drop(buffer.take());
                        buffer = Some(ShmBuffer::create(&self.shm, &qh, format, w, h, w * 4)?);
                        self.state.main.renewed = false;
                        fresh_buffer = true;
                    }
                    if let Some(b) = &buffer {
                        self.state.main.frame = FrameState::default();
                        let f = self.session.create_frame(&qh, Role::Main);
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
            // While copies wait for damage, only the compositor or the control wakes us, and on
            // the GPU route now and then the look whether the encoder refused it.
            let main_wake = match &frame {
                None => Some(next_request),
                Some(_) if on_gpu => Some(now + ROUTE_CHECK),
                Some(_) => None,
            };
            let wake = match (main_wake, self.cursor_deadline()) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let timeout = wake.map(|at| {
                at.saturating_duration_since(now)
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

impl Dispatch<wl_output::WlOutput, usize> for State {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            if let Some(entry) = state.outputs.get_mut(*index) {
                entry.0 = Some(name);
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities { capabilities } = event {
            state.pointer_capable = match capabilities {
                WEnum::Value(c) => c.contains(wl_seat::Capability::Pointer),
                WEnum::Unknown(bits) => bits & 1 != 0,
            };
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(
        _: &mut Self,
        _: &wl_pointer::WlPointer,
        _: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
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

impl Dispatch<output_source_manager::ExtOutputImageCaptureSourceManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &output_source_manager::ExtOutputImageCaptureSourceManagerV1,
        _: output_source_manager::Event,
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

impl Dispatch<cursor_session::ExtImageCopyCaptureCursorSessionV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &cursor_session::ExtImageCopyCaptureCursorSessionV1,
        event: cursor_session::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // Where the cursor is does not matter: the viewer's own pointer is the position.
        match event {
            cursor_session::Event::Enter => state.entered = true,
            cursor_session::Event::Leave => state.entered = false,
            cursor_session::Event::Hotspot { x, y } => state.hotspot = (x, y),
            _ => {}
        }
    }
}

impl Dispatch<copy_session::ExtImageCopyCaptureSessionV1, Role> for State {
    fn event(
        state: &mut Self,
        _: &copy_session::ExtImageCopyCaptureSessionV1,
        event: copy_session::Event,
        role: &Role,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let copy = match role {
            Role::Main => &mut state.main,
            Role::Cursor => &mut state.cursor,
        };
        match event {
            copy_session::Event::BufferSize { width, height } => {
                copy.pending.size = Some((width, height));
            }
            copy_session::Event::ShmFormat {
                format: WEnum::Value(format),
            } => copy.pending.formats.push(format),
            copy_session::Event::DmabufDevice { device } => {
                copy.pending.dmabuf_device = parse_dev_t(&device);
            }
            copy_session::Event::DmabufFormat { format, modifiers } => copy
                .pending
                .dmabuf_formats
                .push((format, parse_modifiers(&modifiers))),
            copy_session::Event::Done => {
                let mut done = std::mem::take(&mut copy.pending);
                done.done = true;
                copy.renewed = copy.constraints.done;
                copy.constraints = done;
            }
            copy_session::Event::Stopped => copy.stopped = true,
            _ => {}
        }
    }
}

impl Dispatch<copy_frame::ExtImageCopyCaptureFrameV1, Role> for State {
    fn event(
        state: &mut Self,
        _: &copy_frame::ExtImageCopyCaptureFrameV1,
        event: copy_frame::Event,
        role: &Role,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let fs = match role {
            Role::Main => &mut state.main.frame,
            Role::Cursor => &mut state.cursor.frame,
        };
        match event {
            copy_frame::Event::Transform { transform } => {
                fs.transform = match transform {
                    WEnum::Value(t) => u32::from(t),
                    WEnum::Unknown(v) => v,
                };
            }
            copy_frame::Event::PresentationTime {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => fs.presented = Some(wayland_time_ns(tv_sec_hi, tv_sec_lo, tv_nsec)),
            copy_frame::Event::Damage {
                x,
                y,
                width,
                height,
            } => fs.damage = Some(union(fs.damage, (x, y, width, height))),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::wlr::tests::{installed, Sway};
    use polter_desktop::Output;
    use std::sync::Mutex;
    use wayland_client::delegate_noop;
    use wayland_protocols_wlr::virtual_pointer::v1::client::{
        zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
        zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
    };

    const WAIT: Duration = Duration::from_secs(5);
    const SIZE: (u32, u32) = (1280, 720);

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + WAIT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Everything a capture reported.
    #[derive(Default)]
    struct Recorder {
        last: Mutex<Option<PixelBuffer>>,
        frames: AtomicUsize,
        /// Stamp and arrival time of each frame.
        stamps: Mutex<Vec<(i64, i64)>>,
        cursors: Mutex<Vec<CursorReport>>,
    }

    use std::sync::atomic::{AtomicUsize, Ordering};

    impl SourceEvents for Recorder {
        fn frame(&self, image: PixelBuffer, stamp: i64) {
            self.stamps
                .lock()
                .unwrap()
                .push((stamp, monotonic_host_ns()));
            *self.last.lock().unwrap() = Some(image);
            self.frames.fetch_add(1, Ordering::SeqCst);
        }
        fn cursor(&self, report: CursorReport) {
            self.cursors.lock().unwrap().push(report);
        }
        fn resized(&self, _: usize, _: usize) {}
        fn failed(&self, error: MediaError) {
            panic!("capture failed: {error}");
        }
    }

    impl Recorder {
        fn count(&self) -> usize {
            self.frames.load(Ordering::SeqCst)
        }

        fn cursor(&self) -> Option<CursorReport> {
            self.cursors.lock().unwrap().last().cloned()
        }

        /// The newest picture once the compositor had time to show a change: an unchanged
        /// screen brings no new picture.
        fn settled_picture(&self) -> PixelBuffer {
            std::thread::sleep(Duration::from_millis(400));
            self.last.lock().unwrap().clone().unwrap()
        }
    }

    /// The pixels of the 24x24 square below and right of (`x`, `y`).
    fn patch(picture: &PixelBuffer, x: usize, y: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for row in y..y + 24 {
            let at = row * picture.stride() + x * 4;
            out.extend_from_slice(&picture.bytes()[at..at + 24 * 4]);
        }
        out
    }

    struct Nil;

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Nil {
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

    delegate_noop!(Nil: ignore ZwlrVirtualPointerManagerV1);
    delegate_noop!(Nil: ignore ZwlrVirtualPointerV1);

    /// A virtual pointer, as the host's injector makes one; it gives the seat its pointer.
    struct Mover {
        queue: EventQueue<Nil>,
        pointer: ZwlrVirtualPointerV1,
        _conn: Connection,
    }

    impl Mover {
        fn open() -> Mover {
            let conn = connect().unwrap();
            let (globals, mut queue) = registry_queue_init::<Nil>(&conn).unwrap();
            let manager: ZwlrVirtualPointerManagerV1 = globals
                .bind(&queue.handle(), 1..=2, ())
                .expect("virtual pointers");
            let pointer = manager.create_virtual_pointer(None, &queue.handle(), ());
            queue.roundtrip(&mut Nil).unwrap();
            Mover {
                queue,
                pointer,
                _conn: conn,
            }
        }

        fn to(&mut self, x: u32, y: u32) {
            let time = (monotonic_host_ns() / 1_000_000) as u32;
            self.pointer.motion_absolute(time, x, y, SIZE.0, SIZE.1);
            self.pointer.frame();
            self.queue.roundtrip(&mut Nil).unwrap();
        }
    }

    /// Whether the compositor offers every global in `names`.
    fn offers(names: &[&str]) -> bool {
        let conn = connect().unwrap();
        let (globals, _queue) = registry_queue_init::<Nil>(&conn).unwrap();
        globals
            .contents()
            .with_list(|list| names.iter().all(|n| list.iter().any(|g| g.interface == *n)))
    }

    /// Toplevel numbers the compositor lists now.
    fn windows() -> Vec<u32> {
        let conn = connect().unwrap();
        let (globals, mut queue) = registry_queue_init::<State>(&conn).unwrap();
        let _list: ext_list::ExtForeignToplevelListV1 =
            globals.bind(&queue.handle(), 1..=1, ()).unwrap();
        let mut state = State::default();
        for _ in 0..3 {
            queue.roundtrip(&mut state).unwrap();
        }
        state
            .toplevels
            .iter()
            .filter_map(|(identifier, _)| identifier.as_deref().map(id_of))
            .collect()
    }

    /// Frames are stamped no later than they arrive, in order, and mostly with the
    /// compositor's presentation time where it gives one.
    fn check_stamps(recorder: &Recorder, what: &str) {
        let stamps = recorder.stamps.lock().unwrap();
        assert!(
            stamps.windows(2).all(|w| w[1].0 > w[0].0),
            "{what}: stamps in order"
        );
        assert!(
            stamps.iter().all(|(s, a)| s <= a),
            "{what}: stamps not after arrival"
        );
        let presented = stamps.iter().filter(|(s, a)| s < a).count();
        let lead: Vec<i64> = stamps.iter().map(|(s, a)| (a - s) / 1000).collect();
        println!(
            "{what}: {presented} of {} frames carry the presentation time; arrival minus \
             stamp (us): {lead:?}",
            stamps.len()
        );
    }

    fn output() -> Output {
        Output {
            id: 1,
            name: "HEADLESS-1".into(),
            x: 0,
            y: 0,
            width: SIZE.0,
            height: SIZE.1,
            pixel_width: SIZE.0,
            pixel_height: SIZE.1,
            refresh_mhz: 60_000,
            primary: true,
        }
    }

    /// Whole-output capture on a headless Sway: through ext-image-copy-capture where Sway
    /// offers output sources (1.11 and later), else wlr-screencopy. Without the cursor asked
    /// for in the picture, either the viewer gets the cursor picture and the picture has no
    /// cursor (a hardware cursor, which the headless outputs of wlroots 0.20 have), or the
    /// cursor is in the picture and the viewer is told so. A new cursor shape (over a terminal)
    /// is sent again; asking for the cursor mid-stream paints it in; losing and getting back
    /// the pointer keeps the capture going.
    #[test]
    fn output_capture_on_sway() {
        let Some(mut sway) = Sway::start("ext-output") else {
            eprintln!("skipped: sway is not installed");
            return;
        };
        let ext = offers(&[
            "ext_output_image_capture_source_manager_v1",
            "ext_image_copy_capture_manager_v1",
        ]);
        println!("output sources offered: {ext}");
        let mut mover = Mover::open();
        mover.to(100, 100);
        let recorder = Arc::new(Recorder::default());
        let options = SourceOptions {
            fps: 30,
            show_cursor: false,
        };
        let mut source =
            super::super::wlr::start(&output(), options, Arc::clone(&recorder) as _).unwrap();
        wait_for("pictures", || recorder.count() > 0);
        let cursor_in_picture = |mover: &mut Mover| {
            mover.to(640, 360);
            let over = recorder.settled_picture();
            mover.to(100, 100);
            let away = recorder.settled_picture();
            assert_eq!((over.width(), over.height()), (1280, 720));
            patch(&over, 640, 360) != patch(&away, 640, 360)
        };
        let in_picture = cursor_in_picture(&mut mover);
        let report = recorder.cursor();
        println!("show_cursor off: cursor in picture {in_picture}, report {report:?}");
        let arrow = match report {
            Some(CursorReport::InVideo) => {
                assert!(in_picture, "the cursor is in the video");
                None
            }
            Some(CursorReport::Image(image)) => {
                assert!(!in_picture, "the viewer draws the cursor");
                assert!(image.png_base64.starts_with("iVBORw0KGgo"), "a PNG");
                assert_eq!(image.scale, CURSOR_SCALE_ONE);
                println!("cursor picture hot spot ({}, {})", image.hot_x, image.hot_y);
                Some(image)
            }
            other => panic!("unexpected cursor report {other:?}"),
        };
        if let Some(arrow) = &arrow {
            // Over a terminal the cursor is an I-beam: a new picture, sent once.
            if installed("foot") && sway.client("foot", &[]) {
                std::thread::sleep(Duration::from_millis(500));
                mover.to(640, 400);
                let changed = |r: Option<CursorReport>| match r {
                    Some(CursorReport::Image(i)) => i.id != arrow.id,
                    _ => false,
                };
                wait_for("a new cursor picture", || changed(recorder.cursor()));
                if let Some(CursorReport::Image(beam)) = recorder.cursor() {
                    println!("over foot: hot spot ({}, {})", beam.hot_x, beam.hot_y);
                }
                mover.to(5, 5);
                std::thread::sleep(Duration::from_millis(300));
                let images: Vec<u64> = recorder
                    .cursors
                    .lock()
                    .unwrap()
                    .iter()
                    .filter_map(|r| match r {
                        CursorReport::Image(i) => Some(i.id),
                        _ => None,
                    })
                    .collect();
                assert!(
                    images.windows(2).all(|w| w[0] != w[1]),
                    "each change sent once"
                );
            }
        }
        source.set_show_cursor(true);
        let before = recorder.count();
        assert!(
            cursor_in_picture(&mut mover),
            "cursor painted when asked for"
        );
        assert!(recorder.count() > before, "pictures after switching");
        assert_eq!(recorder.cursor(), Some(CursorReport::InVideo));
        source.set_show_cursor(false);
        // wlroots keeps the cursor in software until its shape changes.
        let consistent = |in_picture: bool, what: &str| {
            let report = recorder.cursor();
            let kind = match &report {
                Some(CursorReport::Image(_)) => "picture",
                Some(CursorReport::InVideo) => "in video",
                _ => "other",
            };
            println!("{what}: cursor in picture {in_picture}, report {kind}");
            match report {
                Some(CursorReport::InVideo) => assert!(in_picture, "{what}: cursor in the video"),
                Some(CursorReport::Image(_)) => {
                    assert!(!in_picture, "{what}: no cursor in the video")
                }
                other => panic!("{what}: unexpected cursor report {other:?}"),
            }
        };
        consistent(cursor_in_picture(&mut mover), "show_cursor off again");
        // A new shape brings the hardware cursor back.
        mover.to(2, 2);
        std::thread::sleep(Duration::from_millis(300));
        consistent(cursor_in_picture(&mut mover), "after a new shape");
        // The seat loses its pointer and gets a new one.
        drop(mover);
        std::thread::sleep(Duration::from_millis(300));
        let mut mover = Mover::open();
        consistent(cursor_in_picture(&mut mover), "with a new pointer");
        source.stop();
        check_stamps(&recorder, if ext { "ext output" } else { "wlr-screencopy" });
    }

    /// Width and height of a base64 PNG, from its header.
    fn png_size(png: &str) -> (u32, u32) {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut bytes = Vec::new();
        for group in png.as_bytes()[..32].chunks(4) {
            let n = group.iter().fold(0u32, |n, c| {
                (n << 6) | ALPHABET.iter().position(|a| a == c).unwrap() as u32
            });
            bytes.extend_from_slice(&n.to_be_bytes()[1..]);
        }
        let word = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
        (word(16), word(20))
    }

    /// On a scale 2 output the cursor picture is drawn at twice its size in points and goes to
    /// the viewer with scale 2, so the viewer shows it at its size in points. Needs Sway 1.11
    /// or later for output sources (skipped otherwise).
    #[test]
    fn cursor_pictures_carry_the_output_scale_on_sway() {
        let config = "output HEADLESS-1 mode 2560x1440 position 0 0 scale 2\n";
        let Some(_sway) = Sway::start_with("ext-scale", config) else {
            eprintln!("skipped: sway is not installed");
            return;
        };
        if !offers(&[
            "ext_output_image_capture_source_manager_v1",
            "ext_image_copy_capture_manager_v1",
        ]) {
            eprintln!("skipped: Sway too old for output sources");
            return;
        }
        let mut mover = Mover::open();
        mover.to(100, 100);
        let recorder = Arc::new(Recorder::default());
        let options = SourceOptions {
            fps: 30,
            show_cursor: false,
        };
        let scaled = Output {
            pixel_width: 2 * SIZE.0,
            pixel_height: 2 * SIZE.1,
            ..output()
        };
        let mut source =
            super::super::wlr::start(&scaled, options, Arc::clone(&recorder) as _).unwrap();
        wait_for("pictures", || recorder.count() > 0);
        mover.to(640, 360);
        let picture = recorder.settled_picture();
        assert_eq!((picture.width(), picture.height()), (2560, 1440));
        match recorder.cursor() {
            Some(CursorReport::Image(image)) => {
                let (w, h) = png_size(&image.png_base64);
                let message = crate::policy::cursor_image_message(&image, true);
                println!(
                    "scale 2: cursor picture {w}x{h}, hot spot ({}, {}), scale {}, message \
                     ends {}",
                    image.hot_x,
                    image.hot_y,
                    image.scale,
                    &message[message.len() - 12..]
                );
                assert_eq!(image.scale, 240);
                assert!(message.ends_with(",\"scale\":2}"));
            }
            Some(CursorReport::InVideo) => {
                println!("scale 2: the cursor is in the video here, no picture to check")
            }
            other => panic!("unexpected cursor report {other:?}"),
        }
        source.stop();
    }

    /// Window capture on a headless Sway 1.12 or later (skipped on older ones): wlroots never
    /// paints the cursor into a window's picture and gives windows no cursor picture, so the
    /// viewer shows its default cursor unless it asked for the cursor in the picture.
    #[test]
    fn window_capture_on_sway() {
        let Some(mut sway) = Sway::start("ext-window") else {
            eprintln!("skipped: sway is not installed");
            return;
        };
        if !installed("foot")
            || !offers(&[
                "ext_foreign_toplevel_list_v1",
                "ext_foreign_toplevel_image_capture_source_manager_v1",
                "ext_image_copy_capture_manager_v1",
            ])
        {
            eprintln!("skipped: no foot, or Sway too old for window capture");
            return;
        }
        let mut mover = Mover::open();
        mover.to(100, 100);
        assert!(sway.client("foot", &[]));
        let mut found = Vec::new();
        wait_for("the window", || {
            found = windows();
            !found.is_empty()
        });
        let recorder = Arc::new(Recorder::default());
        let options = SourceOptions {
            fps: 30,
            show_cursor: false,
        };
        let mut source = start(found[0], options, Arc::clone(&recorder) as _).unwrap();
        wait_for("pictures", || recorder.count() > 0);
        let check = |mover: &mut Mover, what: &str| {
            mover.to(640, 360);
            let over = recorder.settled_picture();
            mover.to(100, 100);
            let away = recorder.settled_picture();
            let (w, h) = (over.width(), over.height());
            // Where (640, 360) on the output falls in the window, roughly its middle.
            let (x, y) = (w / 2, h / 2);
            let in_picture = patch(&over, x, y) != patch(&away, x, y);
            println!(
                "{what}: {w}x{h}, cursor in picture {in_picture}, report {:?}",
                recorder.cursor()
            );
            in_picture
        };
        let in_picture = check(&mut mover, "show_cursor off");
        assert!(!in_picture, "no cursor in the window picture");
        match recorder.cursor() {
            Some(CursorReport::Shape("default") | CursorReport::Image(_)) => {}
            other => panic!("unexpected cursor report {other:?}"),
        }
        source.set_show_cursor(true);
        check(&mut mover, "show_cursor on");
        assert_eq!(recorder.cursor(), Some(CursorReport::InVideo));
        source.set_show_cursor(false);
        check(&mut mover, "show_cursor off again");
        assert_ne!(recorder.cursor(), Some(CursorReport::InVideo));
        source.stop();
        check_stamps(&recorder, "ext window");
    }
}
