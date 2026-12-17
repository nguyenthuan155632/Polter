//! X11 capture: the DAMAGE extension says when the screen changed, MIT-SHM (or plain GetImage
//! when shared memory is not available, e.g. over a network display) reads the output's
//! rectangle of the root window, and XFixes reports the cursor shape and image.

use std::collections::HashMap;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

use polter_desktop::{Desktop, Output};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::damage::{self, ConnectionExt as _};
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::shm::{self, ConnectionExt as _};
use x11rb::protocol::xfixes::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat, ImageOrder, Window};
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
    let session = Session::open(output.clone(), Arc::clone(&control))?;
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

struct Session {
    conn: RustConnection,
    root: Window,
    output: Output,
    control: Arc<Control>,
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
    fn open(output: Output, control: Arc<Control>) -> Result<Session, MediaError> {
        let (conn, screen_num) = x11rb::connect(None)
            .map_err(|e| MediaError::Message(format!("Cannot connect to the X server: {e}")))?;
        let setup = conn.setup();
        let screen = setup
            .roots
            .get(screen_num)
            .ok_or_else(|| MediaError::Message("The X server reported no screen.".into()))?;
        let root = screen.root;
        let order = pixel_order(setup, screen)?;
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
        let damage = conn.generate_id().map_err(lost)?;
        conn.damage_create(damage, root, damage::ReportLevel::NON_EMPTY)
            .map_err(lost)?;
        conn.xfixes_select_cursor_input(root, xfixes::CursorNotifyMask::DISPLAY_CURSOR)
            .map_err(lost)?;
        if has(randr::X11_EXTENSION_NAME) {
            let _ = conn.randr_query_version(1, 3).map(|c| c.reply());
            let _ = conn.randr_select_input(
                root,
                randr::NotifyMask::SCREEN_CHANGE
                    | randr::NotifyMask::CRTC_CHANGE
                    | randr::NotifyMask::OUTPUT_CHANGE,
            );
        }
        let has_shm = has(shm::X11_EXTENSION_NAME)
            && conn
                .shm_query_version()
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some_and(|v| (v.major_version, v.minor_version) >= (1, 2));
        conn.flush().map_err(lost)?;
        Ok(Session {
            conn,
            root,
            output,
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

    fn run(&mut self, events: &dyn SourceEvents) -> Result<(), MediaError> {
        let fd = self.conn.stream().as_raw_fd();
        let mut dirty = true;
        let mut geometry_changed = false;
        let mut next_allowed = Instant::now();
        let mut next_pointer_check = Instant::now();
        self.report_cursor(None, events)?;
        events.resized(
            self.output.pixel_width as usize,
            self.output.pixel_height as usize,
        );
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
                    _ => {}
                }
            }
            if geometry_changed {
                geometry_changed = false;
                if self.reload_geometry(events)? {
                    dirty = true;
                }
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
        let list = polter_desktop::outputs_of(&Desktop::X11).map_err(MediaError::Message)?;
        let Some(next) = list.into_iter().find(|o| o.id == self.output.id) else {
            return Err(MediaError::DisplayUnavailable);
        };
        if next == self.output {
            return Ok(false);
        }
        let resized = (next.pixel_width, next.pixel_height)
            != (self.output.pixel_width, self.output.pixel_height);
        self.output = next;
        if resized {
            self.drop_segment();
            events.resized(
                self.output.pixel_width as usize,
                self.output.pixel_height as usize,
            );
        }
        Ok(true)
    }

    /// Detaches and frees the shared memory segment (it no longer fits the output).
    fn drop_segment(&mut self) {
        if let Some(segment) = self.segment.take() {
            let _ = self.conn.shm_detach(segment.id);
        }
    }

    fn grab(&mut self) -> Result<Option<PixelBuffer>, MediaError> {
        let (x, y) = (self.output.x, self.output.y);
        let (w, h) = (
            self.output.pixel_width as usize,
            self.output.pixel_height as usize,
        );
        let (Ok(x), Ok(y), Ok(w16), Ok(h16)) = (
            i16::try_from(x),
            i16::try_from(y),
            u16::try_from(w),
            u16::try_from(h),
        ) else {
            return Ok(None);
        };
        let len = w * h * 4;
        if self.has_shm && self.segment.is_none() {
            self.segment = Segment::create(&self.conn, len);
            if self.segment.is_none() {
                // Shared memory does not reach the server (remote display, sandbox).
                self.has_shm = false;
            }
        }
        let mut image = if let Some(segment) = &self.segment {
            let reply = self
                .conn
                .shm_get_image(
                    self.root,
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
                    self.order,
                    Transform::Normal,
                    false,
                    &mut self.pool,
                ),
                // The size changed under us; the RandR event follows.
                Err(x11rb::errors::ReplyError::X11Error(_)) => return Ok(None),
                Err(e) => return Err(lost(e)),
            }
        } else {
            let reply = self
                .conn
                .get_image(ImageFormat::Z_PIXMAP, self.root, x, y, w16, h16, !0)
                .map_err(lost)?
                .reply();
            match reply {
                Ok(r) => picture_from_buffer(
                    &r.data,
                    w,
                    h,
                    w * 4,
                    self.order,
                    Transform::Normal,
                    false,
                    &mut self.pool,
                ),
                Err(x11rb::errors::ReplyError::X11Error(_)) => return Ok(None),
                Err(e) => return Err(lost(e)),
            }
        };
        if self.control.show_cursor() {
            if let Some(picture) = image.take() {
                image = Some(self.draw_cursor(picture)?);
            }
        }
        Ok(image)
    }

    /// Draws the current cursor into a picture the pool just handed out.
    fn draw_cursor(&mut self, picture: PixelBuffer) -> Result<PixelBuffer, MediaError> {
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
                left: i64::from(cursor.x) - i64::from(cursor.xhot) - i64::from(self.output.x),
                top: i64::from(cursor.y) - i64::from(cursor.yhot) - i64::from(self.output.y),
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

/// Byte order of the root window's pixels; only 24/32-bit true colour is supported.
fn pixel_order(
    setup: &x11rb::protocol::xproto::Setup,
    screen: &x11rb::protocol::xproto::Screen,
) -> Result<ByteOrder, MediaError> {
    let unsupported = |what: String| {
        MediaError::Message(format!(
            "The X screen uses {what}; screen capture needs 24- or 32-bit colour."
        ))
    };
    let depth = screen.root_depth;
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
        .flat_map(|d| d.visuals.iter())
        .find(|v| v.visual_id == screen.root_visual)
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
            let mut session =
                Session::open(output.clone(), Control::new(options).unwrap()).unwrap();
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
