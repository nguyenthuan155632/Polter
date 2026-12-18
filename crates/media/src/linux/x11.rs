//! X11 capture: the DAMAGE extension says when the screen changed, MIT-SHM (or plain GetImage
//! when shared memory is not available, e.g. over a network display) reads the output's
//! rectangle of the root window, and XFixes reports the cursor shape and image.
//!
//! One window can be captured instead of an output. The window is a client window as the
//! window manager lists it in `_NET_CLIENT_LIST`, and the picture is its own area, without the
//! frame and title bar the window manager draws around it. With the Composite extension the
//! window is redirected and its own off-screen pixels are read, so other windows covering it
//! or the screen edge do not show in the picture; without Composite its rectangle of the root
//! window is read, covering windows included. A window that draws its own frame (GTK's
//! client-side decorations) names the invisible shadow around it in `_GTK_FRAME_EXTENTS`; that
//! margin is left out, so the picture is the part a person sees, as the app crate's window
//! frame and the input aimed at it are.

use std::collections::HashMap;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

use polter_desktop::{Desktop, Output};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::errors::ReplyError;
use x11rb::protocol::composite::{self, ConnectionExt as _, Redirect};
use x11rb::protocol::damage::{self, ConnectionExt as _};
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::shm::{self, ConnectionExt as _};
use x11rb::protocol::xfixes::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, Drawable, EventMask,
    ImageFormat, ImageOrder, MapState, Pixmap, Window,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

use super::convert::{
    blend_cursor, picture_from_buffer, BufferPool, ByteOrder, CursorSprite, Transform,
};
use super::cursor::{css_from_core_cursor, css_from_xcursor_name, image_fingerprint};
use super::source::{CaptureSource, Control, SourceEvents, SourceOptions, Worker};
use crate::clock::monotonic_host_ns;
use crate::error::MediaError;
use crate::pixel::PixelBuffer;
use crate::policy::CursorReport;

fn lost(e: impl std::fmt::Display) -> MediaError {
    MediaError::Message(format!("The X server connection was lost: {e}"))
}

/// Starts capturing `output` on its own thread.
pub(crate) fn start(
    output: &Output,
    options: SourceOptions,
    events: Arc<dyn SourceEvents>,
) -> Result<Box<dyn CaptureSource>, MediaError> {
    let control = Control::new(options)?;
    // Connect and set up on the caller's thread so that errors reach `begin_feed`.
    let session = Session::open(None, Wanted::Output(output.clone()), Arc::clone(&control))?;
    spawn(session, control, events)
}

/// Starts capturing client window `window` of the X display `display` (`None`: `DISPLAY`) on
/// its own thread. [`MediaError::WindowNotFound`] when the window manager does not list such a
/// window. The capture keeps running when the window is unmapped or destroyed; it then simply
/// delivers no pictures until the window is shown again.
pub(crate) fn start_window(
    display: Option<&str>,
    window: u32,
    options: SourceOptions,
    events: Arc<dyn SourceEvents>,
) -> Result<Box<dyn CaptureSource>, MediaError> {
    let control = Control::new(options)?;
    let session = Session::open(display, Wanted::Window(window), Arc::clone(&control))?;
    spawn(session, control, events)
}

fn spawn(
    session: Session,
    control: Arc<Control>,
    events: Arc<dyn SourceEvents>,
) -> Result<Box<dyn CaptureSource>, MediaError> {
    let worker = Worker::spawn("x11-capture", Arc::clone(&control), move || {
        let mut session = session;
        if let Err(error) = session.run(&*events) {
            if !session.control.stopped() {
                events.failed(error);
            }
        }
    })?;
    Ok(Box::new(worker))
}

/// The pixel size of client window `window` of the X display `display` (`None`: `DISPLAY`);
/// `None` when the window manager does not list such a window (closed, or never a client
/// window). One pixel is one point on X11.
pub(crate) fn window_size(
    display: Option<&str>,
    window: u32,
) -> Result<Option<(u32, u32)>, MediaError> {
    let (conn, screen_num) = connect(display)?;
    let root = conn.setup().roots[screen_num].root;
    if !is_listed_client(&conn, root, window)? {
        return Ok(None);
    }
    let geometry = conn.get_geometry(window).map_err(lost)?.reply();
    let geometry = match geometry {
        Ok(g) => g,
        Err(ReplyError::X11Error(_)) => return Ok(None),
        Err(e) => return Err(lost(e)),
    };
    let extents = shadow_extents(&conn, window, frame_extents_atom(&conn)?)?;
    let (_, _, width, height) = shown_part((geometry.width, geometry.height), extents);
    Ok(Some((u32::from(width), u32::from(height))))
}

/// The `_GTK_FRAME_EXTENTS` atom, or `NONE` when no client ever named it.
fn frame_extents_atom(conn: &RustConnection) -> Result<Atom, MediaError> {
    Ok(conn
        .intern_atom(true, b"_GTK_FRAME_EXTENTS")
        .map_err(lost)?
        .reply()
        .map_err(lost)?
        .atom)
}

/// The invisible margin a client-side decorated window keeps around what it shows, from
/// `_GTK_FRAME_EXTENTS`: left, right, top and bottom; zeros without one (or once the window
/// is gone).
fn shadow_extents(
    conn: &RustConnection,
    window: Window,
    atom: Atom,
) -> Result<[u32; 4], MediaError> {
    if atom == x11rb::NONE {
        return Ok([0; 4]);
    }
    let reply = conn
        .get_property(false, window, atom, AtomEnum::CARDINAL, 0, 4)
        .map_err(lost)?
        .reply();
    let reply = match reply {
        Ok(reply) => reply,
        Err(ReplyError::X11Error(_)) => return Ok([0; 4]),
        Err(e) => return Err(lost(e)),
    };
    Ok(match reply.value32().map(Iterator::collect::<Vec<u32>>) {
        Some(v) if v.len() == 4 => [v[0], v[1], v[2], v[3]],
        _ => [0; 4],
    })
}

/// The part of a window of `size` that is shown, as (left, top, width, height) within it:
/// all of it less the shadow `extents` (left, right, top, bottom), or all of it when the
/// extents would leave nothing.
fn shown_part(size: (u16, u16), extents: [u32; 4]) -> (u16, u16, u16, u16) {
    let [left, right, top, bottom] = extents;
    let (width, height) = (u32::from(size.0), u32::from(size.1));
    let inner_width = width.saturating_sub(left.saturating_add(right));
    let inner_height = height.saturating_sub(top.saturating_add(bottom));
    if inner_width == 0 || inner_height == 0 {
        return (0, 0, size.0, size.1);
    }
    // Every value is at most the window's own u16 size here.
    (
        left as u16,
        top as u16,
        inner_width as u16,
        inner_height as u16,
    )
}

/// One picture of client window `window` of the X display `display` (`None`: `DISPLAY`) at its
/// own size, without the cursor. [`MediaError::WindowNotFound`] when the window is not listed
/// or not shown now.
pub(crate) fn window_picture(
    display: Option<&str>,
    window: u32,
) -> Result<PixelBuffer, MediaError> {
    let control = Control::new(SourceOptions {
        fps: 1,
        show_cursor: false,
    })?;
    let mut session = Session::open(display, Wanted::Window(window), control)?;
    let Area::Window(area) = &session.area else {
        return Err(MediaError::WindowNotFound);
    };
    if !area.viewable {
        return Err(MediaError::WindowNotFound);
    }
    if area.composite && !session.compositor_running()? {
        // The window was redirected just now: give its client a moment to paint the parts other
        // windows covered until then (they hold what was on screen there before).
        session
            .conn
            .get_input_focus()
            .map_err(lost)?
            .reply()
            .map_err(lost)?;
        std::thread::sleep(Duration::from_millis(50));
    }
    session.grab()?.ok_or(MediaError::WindowNotFound)
}

fn connect(display: Option<&str>) -> Result<(RustConnection, usize), MediaError> {
    x11rb::connect(display)
        .map_err(|e| MediaError::Message(format!("Cannot connect to the X server: {e}")))
}

/// Whether `window` may be captured: a window the window manager lists as a client. Without a
/// list (no EWMH window manager) any window but the root is accepted.
fn is_listed_client(conn: &RustConnection, root: Window, window: u32) -> Result<bool, MediaError> {
    if window == root || window == 0 {
        return Ok(false);
    }
    let atom = conn
        .intern_atom(true, b"_NET_CLIENT_LIST")
        .map_err(lost)?
        .reply()
        .map_err(lost)?
        .atom;
    if atom == x11rb::NONE {
        return Ok(true);
    }
    let reply = conn
        .get_property(false, root, atom, AtomEnum::WINDOW, 0, u32::MAX / 4)
        .map_err(lost)?
        .reply()
        .map_err(lost)?;
    let Some(clients) = reply.value32() else {
        return Ok(true);
    };
    let clients: Vec<u32> = clients.collect();
    Ok(clients.is_empty() || clients.contains(&window))
}

/// Shared memory segment attached to the X server.
struct Segment {
    id: u32,
    ptr: *mut u8,
    len: usize,
}

// SAFETY: The mapping is owned by the capture thread; the pointer is never shared.
unsafe impl Send for Segment {}

impl Segment {
    fn create(conn: &RustConnection, len: usize) -> Option<Segment> {
        let name = c"polter-x11-capture";
        // SAFETY: memfd_create with a valid C string; the result is checked.
        let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        // SAFETY: `fd` is a new descriptor owned by nothing else.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: Resizing our own memfd.
        if unsafe { libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) } != 0 {
            return None;
        }
        // SAFETY: Maps `len` bytes of our memfd shared; the result is checked.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return None;
        }
        // Owns the mapping from here on, so every early return unmaps it.
        let mut segment = Segment {
            id: 0,
            ptr: ptr.cast(),
            len,
        };
        segment.id = conn.generate_id().ok()?;
        conn.shm_attach_fd(segment.id, fd, false)
            .ok()?
            .check()
            .ok()?;
        Some(segment)
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: The mapping is `len` bytes long and lives until `drop`; the X server writes
        // it only during a ShmGetImage request, which has completed when this is read.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for Segment {
    fn drop(&mut self) {
        // SAFETY: Unmaps exactly the mapping created in `create`.
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}

/// What a session is asked to capture.
enum Wanted {
    Output(Output),
    Window(u32),
}

/// What a session captures.
enum Area {
    Output(Output),
    Window(WindowArea),
}

/// The captured window and what is known about it.
struct WindowArea {
    id: Window,
    /// Read through Composite (the window's own pixels) rather than from the root window.
    composite: bool,
    /// The window's off-screen pixels while it is shown (Composite only), named lazily.
    pixmap: Option<Pixmap>,
    /// Byte order of the window's own pixels (Composite only).
    order: ByteOrder,
    /// `_GTK_FRAME_EXTENTS`, or `NONE`.
    extents_atom: Atom,
    /// Where the shown part starts within the window (past a client-side shadow).
    left: u16,
    top: u16,
    /// Size of the shown part: what is captured.
    width: u16,
    height: u16,
    viewable: bool,
    gone: bool,
}

impl WindowArea {
    /// Looks the window up, asks for its structure events and, with Composite, redirects it.
    fn open(
        conn: &RustConnection,
        screen_num: usize,
        window: u32,
        has_composite: bool,
    ) -> Result<WindowArea, MediaError> {
        let setup = conn.setup();
        let screen = &setup.roots[screen_num];
        if !is_listed_client(conn, screen.root, window)? {
            return Err(MediaError::WindowNotFound);
        }
        let not_found = |e: ReplyError| match e {
            ReplyError::X11Error(_) => MediaError::WindowNotFound,
            other => lost(other),
        };
        let attributes = conn
            .get_window_attributes(window)
            .map_err(lost)?
            .reply()
            .map_err(not_found)?;
        let geometry = conn
            .get_geometry(window)
            .map_err(lost)?
            .reply()
            .map_err(not_found)?;
        // A window of a colour format that cannot be read directly is read from the root.
        let own_order = pixel_order(setup, screen, geometry.depth, attributes.visual).ok();
        let composite = has_composite && own_order.is_some();
        conn.change_window_attributes(
            window,
            &ChangeWindowAttributesAux::new()
                .event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE),
        )
        .map_err(lost)?
        .check()
        .map_err(not_found)?;
        let extents_atom = frame_extents_atom(conn)?;
        let (left, top, width, height) = shown_part(
            (geometry.width, geometry.height),
            shadow_extents(conn, window, extents_atom)?,
        );
        if composite {
            // Redirections are counted per client and end with the connection.
            conn.composite_redirect_window(window, Redirect::AUTOMATIC)
                .map_err(lost)?;
        }
        Ok(WindowArea {
            id: window,
            composite,
            pixmap: None,
            order: own_order.unwrap_or(ByteOrder::Bgrx),
            extents_atom,
            left,
            top,
            width,
            height,
            viewable: attributes.map_state == MapState::VIEWABLE,
            gone: false,
        })
    }
}

struct Session {
    conn: RustConnection,
    screen_num: usize,
    root: Window,
    area: Area,
    control: Arc<Control>,
    /// Byte order of the root window's pixels.
    order: ByteOrder,
    damage: u32,
    has_shm: bool,
    segment: Option<Segment>,
    pool: BufferPool,
    cursor_names: HashMap<u32, &'static str>,
    last_shape: Option<&'static str>,
    drawn_pointer: Option<(i16, i16)>,
}

impl Session {
    fn open(
        display: Option<&str>,
        wanted: Wanted,
        control: Arc<Control>,
    ) -> Result<Session, MediaError> {
        let (conn, screen_num) = connect(display)?;
        let setup = conn.setup();
        let screen = setup
            .roots
            .get(screen_num)
            .ok_or_else(|| MediaError::Message("The X server reported no screen.".into()))?;
        let root = screen.root;
        let order = pixel_order(setup, screen, screen.root_depth, screen.root_visual)?;
        let has = |name: &'static str| {
            conn.extension_information(name)
                .map(|info| info.is_some())
                .unwrap_or(false)
        };
        if !has(damage::X11_EXTENSION_NAME) || !has(xfixes::X11_EXTENSION_NAME) {
            return Err(MediaError::Message(
                "The X server lacks the DAMAGE or XFIXES extension needed for screen capture."
                    .into(),
            ));
        }
        conn.xfixes_query_version(5, 0)
            .map_err(lost)?
            .reply()
            .map_err(lost)?;
        conn.damage_query_version(1, 1)
            .map_err(lost)?
            .reply()
            .map_err(lost)?;
        let has_composite = matches!(&wanted, Wanted::Window(_))
            && has(composite::X11_EXTENSION_NAME)
            && conn
                .composite_query_version(0, 4)
                .ok()
                .and_then(|c| c.reply().ok())
                // NameWindowPixmap came with 0.2.
                .is_some_and(|v| (v.major_version, v.minor_version) >= (0, 2));
        let area = match wanted {
            Wanted::Output(output) => {
                if has(randr::X11_EXTENSION_NAME) {
                    let _ = conn.randr_query_version(1, 3).map(|c| c.reply());
                    let _ = conn.randr_select_input(
                        root,
                        randr::NotifyMask::SCREEN_CHANGE
                            | randr::NotifyMask::CRTC_CHANGE
                            | randr::NotifyMask::OUTPUT_CHANGE,
                    );
                }
                Area::Output(output)
            }
            Wanted::Window(window) => {
                Area::Window(WindowArea::open(&conn, screen_num, window, has_composite)?)
            }
        };
        // The window's own pixels change with it; the root's with everything on screen.
        let damaged = match &area {
            Area::Window(w) if w.composite => w.id,
            _ => root,
        };
        let damage = conn.generate_id().map_err(lost)?;
        conn.damage_create(damage, damaged, damage::ReportLevel::NON_EMPTY)
            .map_err(lost)?;
        conn.xfixes_select_cursor_input(root, xfixes::CursorNotifyMask::DISPLAY_CURSOR)
            .map_err(lost)?;
        let has_shm = has(shm::X11_EXTENSION_NAME)
            && conn
                .shm_query_version()
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some_and(|v| (v.major_version, v.minor_version) >= (1, 2));
        conn.flush().map_err(lost)?;
        Ok(Session {
            conn,
            screen_num,
            root,
            area,
            control,
            order,
            damage,
            has_shm,
            segment: None,
            pool: BufferPool::default(),
            cursor_names: HashMap::new(),
            last_shape: None,
            drawn_pointer: None,
        })
    }

    /// The pixel size of what is captured.
    fn size(&self) -> (usize, usize) {
        match &self.area {
            Area::Output(o) => (o.pixel_width as usize, o.pixel_height as usize),
            Area::Window(w) => (usize::from(w.width), usize::from(w.height)),
        }
    }

    /// Whether `window` is the captured window.
    fn watches(&self, window: Window) -> bool {
        matches!(&self.area, Area::Window(w) if w.id == window)
    }

    /// Whether `atom` of `window` is the captured window's shadow margin.
    fn watches_extents(&self, window: Window, atom: Atom) -> bool {
        matches!(&self.area, Area::Window(w)
            if w.id == window && w.extents_atom != x11rb::NONE && w.extents_atom == atom)
    }

    fn run(&mut self, events: &dyn SourceEvents) -> Result<(), MediaError> {
        let fd = self.conn.stream().as_raw_fd();
        let mut dirty = true;
        let mut geometry_changed = false;
        let mut window_changed = false;
        let mut next_allowed = Instant::now();
        let mut next_pointer_check = Instant::now();
        self.report_cursor(None, events)?;
        let (width, height) = self.size();
        events.resized(width, height);
        loop {
            if self.control.stopped() {
                return Ok(());
            }
            while let Some(event) = self.conn.poll_for_event().map_err(lost)? {
                match event {
                    Event::DamageNotify(_) => dirty = true,
                    Event::XfixesCursorNotify(ev) => self.report_cursor(Some(ev.name), events)?,
                    Event::RandrScreenChangeNotify(_) | Event::RandrNotify(_) => {
                        geometry_changed = true
                    }
                    Event::ConfigureNotify(ev) if self.watches(ev.window) => window_changed = true,
                    Event::MapNotify(ev) if self.watches(ev.window) => window_changed = true,
                    Event::UnmapNotify(ev) if self.watches(ev.window) => window_changed = true,
                    Event::ReparentNotify(ev) if self.watches(ev.window) => window_changed = true,
                    Event::PropertyNotify(ev) if self.watches_extents(ev.window, ev.atom) => {
                        window_changed = true
                    }
                    Event::DestroyNotify(ev) if self.watches(ev.window) => self.window_gone(),
                    // Errors of requests about a window that just went away end up here too.
                    _ => {}
                }
            }
            if geometry_changed {
                geometry_changed = false;
                if self.reload_geometry(events)? {
                    dirty = true;
                }
            }
            if window_changed {
                window_changed = false;
                self.reload_window(events)?;
                dirty = true;
            }
            let now = Instant::now();
            if self.control.show_cursor() && now >= next_pointer_check {
                next_pointer_check = now + self.control.frame_interval();
                let pointer = self.conn.query_pointer(self.root).map_err(lost)?;
                let pointer = pointer.reply().map_err(lost)?;
                if self.drawn_pointer != Some((pointer.root_x, pointer.root_y)) {
                    dirty = true;
                }
            } else if !self.control.show_cursor() && self.drawn_pointer.is_some() {
                self.drawn_pointer = None;
                dirty = true;
            }
            if dirty && now >= next_allowed {
                dirty = false;
                next_allowed = now + self.control.frame_interval();
                // Clear the damage before reading, so changes during the read are seen again.
                self.conn
                    .damage_subtract(self.damage, x11rb::NONE, x11rb::NONE)
                    .map_err(lost)?;
                let stamp = monotonic_host_ns();
                if let Some(image) = self.grab()? {
                    events.frame(image, stamp);
                }
                continue;
            }
            let mut timeout: Option<Duration> = None;
            if dirty {
                timeout = Some(next_allowed.saturating_duration_since(now));
            }
            if self.control.show_cursor() {
                let wait = next_pointer_check.saturating_duration_since(now);
                timeout = Some(timeout.map_or(wait, |t| t.min(wait)));
            }
            self.conn.flush().map_err(lost)?;
            self.control.wait(fd, timeout)?;
        }
    }

    /// Re-reads the output after a RandR change. True when the picture size or place changed.
    fn reload_geometry(&mut self, events: &dyn SourceEvents) -> Result<bool, MediaError> {
        let Area::Output(output) = &self.area else {
            return Ok(false);
        };
        let list = polter_desktop::outputs_of(&Desktop::X11).map_err(MediaError::Message)?;
        let Some(next) = list.into_iter().find(|o| o.id == output.id) else {
            return Err(MediaError::DisplayUnavailable);
        };
        if next == *output {
            return Ok(false);
        }
        let resized =
            (next.pixel_width, next.pixel_height) != (output.pixel_width, output.pixel_height);
        self.area = Area::Output(next);
        if resized {
            self.drop_segment();
            let (width, height) = self.size();
            events.resized(width, height);
        }
        Ok(true)
    }

    /// Re-reads the window after it was mapped, unmapped, moved, resized or reparented, or its
    /// shadow margin changed. Its off-screen pixels are named again at the next read: the
    /// server replaces them on such changes.
    fn reload_window(&mut self, events: &dyn SourceEvents) -> Result<(), MediaError> {
        let Area::Window(window) = &mut self.area else {
            return Ok(());
        };
        if window.gone {
            return Ok(());
        }
        if let Some(pixmap) = window.pixmap.take() {
            self.conn.free_pixmap(pixmap).map_err(lost)?;
        }
        let attributes = self.conn.get_window_attributes(window.id).map_err(lost)?;
        let geometry = self.conn.get_geometry(window.id).map_err(lost)?;
        let (attributes, geometry) = match (attributes.reply(), geometry.reply()) {
            (Ok(a), Ok(g)) => (a, g),
            (Err(ReplyError::X11Error(_)), _) | (_, Err(ReplyError::X11Error(_))) => {
                // Destroyed; its DestroyNotify is on the way.
                self.window_gone();
                return Ok(());
            }
            (Err(e), _) | (_, Err(e)) => return Err(lost(e)),
        };
        window.viewable = attributes.map_state == MapState::VIEWABLE;
        let extents = shadow_extents(&self.conn, window.id, window.extents_atom)?;
        let (left, top, width, height) = shown_part((geometry.width, geometry.height), extents);
        (window.left, window.top) = (left, top);
        if (width, height) != (window.width, window.height) {
            window.width = width;
            window.height = height;
            events.resized(usize::from(width), usize::from(height));
        }
        Ok(())
    }

    /// The window was destroyed: nothing more is read. The session stays until stopped; the
    /// window watch moves the stream elsewhere.
    fn window_gone(&mut self) {
        if let Area::Window(window) = &mut self.area {
            window.gone = true;
            window.viewable = false;
            if let Some(pixmap) = window.pixmap.take() {
                let _ = self.conn.free_pixmap(pixmap);
            }
        }
    }

    /// Whether a compositing manager runs on the screen (it keeps every window's pixels).
    fn compositor_running(&self) -> Result<bool, MediaError> {
        let name = format!("_NET_WM_CM_S{}", self.screen_num);
        let atom = self
            .conn
            .intern_atom(false, name.as_bytes())
            .map_err(lost)?
            .reply()
            .map_err(lost)?
            .atom;
        let owner = self
            .conn
            .get_selection_owner(atom)
            .map_err(lost)?
            .reply()
            .map_err(lost)?
            .owner;
        Ok(owner != x11rb::NONE)
    }

    /// Detaches and frees the shared memory segment (it no longer fits the output).
    fn drop_segment(&mut self) {
        if let Some(segment) = self.segment.take() {
            let _ = self.conn.shm_detach(segment.id);
        }
    }

    /// A new picture of what is captured; `None` when there is nothing to read now.
    fn grab(&mut self) -> Result<Option<PixelBuffer>, MediaError> {
        enum Plan {
            Root(i32, i32, u32, u32),
            Pixmap(i32, i32, u32, u32, ByteOrder),
            WindowOnRoot,
        }
        let plan = match &self.area {
            Area::Output(o) => Plan::Root(o.x, o.y, o.pixel_width, o.pixel_height),
            Area::Window(window) if window.gone || !window.viewable => return Ok(None),
            Area::Window(window) if window.composite => Plan::Pixmap(
                i32::from(window.left),
                i32::from(window.top),
                u32::from(window.width),
                u32::from(window.height),
                window.order,
            ),
            Area::Window(_) => Plan::WindowOnRoot,
        };
        let (image, origin) = match plan {
            Plan::Root(x, y, w, h) => {
                let order = self.order;
                (self.read(self.root, x, y, w, h, order)?, (x, y))
            }
            Plan::Pixmap(x, y, w, h, order) => {
                let Some(pixmap) = self.window_pixmap()? else {
                    return Ok(None);
                };
                let image = self.read(pixmap, x, y, w, h, order)?;
                let origin = if self.control.show_cursor() {
                    self.window_origin()?
                } else {
                    None
                };
                (image, origin.unwrap_or_default())
            }
            Plan::WindowOnRoot => {
                let Some(origin) = self.window_origin()? else {
                    return Ok(None);
                };
                (self.read_from_root(origin)?, origin)
            }
        };
        let Some(mut image) = image else {
            return Ok(None);
        };
        if self.control.show_cursor() {
            image = self.draw_cursor(image, origin)?;
        }
        Ok(Some(image))
    }

    /// The captured window's off-screen pixels, named if not yet; `None` when the server has
    /// none now (the window was just unmapped or destroyed).
    fn window_pixmap(&mut self) -> Result<Option<Pixmap>, MediaError> {
        let Area::Window(window) = &mut self.area else {
            return Ok(None);
        };
        if let Some(pixmap) = window.pixmap {
            return Ok(Some(pixmap));
        }
        let pixmap = self.conn.generate_id().map_err(lost)?;
        match self
            .conn
            .composite_name_window_pixmap(window.id, pixmap)
            .map_err(lost)?
            .check()
        {
            Ok(()) => {
                window.pixmap = Some(pixmap);
                Ok(Some(pixmap))
            }
            Err(ReplyError::X11Error(_)) => Ok(None),
            Err(e) => Err(lost(e)),
        }
    }

    /// Where the top-left corner of the captured window's shown part is on the root window;
    /// `None` when it is gone.
    fn window_origin(&self) -> Result<Option<(i32, i32)>, MediaError> {
        let Area::Window(window) = &self.area else {
            return Ok(None);
        };
        let left = i16::try_from(window.left).unwrap_or(0);
        let top = i16::try_from(window.top).unwrap_or(0);
        match self
            .conn
            .translate_coordinates(window.id, self.root, left, top)
            .map_err(lost)?
            .reply()
        {
            Ok(r) => Ok(Some((i32::from(r.dst_x), i32::from(r.dst_y)))),
            Err(ReplyError::X11Error(_)) => Ok(None),
            Err(e) => Err(lost(e)),
        }
    }

    /// The captured window's rectangle of the root window at `origin`. Parts outside the
    /// screen are black; nothing when none of it is on the screen.
    fn read_from_root(&mut self, origin: (i32, i32)) -> Result<Option<PixelBuffer>, MediaError> {
        let Area::Window(window) = &self.area else {
            return Ok(None);
        };
        let (w, h) = (i32::from(window.width), i32::from(window.height));
        let root = match self.conn.get_geometry(self.root).map_err(lost)?.reply() {
            Ok(g) => (i32::from(g.width), i32::from(g.height)),
            Err(e) => return Err(lost(e)),
        };
        let Some((x0, y0, x1, y1)) = clip_to_screen(origin, (w, h), root) else {
            return Ok(None);
        };
        let order = self.order;
        let Some(part) = self.read(self.root, x0, y0, (x1 - x0) as u32, (y1 - y0) as u32, order)?
        else {
            return Ok(None);
        };
        if (part.width(), part.height()) == (w as usize, h as usize) {
            return Ok(Some(part));
        }
        let (w, h) = (w as usize, h as usize);
        let mut storage = self.pool.take(w * h * 4);
        let Some(bytes) = Arc::get_mut(&mut storage) else {
            return Ok(None);
        };
        bytes.fill(0);
        let (left, top) = ((x0 - origin.0) as usize, (y0 - origin.1) as usize);
        let row = part.width() * 4;
        for y in 0..part.height() {
            let from = &part.bytes()[y * part.stride()..y * part.stride() + row];
            let at = (top + y) * w * 4 + left * 4;
            bytes[at..at + row].copy_from_slice(from);
        }
        self.pool.keep(&storage);
        Ok(Some(PixelBuffer::from_bgrx(w, h, w * 4, storage)))
    }

    /// Reads a rectangle of `drawable` into a BGRX picture, through shared memory when the
    /// server offers it. `None` when the server refused (the drawable changed under us; the
    /// event saying so follows).
    fn read(
        &mut self,
        drawable: Drawable,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        order: ByteOrder,
    ) -> Result<Option<PixelBuffer>, MediaError> {
        let (Ok(x), Ok(y), Ok(w16), Ok(h16)) = (
            i16::try_from(x),
            i16::try_from(y),
            u16::try_from(w),
            u16::try_from(h),
        ) else {
            return Ok(None);
        };
        let (w, h) = (w as usize, h as usize);
        let len = w * h * 4;
        if len == 0 {
            return Ok(None);
        }
        if self.segment.as_ref().is_some_and(|s| s.len < len) {
            self.drop_segment();
        }
        if self.has_shm && self.segment.is_none() {
            self.segment = Segment::create(&self.conn, len);
            if self.segment.is_none() {
                // Shared memory does not reach the server (remote display, sandbox).
                self.has_shm = false;
            }
        }
        let image = if let Some(segment) = &self.segment {
            let reply = self
                .conn
                .shm_get_image(
                    drawable,
                    x,
                    y,
                    w16,
                    h16,
                    !0,
                    ImageFormat::Z_PIXMAP.into(),
                    segment.id,
                    0,
                )
                .map_err(lost)?
                .reply();
            match reply {
                Ok(_) => picture_from_buffer(
                    segment.bytes(),
                    w,
                    h,
                    w * 4,
                    order,
                    Transform::Normal,
                    false,
                    &mut self.pool,
                ),
                Err(ReplyError::X11Error(_)) => return Ok(None),
                Err(e) => return Err(lost(e)),
            }
        } else {
            let reply = self
                .conn
                .get_image(ImageFormat::Z_PIXMAP, drawable, x, y, w16, h16, !0)
                .map_err(lost)?
                .reply();
            match reply {
                Ok(r) => picture_from_buffer(
                    &r.data,
                    w,
                    h,
                    w * 4,
                    order,
                    Transform::Normal,
                    false,
                    &mut self.pool,
                ),
                Err(ReplyError::X11Error(_)) => return Ok(None),
                Err(e) => return Err(lost(e)),
            }
        };
        Ok(image)
    }

    /// Draws the current cursor into a picture the pool just handed out; the picture's top-left
    /// corner is at `origin` on the root window.
    fn draw_cursor(
        &mut self,
        picture: PixelBuffer,
        origin: (i32, i32),
    ) -> Result<PixelBuffer, MediaError> {
        let cursor = self
            .conn
            .xfixes_get_cursor_image()
            .map_err(lost)?
            .reply()
            .map_err(lost)?;
        self.drawn_pointer = Some((cursor.x, cursor.y));
        let (w, h, stride) = (picture.width(), picture.height(), picture.stride());
        let mut storage = Arc::clone(picture.shared_bytes());
        drop(picture);
        // The pool keeps one reference; copy if the encoder still holds another.
        let bytes = Arc::make_mut(&mut storage);
        blend_cursor(
            bytes,
            w,
            h,
            stride,
            &CursorSprite {
                pixels: &cursor.cursor_image,
                width: usize::from(cursor.width),
                height: usize::from(cursor.height),
                left: i64::from(cursor.x) - i64::from(cursor.xhot) - i64::from(origin.0),
                top: i64::from(cursor.y) - i64::from(cursor.yhot) - i64::from(origin.1),
            },
        );
        Ok(PixelBuffer::from_bgrx(w, h, stride, storage))
    }

    /// Reports the cursor shape named by `atom` (or the current one) if it changed. Unnamed
    /// cursors (no cursor theme) are recognized by their image.
    fn report_cursor(
        &mut self,
        atom: Option<u32>,
        events: &dyn SourceEvents,
    ) -> Result<(), MediaError> {
        let shape = match atom {
            Some(atom) if atom != 0 => match self.cursor_names.get(&atom) {
                Some(shape) => shape,
                None => {
                    let name = self
                        .conn
                        .get_atom_name(atom)
                        .map_err(lost)?
                        .reply()
                        .map(|r| String::from_utf8_lossy(&r.name).into_owned())
                        .unwrap_or_default();
                    let shape = css_from_xcursor_name(&name);
                    self.cursor_names.insert(atom, shape);
                    shape
                }
            },
            _ => {
                let c = self
                    .conn
                    .xfixes_get_cursor_image_and_name()
                    .map_err(lost)?
                    .reply()
                    .map_err(lost)?;
                if c.name.is_empty() {
                    css_from_core_cursor(image_fingerprint(
                        c.width,
                        c.height,
                        c.xhot,
                        c.yhot,
                        &c.cursor_image,
                    ))
                } else {
                    css_from_xcursor_name(&String::from_utf8_lossy(&c.name))
                }
            }
        };
        if self.last_shape != Some(shape) {
            self.last_shape = Some(shape);
            events.cursor(CursorReport::Shape(shape));
        }
        Ok(())
    }
}

/// The part of a `size` rectangle at `origin` that lies on a screen of `screen` size, as
/// (left, top, right, bottom); `None` when no part does.
fn clip_to_screen(
    origin: (i32, i32),
    size: (i32, i32),
    screen: (i32, i32),
) -> Option<(i32, i32, i32, i32)> {
    let x0 = origin.0.max(0);
    let y0 = origin.1.max(0);
    let x1 = origin.0.saturating_add(size.0).min(screen.0);
    let y1 = origin.1.saturating_add(size.1).min(screen.1);
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1, y1))
}

/// Byte order of pixels of `depth` with `visual`; only 24/32-bit true colour is supported.
fn pixel_order(
    setup: &x11rb::protocol::xproto::Setup,
    screen: &x11rb::protocol::xproto::Screen,
    depth: u8,
    visual_id: u32,
) -> Result<ByteOrder, MediaError> {
    let unsupported = |what: String| {
        MediaError::Message(format!(
            "The X screen uses {what}; screen capture needs 24- or 32-bit colour."
        ))
    };
    let bpp = setup
        .pixmap_formats
        .iter()
        .find(|f| f.depth == depth)
        .map(|f| f.bits_per_pixel)
        .unwrap_or(0);
    if bpp != 32 || (depth != 24 && depth != 32) {
        return Err(unsupported(format!(
            "{depth}-bit colour ({bpp} bits per pixel)"
        )));
    }
    let visual = screen
        .allowed_depths
        .iter()
        .filter(|d| d.depth == depth)
        .flat_map(|d| d.visuals.iter())
        .find(|v| v.visual_id == visual_id)
        .ok_or_else(|| unsupported("an unknown visual".into()))?;
    let lsb = setup.image_byte_order == ImageOrder::LSB_FIRST;
    match (visual.red_mask, visual.green_mask, visual.blue_mask, lsb) {
        (0x00ff_0000, 0x0000_ff00, 0x0000_00ff, true) => Ok(ByteOrder::Bgrx),
        (0x0000_00ff, 0x0000_ff00, 0x00ff_0000, true) => Ok(ByteOrder::Rgbx),
        (r, g, b, _) => Err(unsupported(format!(
            "colour masks {r:#x}/{g:#x}/{b:#x} with {} byte order",
            if lsb { "LSB" } else { "MSB" }
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::xvfb::{wait_for, Client, VirtualDisplay};
    use std::sync::Mutex;
    use x11rb::protocol::xproto::ConfigureWindowAux;

    const RED: u32 = 0xff_0000;
    const BLUE: u32 = 0x00_00ff;
    const WAIT: Duration = Duration::from_secs(5);

    /// Records what a capture reports.
    #[derive(Default)]
    struct Seen {
        frames: Mutex<Vec<PixelBuffer>>,
        sizes: Mutex<Vec<(usize, usize)>>,
        failures: Mutex<Vec<String>>,
    }

    impl SourceEvents for Seen {
        fn frame(&self, image: PixelBuffer, _timestamp_ns: i64) {
            self.frames.lock().unwrap().push(image);
        }
        fn cursor(&self, _report: CursorReport) {}
        fn resized(&self, width: usize, height: usize) {
            self.sizes.lock().unwrap().push((width, height));
        }
        fn failed(&self, error: MediaError) {
            self.failures.lock().unwrap().push(error.to_string());
        }
    }

    impl Seen {
        fn count(&self) -> usize {
            self.frames.lock().unwrap().len()
        }

        /// The first picture after the first `after` of size `size`.
        fn frame_after(&self, after: usize, size: (usize, usize)) -> Option<PixelBuffer> {
            wait_for(WAIT, || {
                let frames = self.frames.lock().unwrap();
                frames
                    .iter()
                    .skip(after)
                    .find(|f| (f.width(), f.height()) == size)
                    .cloned()
            })
        }
    }

    /// The (red, green, blue) of a pixel.
    fn rgb(picture: &PixelBuffer, x: usize, y: usize) -> (u8, u8, u8) {
        let at = y * picture.stride() + x * 4;
        let p = &picture.bytes()[at..at + 3];
        (p[2], p[1], p[0])
    }

    /// Whether every 7th pixel of the picture is `colour`.
    fn all(picture: &PixelBuffer, colour: (u8, u8, u8)) -> bool {
        (0..picture.height()).step_by(7).all(|y| {
            (0..picture.width())
                .step_by(7)
                .all(|x| rgb(picture, x, y) == colour)
        })
    }

    fn options() -> SourceOptions {
        SourceOptions {
            fps: 60,
            show_cursor: false,
        }
    }

    #[test]
    fn a_covered_window_is_captured_whole_and_followed() {
        let Some(display) = VirtualDisplay::start() else {
            return;
        };
        let name = Some(display.name.as_str());
        let client = Client::connect(&display);
        let red = client.window(40, 40, 200, 120, RED);
        // Covers the red window from (60, 20) to its right and bottom edges.
        let blue = client.window(100, 60, 200, 200, BLUE);
        assert_eq!(window_size(name, red).unwrap(), Some((200, 120)));
        assert_eq!(window_size(name, 0x7fff_fff0).unwrap(), None);
        assert_eq!(window_size(name, client.root).unwrap(), None);

        let seen = Arc::new(Seen::default());
        let mut source = start_window(name, red, options(), seen.clone()).unwrap();
        let first = seen.frame_after(0, (200, 120)).expect("a first picture");
        assert!(
            all(&first, (255, 0, 0)),
            "the covered part is the window's own"
        );

        // Moving the window partly off the screen changes nothing in the picture.
        client.configure(red, &ConfigureWindowAux::new().x(-60).y(400));
        let count = seen.count();
        client.configure(red, &ConfigureWindowAux::new().width(150).height(90));
        let resized = seen
            .frame_after(count, (150, 90))
            .expect("a resized picture");
        assert!(all(&resized, (255, 0, 0)));
        assert_eq!(seen.sizes.lock().unwrap().last(), Some(&(150, 90)));

        // Unmapped: no pictures, whatever happens on the screen; mapped again: pictures again.
        client.unmap(red);
        std::thread::sleep(Duration::from_millis(200));
        let count = seen.count();
        client.configure(blue, &ConfigureWindowAux::new().x(0).y(0));
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(seen.count(), count, "no pictures while unmapped");
        client.map(red);
        let back = seen
            .frame_after(count, (150, 90))
            .expect("a picture after mapping");
        assert!(all(&back, (255, 0, 0)));

        // Destroyed: the capture stays quiet and does not fail; the window watch moves on.
        client.destroy(red);
        std::thread::sleep(Duration::from_millis(200));
        let count = seen.count();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(seen.count(), count);
        assert!(seen.failures.lock().unwrap().is_empty());
        assert_eq!(window_size(name, red).unwrap(), None);
        source.stop();
    }

    #[test]
    fn without_composite_the_root_shows_what_covers_the_window() {
        let Some(display) = VirtualDisplay::start() else {
            return;
        };
        let name = Some(display.name.as_str());
        let client = Client::connect(&display);
        let red = client.window(40, 40, 200, 120, RED);
        let _blue = client.window(100, 60, 200, 200, BLUE);
        let control = Control::new(options()).unwrap();

        let mut own = Session::open(name, Wanted::Window(red), Arc::clone(&control)).unwrap();
        let Area::Window(area) = &own.area else {
            panic!("a window session");
        };
        assert!(area.composite, "Xvfb has Composite");
        let picture = own.grab().unwrap().unwrap();
        assert!(all(&picture, (255, 0, 0)));

        let mut root = Session::open(name, Wanted::Window(red), control).unwrap();
        if let Area::Window(area) = &mut root.area {
            area.composite = false;
        }
        let picture = root.grab().unwrap().unwrap();
        assert_eq!((picture.width(), picture.height()), (200, 120));
        assert_eq!(rgb(&picture, 10, 10), (255, 0, 0));
        assert_eq!(rgb(&picture, 80, 40), (0, 0, 255));

        // Partly off the screen: the part outside is black, the picture keeps its size.
        client.configure(red, &ConfigureWindowAux::new().x(-50).y(0));
        client.configure(_blue, &ConfigureWindowAux::new().x(400));
        let picture = root.grab().unwrap().unwrap();
        assert_eq!((picture.width(), picture.height()), (200, 120));
        assert_eq!(rgb(&picture, 10, 10), (0, 0, 0));
        assert_eq!(rgb(&picture, 60, 10), (255, 0, 0));
        let picture = own.grab().unwrap().unwrap();
        assert!(all(&picture, (255, 0, 0)));

        // With the cursor drawn in, the picture keeps the window's size.
        let control = Control::new(SourceOptions {
            fps: 60,
            show_cursor: true,
        })
        .unwrap();
        let mut drawn = Session::open(name, Wanted::Window(red), control).unwrap();
        let picture = drawn.grab().unwrap().unwrap();
        assert_eq!((picture.width(), picture.height()), (200, 120));
        assert!(drawn.drawn_pointer.is_some());
    }

    #[test]
    fn window_manager_frames_are_left_out() {
        let Some(mut display) = VirtualDisplay::start() else {
            return;
        };
        if !display.spawn("openbox") {
            eprintln!("openbox is not installed: test skipped");
            return;
        }
        let name = Some(display.name.clone());
        let name = name.as_deref();
        let client = Client::connect(&display);
        // The window manager is up once it lists clients; wait for it before mapping.
        let probe = client.window(0, 0, 10, 10, BLUE);
        wait_for(WAIT, || client.client_list().contains(&probe).then_some(()))
            .expect("openbox manages windows");
        let red = client.window(200, 150, 200, 120, RED);
        let frame = wait_for(WAIT, || {
            let parent = client.parent(red);
            (parent != client.root && client.client_list().contains(&red)).then_some(parent)
        })
        .expect("the window is framed");
        // Placement and decoration settle a moment after reparenting.
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(window_size(name, red).unwrap(), Some((200, 120)));
        assert_eq!(
            window_size(name, frame).unwrap(),
            None,
            "frames are not clients"
        );
        assert!(matches!(
            start_window(name, frame, options(), Arc::new(Seen::default())),
            Err(MediaError::WindowNotFound)
        ));

        let control = Control::new(options()).unwrap();
        let mut own = Session::open(name, Wanted::Window(red), Arc::clone(&control)).unwrap();
        let picture = own.grab().unwrap().unwrap();
        assert_eq!((picture.width(), picture.height()), (200, 120));
        assert!(all(&picture, (255, 0, 0)));
        let mut root = Session::open(name, Wanted::Window(red), control).unwrap();
        if let Area::Window(area) = &mut root.area {
            area.composite = false;
        }
        let picture = root.grab().unwrap().unwrap();
        assert_eq!((picture.width(), picture.height()), (200, 120));
        assert!(all(&picture, (255, 0, 0)), "no title bar or border");
    }

    /// Sets `_GTK_FRAME_EXTENTS` (left, right, top, bottom) of `window`.
    fn set_shadow(client: &Client, window: Window, extents: [u32; 4]) {
        use x11rb::wrapper::ConnectionExt as _;
        let atom = client
            .conn
            .intern_atom(false, b"_GTK_FRAME_EXTENTS")
            .unwrap()
            .reply()
            .unwrap()
            .atom;
        client
            .conn
            .change_property32(
                x11rb::protocol::xproto::PropMode::REPLACE,
                window,
                atom,
                AtomEnum::CARDINAL,
                &extents,
            )
            .unwrap();
        client.sync();
    }

    #[test]
    fn a_client_side_shadow_is_left_out() {
        let Some(display) = VirtualDisplay::start() else {
            return;
        };
        let name = Some(display.name.as_str());
        let client = Client::connect(&display);
        // A red window whose blue inside is what it shows; the red margin is its "shadow".
        let red = client.window(40, 40, 200, 120, RED);
        let inside = client.conn.generate_id().unwrap();
        client
            .conn
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                inside,
                red,
                10,
                5,
                170,
                100,
                0,
                x11rb::protocol::xproto::WindowClass::INPUT_OUTPUT,
                x11rb::COPY_FROM_PARENT,
                &x11rb::protocol::xproto::CreateWindowAux::new().background_pixel(BLUE),
            )
            .unwrap();
        client.map(inside);
        assert_eq!(window_size(name, red).unwrap(), Some((200, 120)));
        set_shadow(&client, red, [10, 20, 5, 15]);
        assert_eq!(window_size(name, red).unwrap(), Some((170, 100)));

        for composite in [true, false] {
            let control = Control::new(options()).unwrap();
            let mut session = Session::open(name, Wanted::Window(red), control).unwrap();
            if let Area::Window(area) = &mut session.area {
                area.composite &= composite;
            }
            let picture = session.grab().unwrap().unwrap();
            assert_eq!((picture.width(), picture.height()), (170, 100));
            assert!(all(&picture, (0, 0, 255)), "composite {composite}");
        }

        // A running capture follows the margin as the app changes it.
        let seen = Arc::new(Seen::default());
        let mut source = start_window(name, red, options(), seen.clone()).unwrap();
        let first = seen.frame_after(0, (170, 100)).expect("the inside");
        assert!(all(&first, (0, 0, 255)));
        let count = seen.count();
        set_shadow(&client, red, [0, 0, 0, 0]);
        let whole = seen
            .frame_after(count, (200, 120))
            .expect("the whole window");
        assert_eq!(rgb(&whole, 2, 2), (255, 0, 0));
        assert_eq!(rgb(&whole, 50, 50), (0, 0, 255));
        assert_eq!(seen.sizes.lock().unwrap().last(), Some(&(200, 120)));
        source.stop();
    }

    #[test]
    fn a_window_reparented_by_a_late_window_manager_stays_redirected() {
        let Some(mut display) = VirtualDisplay::start() else {
            return;
        };
        let name = Some(display.name.clone());
        let name = name.as_deref();
        let client = Client::connect(&display);
        let red = client.window(40, 40, 200, 120, RED);
        let seen = Arc::new(Seen::default());
        let mut source = start_window(name, red, options(), seen.clone()).unwrap();
        seen.frame_after(0, (200, 120)).expect("a first picture");

        if !display.spawn("openbox") {
            eprintln!("openbox is not installed: test skipped");
            source.stop();
            return;
        }
        wait_for(WAIT, || {
            (client.parent(red) != client.root && client.client_list().contains(&red)).then_some(())
        })
        .expect("openbox framed the window");
        std::thread::sleep(Duration::from_millis(300));
        // Covered by a window the manager leaves alone, right where the red one is now.
        let at = client
            .conn
            .translate_coordinates(red, client.root, 0, 0)
            .unwrap()
            .reply()
            .unwrap();
        let cover = client.conn.generate_id().unwrap();
        client
            .conn
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                cover,
                client.root,
                at.dst_x,
                at.dst_y,
                200,
                120,
                0,
                x11rb::protocol::xproto::WindowClass::INPUT_OUTPUT,
                x11rb::COPY_FROM_PARENT,
                &x11rb::protocol::xproto::CreateWindowAux::new()
                    .background_pixel(BLUE)
                    .override_redirect(1),
            )
            .unwrap();
        client.map(cover);
        std::thread::sleep(Duration::from_millis(200));
        let count = seen.count();
        // A resize makes the capture read the window again.
        client.configure(red, &ConfigureWindowAux::new().width(180));
        let picture = seen
            .frame_after(count, (180, 120))
            .expect("pictures after the reparenting");
        assert!(all(&picture, (255, 0, 0)), "the window's own pixels");
        assert!(seen.failures.lock().unwrap().is_empty());
        source.stop();
    }

    #[test]
    fn a_shadow_that_leaves_nothing_is_ignored() {
        assert_eq!(shown_part((200, 120), [0; 4]), (0, 0, 200, 120));
        assert_eq!(shown_part((200, 120), [10, 20, 5, 15]), (10, 5, 170, 100));
        assert_eq!(shown_part((200, 120), [100, 100, 0, 0]), (0, 0, 200, 120));
        assert_eq!(
            shown_part((200, 120), [u32::MAX, 1, 0, 0]),
            (0, 0, 200, 120)
        );
    }

    #[test]
    fn window_rectangles_are_clipped_to_the_screen() {
        assert_eq!(
            clip_to_screen((10, 20), (100, 50), (640, 480)),
            Some((10, 20, 110, 70))
        );
        assert_eq!(
            clip_to_screen((-30, -5), (100, 50), (640, 480)),
            Some((0, 0, 70, 45))
        );
        assert_eq!(
            clip_to_screen((600, 470), (100, 50), (640, 480)),
            Some((600, 470, 640, 480))
        );
        assert_eq!(clip_to_screen((640, 0), (100, 50), (640, 480)), None);
        assert_eq!(clip_to_screen((-100, 0), (100, 50), (640, 480)), None);
    }

    /// Prints the fingerprint of the current cursor, for building the core cursor table.
    #[test]
    #[ignore = "needs an X display"]
    fn print_cursor_fingerprint() {
        let (conn, _) = x11rb::connect(None).unwrap();
        conn.xfixes_query_version(5, 0).unwrap().reply().unwrap();
        let c = conn
            .xfixes_get_cursor_image_and_name()
            .unwrap()
            .reply()
            .unwrap();
        println!(
            "fingerprint {:#018x} name '{}' {}x{}",
            image_fingerprint(c.width, c.height, c.xhot, c.yhot, &c.cursor_image),
            String::from_utf8_lossy(&c.name),
            c.width,
            c.height
        );
    }

    /// Times whole-output reads; run with `--ignored --nocapture` on a live X display.
    #[test]
    #[ignore = "needs an X display"]
    fn grab_timing() {
        let outputs = polter_desktop::outputs_of(&Desktop::X11).expect("X11 outputs");
        let output = outputs.iter().find(|o| o.primary).expect("primary").clone();
        let options = SourceOptions {
            fps: 60,
            show_cursor: false,
        };
        for shm in [true, false] {
            let mut session = Session::open(
                None,
                Wanted::Output(output.clone()),
                Control::new(options).unwrap(),
            )
            .unwrap();
            session.has_shm &= shm;
            let _ = session.grab().unwrap();
            let rounds = 60;
            let start = Instant::now();
            for _ in 0..rounds {
                assert!(session.grab().unwrap().is_some());
            }
            let ms = start.elapsed().as_secs_f64() * 1000.0 / f64::from(rounds);
            println!(
                "{}x{} via {}: {ms:.2} ms per picture",
                output.pixel_width,
                output.pixel_height,
                if session.segment.is_some() {
                    "MIT-SHM"
                } else {
                    "GetImage"
                }
            );
        }
    }
}
