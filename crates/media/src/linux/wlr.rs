//! Capture of whole outputs on wlroots compositors. Where the compositor copies outputs through
//! ext-image-copy-capture-v1 (Sway 1.11 and later) `ext_capture.rs` does it, and can hand the
//! cursor picture to the viewer. Elsewhere this copies through wlr-screencopy-unstable-v1 into
//! shared-memory buffers: after the first picture every request uses `copy_with_damage`, which
//! the compositor answers only once the output changed, so an idle screen costs nothing, and
//! the compositor draws the cursor into the picture (`overlay_cursor`) because wlr-screencopy
//! does not tell clients the cursor shape.

use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

use polter_desktop::Output;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1, zwlr_screencopy_manager_v1,
};

use super::clock::{wayland_time_ns, FrameStamps};
use super::convert::{picture_from_buffer, BufferPool, ByteOrder, Transform};
use super::source::{CaptureSource, Control, SourceEvents, SourceOptions, Worker};
use crate::clock::monotonic_host_ns;
use crate::error::MediaError;
use crate::policy::CursorReport;

/// Consecutive failed copies before the capture gives up.
const FAILURE_LIMIT: u32 = 8;

fn lost(e: impl std::fmt::Display) -> MediaError {
    MediaError::Message(format!("The Wayland compositor connection was lost: {e}"))
}

/// The compositor named by `WAYLAND_DISPLAY` (in tests, the one a test started).
pub(super) fn connect() -> Result<Connection, MediaError> {
    #[cfg(test)]
    if let Some(path) = tests::DISPLAY.with(|d| d.borrow().clone()) {
        let stream = std::os::unix::net::UnixStream::connect(path)
            .map_err(|e| MediaError::Message(format!("Cannot connect to the compositor: {e}")))?;
        return Connection::from_socket(stream)
            .map_err(|e| MediaError::Message(format!("Cannot connect to the compositor: {e}")));
    }
    Connection::connect_to_env()
        .map_err(|e| MediaError::Message(format!("Cannot connect to the Wayland compositor: {e}")))
}

/// Starts capturing `output` on its own thread.
pub(crate) fn start(
    output: &Output,
    options: SourceOptions,
    events: Arc<dyn SourceEvents>,
) -> Result<Box<dyn CaptureSource>, MediaError> {
    if let Some(source) = super::ext_capture::start_output(output, options, Arc::clone(&events))? {
        return Ok(source);
    }
    let control = Control::new(options)?;
    let session = Session::open(&output.name, Arc::clone(&control))?;
    let worker = Worker::spawn("wlr-capture", Arc::clone(&control), move || {
        let mut session = session;
        if let Err(error) = session.run(&*events) {
            if !session.control.stopped() {
                events.failed(error);
            }
        }
    })?;
    Ok(Box::new(worker))
}

#[derive(Default)]
struct Head {
    global: u32,
    proxy: Option<wl_output::WlOutput>,
    name: Option<String>,
    transform: u32,
}

#[derive(Default)]
struct FrameState {
    /// Offered shared-memory buffer: format, width, height, stride.
    shm: Option<(WEnum<wl_shm::Format>, u32, u32, u32)>,
    buffer_done: bool,
    y_invert: bool,
    /// When the compositor says the picture was presented (`CLOCK_MONOTONIC` on wlroots).
    presented: Option<i64>,
    ready: bool,
    failed: bool,
}

#[derive(Default)]
struct State {
    heads: Vec<Head>,
    removed: Vec<u32>,
    frame: FrameState,
}

/// A shared-memory buffer the compositor copies pictures into; also used by the window
/// capture of `ext_capture.rs`.
pub(super) struct ShmBuffer {
    pool: wl_shm_pool::WlShmPool,
    pub(super) buffer: wl_buffer::WlBuffer,
    ptr: *mut u8,
    len: usize,
    pub(super) key: (u32, u32, u32, u32),
}

// SAFETY: The mapping is owned by the capture thread; the pointer is never shared.
unsafe impl Send for ShmBuffer {}

impl ShmBuffer {
    pub(super) fn create<D>(
        shm: &wl_shm::WlShm,
        qh: &QueueHandle<D>,
        format: wl_shm::Format,
        width: u32,
        height: u32,
        stride: u32,
    ) -> Result<ShmBuffer, MediaError>
    where
        D: Dispatch<wl_shm_pool::WlShmPool, ()> + Dispatch<wl_buffer::WlBuffer, ()> + 'static,
    {
        let len = stride as usize * height as usize;
        let size =
            i32::try_from(len).map_err(|_| MediaError::Message("Picture too large.".into()))?;
        let fail =
            |what: &str| MediaError::System(format!("{what}: {}", std::io::Error::last_os_error()));
        // SAFETY: memfd_create with a valid C string; the result is checked.
        let fd = unsafe { libc::memfd_create(c"polter-screencopy".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(fail("memfd_create"));
        }
        // SAFETY: `fd` is a new descriptor owned by nothing else.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: Resizing our own memfd.
        if unsafe { libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) } != 0 {
            return Err(fail("ftruncate"));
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
            return Err(fail("mmap"));
        }
        let pool = shm.create_pool(fd.as_fd(), size, qh, ());
        let buffer = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            stride as i32,
            format,
            qh,
            (),
        );
        Ok(ShmBuffer {
            pool,
            buffer,
            ptr: ptr.cast(),
            len,
            key: (u32::from(format), width, height, stride),
        })
    }

    pub(super) fn bytes(&self) -> &[u8] {
        // SAFETY: The mapping is `len` bytes long and lives until `drop`; the compositor has
        // finished writing once `ready` arrived, which is when this is read.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for ShmBuffer {
    fn drop(&mut self) {
        self.buffer.destroy();
        self.pool.destroy();
        // SAFETY: Unmaps exactly the mapping created in `create`.
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}

struct Session {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    shm: wl_shm::WlShm,
    manager: zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
    head: usize,
    control: Arc<Control>,
    /// Never wait for damage (timing tests).
    full_copies: bool,
}

impl Session {
    fn open(name: &str, control: Arc<Control>) -> Result<Session, MediaError> {
        let conn = connect()?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(lost)?;
        let qh = queue.handle();
        let manager: zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1 =
            globals.bind(&qh, 1..=3, ()).map_err(|_| {
                MediaError::Message("The compositor does not offer wlr-screencopy.".into())
            })?;
        let shm: wl_shm::WlShm = globals
            .bind(&qh, 1..=1, ())
            .map_err(|_| MediaError::Message("The compositor does not offer wl_shm.".into()))?;
        let xdg: Option<zxdg_output_manager_v1::ZxdgOutputManagerV1> =
            globals.bind(&qh, 2..=3, ()).ok();
        let mut state = State::default();
        globals.contents().with_list(|list| {
            for g in list.iter().filter(|g| g.interface == "wl_output") {
                let index = state.heads.len();
                let proxy: wl_output::WlOutput =
                    globals
                        .registry()
                        .bind(g.name, g.version.min(4), &qh, index);
                if let Some(xdg) = &xdg {
                    xdg.get_xdg_output(&proxy, &qh, index);
                }
                state.heads.push(Head {
                    global: g.name,
                    proxy: Some(proxy),
                    ..Head::default()
                });
            }
        });
        for _ in 0..2 {
            queue.roundtrip(&mut state).map_err(lost)?;
        }
        let head = state
            .heads
            .iter()
            .position(|h| h.name.as_deref() == Some(name))
            .ok_or(MediaError::DisplayUnavailable)?;
        Ok(Session {
            conn,
            queue,
            state,
            shm,
            manager,
            head,
            control,
            full_copies: false,
        })
    }

    fn run(&mut self, events: &dyn SourceEvents) -> Result<(), MediaError> {
        let qh = self.queue.handle();
        let Some(output) = self.state.heads[self.head].proxy.clone() else {
            return Err(MediaError::DisplayUnavailable);
        };
        let global = self.state.heads[self.head].global;
        let use_damage_ok = self.manager.version() >= 2 && !self.full_copies;
        let mut pool = BufferPool::default();
        let mut buffer: Option<ShmBuffer> = None;
        let mut frame: Option<zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1> = None;
        let mut copied = false;
        let mut use_damage = false;
        let mut next_request = Instant::now();
        let mut requested_at = Instant::now();
        let mut failures = 0u32;
        let mut size: Option<(usize, usize)> = None;
        let mut stamps = FrameStamps::default();
        events.cursor(CursorReport::InVideo);
        loop {
            if self.control.stopped() {
                if let Some(f) = frame.take() {
                    f.destroy();
                }
                let _ = self.conn.flush();
                return Ok(());
            }
            self.queue.dispatch_pending(&mut self.state).map_err(lost)?;
            if self.state.removed.contains(&global) {
                return Err(MediaError::DisplayUnavailable);
            }
            if let Some(f) = &frame {
                let fs = &self.state.frame;
                let offers_done = fs.buffer_done || f.version() < 3;
                if !copied && fs.shm.is_some() && offers_done {
                    let Some((format, w, h, stride)) = fs.shm else {
                        continue;
                    };
                    let WEnum::Value(format) = format else {
                        return Err(MediaError::Message(
                            "The compositor offers an unknown picture format.".into(),
                        ));
                    };
                    if order_of(format).is_none() {
                        return Err(MediaError::Message(format!(
                            "The compositor offers the picture format {format:?}, which is not \
                             supported."
                        )));
                    }
                    let key = (u32::from(format), w, h, stride);
                    if buffer.as_ref().is_none_or(|b| b.key != key) {
                        drop(buffer.take());
                        buffer = Some(ShmBuffer::create(&self.shm, &qh, format, w, h, stride)?);
                    }
                    if let Some(b) = &buffer {
                        if use_damage {
                            f.copy_with_damage(&b.buffer);
                        } else {
                            f.copy(&b.buffer);
                        }
                    }
                    copied = true;
                } else if fs.ready {
                    let interval =
                        i64::try_from(self.control.frame_interval().as_nanos()).unwrap_or(i64::MAX);
                    let stamp = stamps.stamp(fs.presented, monotonic_host_ns(), interval);
                    let y_invert = fs.y_invert;
                    let transform = Transform::from_wayland(self.state.heads[self.head].transform);
                    if let Some(f) = frame.take() {
                        f.destroy();
                    }
                    failures = 0;
                    use_damage = use_damage_ok;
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
                            y_invert,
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
                } else if fs.failed {
                    if let Some(f) = frame.take() {
                        f.destroy();
                    }
                    failures += 1;
                    // A failed copy happens when the output changed size or went away; take
                    // the next picture whole so the new buffer offer is used.
                    use_damage = false;
                    if failures >= FAILURE_LIMIT {
                        return Err(MediaError::Message(
                            "The compositor keeps refusing to copy the screen.".into(),
                        ));
                    }
                    next_request = Instant::now() + Duration::from_millis(50 * u64::from(failures));
                }
            }
            let now = Instant::now();
            if frame.is_none() && now >= next_request {
                self.state.frame = FrameState::default();
                copied = false;
                requested_at = now;
                frame = Some(self.manager.capture_output(1, &output, &qh, ()));
                continue;
            }
            // While a copy waits for damage, only the compositor or a stop wakes us.
            let timeout = frame
                .is_none()
                .then(|| next_request.saturating_duration_since(now));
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

/// Byte order of a shared-memory format the conversion reads; `None` for any other format.
pub(super) fn order_of(format: wl_shm::Format) -> Option<ByteOrder> {
    match format {
        wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888 => Some(ByteOrder::Bgrx),
        wl_shm::Format::Xbgr8888 | wl_shm::Format::Abgr8888 => Some(ByteOrder::Rgbx),
        _ => None,
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        state: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::GlobalRemove { name } = event {
            state.removed.push(name);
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
        let Some(head) = state.heads.get_mut(*index) else {
            return;
        };
        match event {
            wl_output::Event::Geometry { transform, .. } => {
                head.transform = match transform {
                    WEnum::Value(t) => u32::from(t),
                    WEnum::Unknown(v) => v,
                };
            }
            wl_output::Event::Name { name } => head.name = Some(name),
            _ => {}
        }
    }
}

impl Dispatch<zxdg_output_manager_v1::ZxdgOutputManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &zxdg_output_manager_v1::ZxdgOutputManagerV1,
        _: zxdg_output_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, usize> for State {
    fn event(
        state: &mut Self,
        _: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_output_v1::Event::Name { name } = event {
            if let Some(head) = state.heads.get_mut(*index) {
                head.name.get_or_insert(name);
            }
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

impl Dispatch<zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
        _: zwlr_screencopy_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let fs = &mut state.frame;
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format,
                width,
                height,
                stride,
            } => fs.shm = Some((format, width, height, stride)),
            zwlr_screencopy_frame_v1::Event::BufferDone => fs.buffer_done = true,
            zwlr_screencopy_frame_v1::Event::Flags { flags } => {
                fs.y_invert = match flags {
                    WEnum::Value(f) => f.contains(zwlr_screencopy_frame_v1::Flags::YInvert),
                    WEnum::Unknown(bits) => bits & 1 != 0,
                };
            }
            zwlr_screencopy_frame_v1::Event::Ready {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => {
                fs.presented = Some(wayland_time_ns(tv_sec_hi, tv_sec_lo, tv_nsec));
                fs.ready = true;
            }
            zwlr_screencopy_frame_v1::Event::Failed => fs.failed = true,
            _ => {}
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};

    thread_local! {
        /// The compositor socket [`connect`] uses on this thread instead of `WAYLAND_DISPLAY`.
        pub(in crate::linux) static DISPLAY: RefCell<Option<PathBuf>> =
            const { RefCell::new(None) };
    }

    pub(in crate::linux) fn installed(program: &str) -> bool {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .any(|dir| dir.join(program).is_file())
    }

    /// A private headless Sway (`sway` with a 1280x720 output) that this thread's captures
    /// connect to; stopped and cleaned up on drop.
    pub(in crate::linux) struct Sway {
        child: Child,
        pub runtime: PathBuf,
        pub socket: PathBuf,
        others: Vec<Child>,
    }

    impl Sway {
        /// `None` when sway is not installed or does not come up.
        pub(in crate::linux) fn start(tag: &str) -> Option<Sway> {
            Sway::start_with(tag, "output HEADLESS-1 mode 1280x720 position 0 0\n")
        }

        /// [`Sway::start`] with the configuration `config`.
        pub(in crate::linux) fn start_with(tag: &str, config: &str) -> Option<Sway> {
            if !installed("sway") {
                return None;
            }
            let runtime = std::env::temp_dir().join(format!("polter-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&runtime);
            std::fs::create_dir_all(&runtime).ok()?;
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).ok()?;
            let path = runtime.join("config");
            std::fs::write(&path, config).ok()?;
            let config = path;
            let child = Command::new("sway")
                .arg("-c")
                .arg(&config)
                .env_remove("DISPLAY")
                .env_remove("WAYLAND_DISPLAY")
                .env_remove("SWAYSOCK")
                .env("XDG_RUNTIME_DIR", &runtime)
                .env("WLR_BACKENDS", "headless")
                .env("WLR_RENDERER", "pixman")
                .env("WLR_LIBINPUT_NO_DEVICES", "1")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            let mut sway = Sway {
                child,
                runtime: runtime.clone(),
                socket: PathBuf::new(),
                others: Vec::new(),
            };
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                let socket = std::fs::read_dir(&runtime)
                    .ok()?
                    .filter_map(Result::ok)
                    .find_map(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        (name.starts_with("wayland-") && !name.ends_with(".lock")).then(|| e.path())
                    });
                if let Some(socket) = socket {
                    if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
                        sway.socket = socket;
                        DISPLAY.with(|d| *d.borrow_mut() = Some(sway.socket.clone()));
                        return Some(sway);
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            None
        }

        /// Starts `program` as a client of this Sway; it is stopped with the Sway.
        pub(in crate::linux) fn client(&mut self, program: &str, args: &[&str]) -> bool {
            let child = Command::new(program)
                .args(args)
                .env_remove("DISPLAY")
                .env("XDG_RUNTIME_DIR", &self.runtime)
                .env("WAYLAND_DISPLAY", &self.socket)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            match child {
                Ok(child) => {
                    self.others.push(child);
                    true
                }
                Err(_) => false,
            }
        }
    }

    impl Drop for Sway {
        fn drop(&mut self) {
            DISPLAY.with(|d| *d.borrow_mut() = None);
            for child in self
                .others
                .iter_mut()
                .chain(std::iter::once(&mut self.child))
            {
                let _ = child.kill();
                let _ = child.wait();
            }
            let _ = std::fs::remove_dir_all(&self.runtime);
        }
    }

    struct Count {
        frames: AtomicUsize,
        limit: usize,
        control: Arc<Control>,
    }

    impl SourceEvents for Count {
        fn frame(&self, _: crate::pixel::PixelBuffer, _: i64) {
            if self.frames.fetch_add(1, Ordering::SeqCst) + 1 >= self.limit {
                self.control.stop();
            }
        }
        fn cursor(&self, _: CursorReport) {}
        fn resized(&self, _: usize, _: usize) {}
        fn failed(&self, error: MediaError) {
            panic!("{error}");
        }
    }

    /// Times whole-output copies (no waiting for damage); run with `--ignored --nocapture`
    /// inside a wlroots session.
    #[test]
    #[ignore = "needs a wlroots compositor"]
    fn copy_timing() {
        let desktop = polter_desktop::detect();
        let outputs = polter_desktop::outputs_of(&desktop).expect("outputs");
        let output = outputs.iter().find(|o| o.primary).expect("primary");
        let control = Control::new(SourceOptions {
            fps: 1000,
            show_cursor: false,
        })
        .unwrap();
        let mut session = Session::open(&output.name, Arc::clone(&control)).unwrap();
        session.full_copies = true;
        let rounds = 60;
        let count = Count {
            frames: AtomicUsize::new(0),
            limit: rounds,
            control,
        };
        let start = Instant::now();
        session.run(&count).unwrap();
        let ms = start.elapsed().as_secs_f64() * 1000.0 / rounds as f64;
        println!(
            "{}x{} via wlr-screencopy (shm): {ms:.2} ms per picture",
            output.pixel_width, output.pixel_height
        );
    }
}
