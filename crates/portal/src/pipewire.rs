//! Video capture from a portal ScreenCast node through libpipewire-0.3, loaded at run time.
//!
//! The stream asks for 32-bit RGB in shared memory (MemFd or MemPtr), header, crop and cursor
//! metadata, and hands out tightly packed BGRX frames.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::os::fd::{IntoRawFd, OwnedFd};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, OnceLock, Weak};

use crate::pod;
use crate::{CaptureEvent, CursorShape, CursorUpdate, Error, Frame};

const LIBRARY: &str = "libpipewire-0.3.so.0";

const DIRECTION_INPUT: u32 = 0;
const FLAG_AUTOCONNECT: u32 = 1 << 0;
const FLAG_MAP_BUFFERS: u32 = 1 << 2;
const STATE_ERROR: c_int = -1;
const STATE_UNCONNECTED: c_int = 0;
const STATE_PAUSED: c_int = 2;
const STATE_STREAMING: c_int = 3;
const VERSION_STREAM_EVENTS: u32 = 2;
const CHUNK_FLAG_CORRUPTED: i32 = 1;
const HEADER_FLAG_CORRUPTED: u32 = 1 << 1;

#[repr(C)]
struct SpaHook {
    link: [*mut c_void; 2],
    cb: [*const c_void; 2],
    removed: *const c_void,
    private: *mut c_void,
}

type Data = *mut c_void;

#[repr(C)]
struct StreamEvents {
    version: u32,
    destroy: Option<unsafe extern "C" fn(Data)>,
    state_changed: Option<unsafe extern "C" fn(Data, c_int, c_int, *const c_char)>,
    control_info: Option<unsafe extern "C" fn(Data, u32, *const c_void)>,
    io_changed: Option<unsafe extern "C" fn(Data, u32, *mut c_void, u32)>,
    param_changed: Option<unsafe extern "C" fn(Data, u32, *const c_void)>,
    add_buffer: Option<unsafe extern "C" fn(Data, *mut c_void)>,
    remove_buffer: Option<unsafe extern "C" fn(Data, *mut c_void)>,
    process: Option<unsafe extern "C" fn(Data)>,
    drained: Option<unsafe extern "C" fn(Data)>,
    command: Option<unsafe extern "C" fn(Data, *const c_void)>,
    trigger_done: Option<unsafe extern "C" fn(Data)>,
}

#[repr(C)]
struct PwBuffer {
    buffer: *mut SpaBuffer,
    // Later fields are not used and differ between versions.
}

#[repr(C)]
struct SpaBuffer {
    n_metas: u32,
    n_datas: u32,
    metas: *mut SpaMeta,
    datas: *mut SpaData,
}

#[repr(C)]
struct SpaMeta {
    kind: u32,
    size: u32,
    data: *mut c_void,
}

#[repr(C)]
struct SpaData {
    kind: u32,
    flags: u32,
    fd: i64,
    mapoffset: u32,
    maxsize: u32,
    data: *mut c_void,
    chunk: *mut SpaChunk,
}

#[repr(C)]
struct SpaChunk {
    offset: u32,
    size: u32,
    stride: i32,
    flags: i32,
}

type P = *mut c_void;

struct Lib {
    thread_loop_new: unsafe extern "C" fn(*const c_char, *const c_void) -> P,
    thread_loop_get_loop: unsafe extern "C" fn(P) -> P,
    thread_loop_start: unsafe extern "C" fn(P) -> c_int,
    thread_loop_stop: unsafe extern "C" fn(P),
    thread_loop_lock: unsafe extern "C" fn(P),
    thread_loop_unlock: unsafe extern "C" fn(P),
    thread_loop_destroy: unsafe extern "C" fn(P),
    context_new: unsafe extern "C" fn(P, P, usize) -> P,
    context_destroy: unsafe extern "C" fn(P),
    context_connect_fd: unsafe extern "C" fn(P, c_int, P, usize) -> P,
    core_disconnect: unsafe extern "C" fn(P) -> c_int,
    properties_new_string: unsafe extern "C" fn(*const c_char) -> P,
    stream_new: unsafe extern "C" fn(P, *const c_char, P) -> P,
    stream_destroy: unsafe extern "C" fn(P),
    stream_add_listener: unsafe extern "C" fn(P, *mut SpaHook, *const StreamEvents, Data),
    stream_connect: unsafe extern "C" fn(P, u32, u32, u32, *mut *const c_void, u32) -> c_int,
    stream_disconnect: unsafe extern "C" fn(P) -> c_int,
    stream_update_params: unsafe extern "C" fn(P, *mut *const c_void, u32) -> c_int,
    stream_dequeue_buffer: unsafe extern "C" fn(P) -> *mut PwBuffer,
    stream_queue_buffer: unsafe extern "C" fn(P, *mut PwBuffer) -> c_int,
    version: String,
}

// SAFETY: the table holds function pointers of a library that is never unloaded.
unsafe impl Send for Lib {}
// SAFETY: as above; the functions themselves are called under the thread loop lock.
unsafe impl Sync for Lib {}

static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();

fn lib() -> Result<&'static Lib, Error> {
    LIB.get_or_init(load)
        .as_ref()
        .map_err(|why| Error::PipeWireMissing(why.clone()))
}

/// Version of the loaded libpipewire, or why it cannot be loaded.
pub fn library_version() -> Result<String, Error> {
    lib().map(|l| l.version.clone())
}

// Each transmute's target type is the declared type of the `Lib` field it initializes.
#[allow(clippy::missing_transmute_annotations)]
fn load() -> Result<Lib, String> {
    let name = CString::new(LIBRARY).map_err(|e| e.to_string())?;
    // SAFETY: dlopen with a valid C string; the handle is kept for the life of the process.
    let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if handle.is_null() {
        return Err(format!(
            "{LIBRARY} was not found; install PipeWire (package libpipewire-0.3-0)"
        ));
    }
    let sym = |n: &str| -> Result<*mut c_void, String> {
        let c = CString::new(n).map_err(|e| e.to_string())?;
        // SAFETY: handle is a live dlopen handle and c a valid C string.
        let p = unsafe { libc::dlsym(handle, c.as_ptr()) };
        if p.is_null() {
            Err(format!("{LIBRARY} lacks {n}; PipeWire is too old"))
        } else {
            Ok(p)
        }
    };
    macro_rules! f {
        ($n:literal) => {
            // SAFETY: the symbol has the C signature declared for this field in `Lib`
            // (pipewire/*.h of libpipewire-0.3, stable since 0.3.0).
            unsafe { std::mem::transmute::<*mut c_void, _>(sym($n)?) }
        };
    }
    let init: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char) = f!("pw_init");
    let get_version: unsafe extern "C" fn() -> *const c_char = f!("pw_get_library_version");
    // SAFETY: pw_init accepts null arguments; it is safe to call more than once.
    unsafe { init(std::ptr::null_mut(), std::ptr::null_mut()) };
    // SAFETY: returns a static NUL-terminated string.
    let version = unsafe {
        let p = get_version();
        if p.is_null() {
            String::new()
        } else {
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    };
    Ok(Lib {
        thread_loop_new: f!("pw_thread_loop_new"),
        thread_loop_get_loop: f!("pw_thread_loop_get_loop"),
        thread_loop_start: f!("pw_thread_loop_start"),
        thread_loop_stop: f!("pw_thread_loop_stop"),
        thread_loop_lock: f!("pw_thread_loop_lock"),
        thread_loop_unlock: f!("pw_thread_loop_unlock"),
        thread_loop_destroy: f!("pw_thread_loop_destroy"),
        context_new: f!("pw_context_new"),
        context_destroy: f!("pw_context_destroy"),
        context_connect_fd: f!("pw_context_connect_fd"),
        core_disconnect: f!("pw_core_disconnect"),
        properties_new_string: f!("pw_properties_new_string"),
        stream_new: f!("pw_stream_new"),
        stream_destroy: f!("pw_stream_destroy"),
        stream_add_listener: f!("pw_stream_add_listener"),
        stream_connect: f!("pw_stream_connect"),
        stream_disconnect: f!("pw_stream_disconnect"),
        stream_update_params: f!("pw_stream_update_params"),
        stream_dequeue_buffer: f!("pw_stream_dequeue_buffer"),
        stream_queue_buffer: f!("pw_stream_queue_buffer"),
        version,
    })
}

/// A connection to the session's PipeWire daemon (`$PIPEWIRE_REMOTE`, else `pipewire-0` in
/// `$XDG_RUNTIME_DIR`), for streams a compositor offers outside the portal.
pub(crate) fn daemon_socket() -> Result<OwnedFd, Error> {
    let remote = std::env::var("PIPEWIRE_REMOTE").unwrap_or_else(|_| "pipewire-0".into());
    let path = if remote.starts_with('/') {
        remote
    } else {
        let dir = std::env::var("XDG_RUNTIME_DIR")
            .map_err(|_| Error::PipeWire("XDG_RUNTIME_DIR is not set".into()))?;
        format!("{dir}/{remote}")
    };
    std::os::unix::net::UnixStream::connect(&path)
        .map(OwnedFd::from)
        .map_err(|e| Error::PipeWire(format!("cannot reach PipeWire at {path}: {e}")))
}

/// Monotonic clock in nanoseconds.
pub fn monotonic_ns() -> i64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: ts is a valid out pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec * 1_000_000_000 + ts.tv_nsec
}

type Sink = Box<dyn FnMut(CaptureEvent) + Send>;

/// State the PipeWire callbacks work on; boxed so its address is stable.
struct State {
    hook: SpaHook,
    events: StreamEvents,
    lib: &'static Lib,
    stream: P,
    stream_id: u32,
    format: Option<pod::VideoFormat>,
    sink: Sink,
    ended: bool,
    streaming: bool,
    cursor_meta: bool,
    last_cursor: Option<(bool, i32, i32)>,
    /// A pause after streaming ends the capture ([`Capture::end_when_unlinked`]).
    end_on_pause: bool,
}

impl State {
    fn emit(&mut self, event: CaptureEvent) {
        let sink = &mut self.sink;
        // A panic must not unwind into C; the frame is dropped instead.
        let _ = catch_unwind(AssertUnwindSafe(|| sink(event)));
    }

    fn end(&mut self, why: Error) {
        if !self.ended {
            self.ended = true;
            self.emit(CaptureEvent::Ended(why));
        }
    }
}

/// A running capture of one stream. Dropping it stops the capture.
pub struct Capture {
    inner: Arc<Inner>,
}

impl Capture {
    /// Starts capturing node `node` over the PipeWire connection `fd` (from the portal), asking
    /// for cursor metadata when `cursor_meta`.
    /// `sink` runs on PipeWire's thread; it must not block for long or drop this capture.
    pub fn start(fd: OwnedFd, node: u32, cursor_meta: bool, sink: Sink) -> Result<Capture, Error> {
        Self::start_sized(fd, node, cursor_meta, None, sink)
    }

    /// As [`Capture::start`], asking for pictures of `size` when given; the stream of a
    /// virtual monitor takes its size from this.
    pub fn start_sized(
        fd: OwnedFd,
        node: u32,
        cursor_meta: bool,
        size: Option<(u32, u32)>,
        sink: Sink,
    ) -> Result<Capture, Error> {
        Inner::start(fd, node, cursor_meta, size, sink).map(|inner| Capture {
            inner: Arc::new(inner),
        })
    }

    /// Asks for pictures of a new size; a virtual monitor's stream renegotiates and the monitor
    /// takes the size.
    pub fn resize(&self, width: u32, height: u32) {
        let inner = &self.inner;
        let (words, offsets) = pod::enum_formats_sized(Some((width, height)));
        let base = words.as_ptr().cast::<u8>();
        // SAFETY: the stream is used under the loop lock; the offsets point at whole pods
        // inside `words`, which lives across the call (libpipewire copies the params).
        unsafe {
            (inner.lib.thread_loop_lock)(inner.thread_loop);
            let stream = (*inner.state).stream;
            if !stream.is_null() {
                let mut params: Vec<*const c_void> =
                    offsets.iter().map(|&o| base.add(o).cast()).collect();
                (inner.lib.stream_update_params)(stream, params.as_mut_ptr(), params.len() as u32);
            }
            (inner.lib.thread_loop_unlock)(inner.thread_loop);
        }
    }

    /// Ends the capture when its stream pauses after streaming: the source node went away.
    /// Mutter removes a window stream's node when the window closes but keeps the session
    /// open, so this is the only sign of it. Monitor streams do not need it.
    pub fn end_when_unlinked(&self) {
        let inner = &self.inner;
        // SAFETY: the state is only touched under the loop lock, and lives until Drop.
        unsafe {
            (inner.lib.thread_loop_lock)(inner.thread_loop);
            (*inner.state).end_on_pause = true;
            (inner.lib.thread_loop_unlock)(inner.thread_loop);
        }
    }

    /// A handle that can end the capture from outside (when the session closes).
    pub(crate) fn handle(&self) -> Weak<Inner> {
        Arc::downgrade(&self.inner)
    }
}

/// The PipeWire objects of a capture.
pub(crate) struct Inner {
    lib: &'static Lib,
    thread_loop: P,
    context: P,
    core: P,
    /// Owned (from Box::into_raw); used only under the thread loop lock.
    state: *mut State,
}

// SAFETY: the raw pointers are only used under the PipeWire thread loop lock.
unsafe impl Send for Inner {}
// SAFETY: as above; `end` and Drop take the loop lock.
unsafe impl Sync for Inner {}

impl Inner {
    /// Reports the end of the stream to the sink, once, unless the capture already ended.
    pub(crate) fn end(&self, why: Error) {
        // SAFETY: the state is only touched under the loop lock, and lives until Drop.
        unsafe {
            (self.lib.thread_loop_lock)(self.thread_loop);
            (*self.state).end(why);
            (self.lib.thread_loop_unlock)(self.thread_loop);
        }
    }

    fn start(
        fd: OwnedFd,
        node: u32,
        cursor_meta: bool,
        size: Option<(u32, u32)>,
        sink: Sink,
    ) -> Result<Inner, Error> {
        let lib = lib()?;
        let fail = |what: &str| Error::PipeWire(format!("{what} failed"));
        let name = c"polter-portal";
        // SAFETY: valid name, null properties.
        let thread_loop = unsafe { (lib.thread_loop_new)(name.as_ptr(), std::ptr::null()) };
        if thread_loop.is_null() {
            return Err(fail("pw_thread_loop_new"));
        }
        // SAFETY: thread_loop is live; context takes the loop, no properties.
        let context = unsafe {
            (lib.context_new)(
                (lib.thread_loop_get_loop)(thread_loop),
                std::ptr::null_mut(),
                0,
            )
        };
        let mut cap = Inner {
            lib,
            thread_loop,
            context,
            core: std::ptr::null_mut(),
            state: Box::into_raw(Box::new(State {
                hook: SpaHook {
                    link: [std::ptr::null_mut(); 2],
                    cb: [std::ptr::null(); 2],
                    removed: std::ptr::null(),
                    private: std::ptr::null_mut(),
                },
                events: StreamEvents {
                    version: VERSION_STREAM_EVENTS,
                    destroy: None,
                    state_changed: Some(on_state_changed),
                    control_info: None,
                    io_changed: None,
                    param_changed: Some(on_param_changed),
                    add_buffer: None,
                    remove_buffer: None,
                    process: Some(on_process),
                    drained: None,
                    command: None,
                    trigger_done: None,
                },
                lib,
                stream: std::ptr::null_mut(),
                stream_id: node,
                format: None,
                sink,
                ended: false,
                streaming: false,
                cursor_meta,
                last_cursor: None,
                end_on_pause: false,
            })),
        };
        if context.is_null() {
            return Err(fail("pw_context_new"));
        }
        // SAFETY: the loop is live; the thread starts running callbacks only for objects
        // created below, which happens under the loop lock.
        if unsafe { (lib.thread_loop_start)(thread_loop) } < 0 {
            return Err(fail("pw_thread_loop_start"));
        }
        // SAFETY: all objects are created under the loop lock as libpipewire requires. The
        // state box outlives the stream (Drop destroys the stream first), so the data pointer
        // handed to the listener stays valid. The pod memory lives across pw_stream_connect,
        // which copies the params.
        unsafe {
            (lib.thread_loop_lock)(thread_loop);
            let result = (|| {
                cap.core =
                    (lib.context_connect_fd)(context, fd.into_raw_fd(), std::ptr::null_mut(), 0);
                if cap.core.is_null() {
                    return Err(Error::PipeWire(
                        "cannot connect to PipeWire with the portal's connection".into(),
                    ));
                }
                let props = c"media.type=Video media.category=Capture media.role=Screen";
                let stream = (lib.stream_new)(
                    cap.core,
                    name.as_ptr(),
                    (lib.properties_new_string)(props.as_ptr()),
                );
                if stream.is_null() {
                    return Err(fail("pw_stream_new"));
                }
                let state = cap.state;
                (*state).stream = stream;
                (lib.stream_add_listener)(
                    stream,
                    &mut (*state).hook,
                    &(*state).events,
                    state.cast(),
                );
                let (words, offsets) = pod::enum_formats_sized(size);
                let base = words.as_ptr().cast::<u8>();
                let mut params: Vec<*const c_void> =
                    offsets.iter().map(|&o| base.add(o).cast()).collect();
                let rc = (lib.stream_connect)(
                    stream,
                    DIRECTION_INPUT,
                    node,
                    FLAG_AUTOCONNECT | FLAG_MAP_BUFFERS,
                    params.as_mut_ptr(),
                    params.len() as u32,
                );
                if rc < 0 {
                    return Err(Error::PipeWire(format!(
                        "cannot connect to screen stream {node} (error {rc})"
                    )));
                }
                Ok(())
            })();
            (lib.thread_loop_unlock)(thread_loop);
            result?;
        }
        Ok(cap)
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        let lib = self.lib;
        // SAFETY: tear-down in the order libpipewire requires: stream and core under the lock,
        // then the loop thread is stopped before the context and loop are freed. After
        // pw_stream_destroy no callback can reach `state` any more.
        unsafe {
            (lib.thread_loop_lock)(self.thread_loop);
            // The caller ends the capture: no Ended event for it.
            let state = &mut *self.state;
            state.ended = true;
            if !state.stream.is_null() {
                (lib.stream_disconnect)(state.stream);
                (lib.stream_destroy)(state.stream);
                state.stream = std::ptr::null_mut();
            }
            if !self.core.is_null() {
                (lib.core_disconnect)(self.core);
                self.core = std::ptr::null_mut();
            }
            (lib.thread_loop_unlock)(self.thread_loop);
            (lib.thread_loop_stop)(self.thread_loop);
            if !self.context.is_null() {
                (lib.context_destroy)(self.context);
            }
            (lib.thread_loop_destroy)(self.thread_loop);
            drop(Box::from_raw(self.state));
        }
    }
}

unsafe extern "C" fn on_state_changed(data: Data, _old: c_int, state: c_int, error: *const c_char) {
    // SAFETY: data is the State registered with the listener, used only on the loop thread.
    let st = unsafe { &mut *data.cast::<State>() };
    match state {
        STATE_STREAMING => st.streaming = true,
        STATE_ERROR => {
            let why = if error.is_null() {
                "unknown error".to_string()
            } else {
                // SAFETY: PipeWire passes a NUL-terminated message.
                unsafe { CStr::from_ptr(error) }
                    .to_string_lossy()
                    .into_owned()
            };
            st.end(Error::PipeWire(format!("screen stream failed: {why}")));
        }
        STATE_UNCONNECTED if st.streaming => st.end(Error::SessionClosed),
        STATE_PAUSED if st.streaming && st.end_on_pause => {
            st.end(Error::PipeWire("the shared window was closed".into()))
        }
        _ => {}
    }
}

unsafe extern "C" fn on_param_changed(data: Data, id: u32, param: *const c_void) {
    // SAFETY: data is the State registered with the listener.
    let st = unsafe { &mut *data.cast::<State>() };
    if id != pod::PARAM_FORMAT || param.is_null() {
        return;
    }
    // SAFETY: a pod starts with its 32-bit body size; the whole pod is size + 8 bytes.
    let bytes = unsafe {
        let size = std::ptr::read_unaligned(param.cast::<u32>()) as usize;
        std::slice::from_raw_parts(param.cast::<u8>(), size.min(1 << 20) + 8)
    };
    let Some(fmt) = pod::parse_format(bytes) else {
        st.end(Error::PipeWire(
            "the screen stream offered no usable video format".into(),
        ));
        return;
    };
    if fmt.modifier {
        st.end(Error::PipeWire(
            "the screen stream insists on GPU buffers (DMA-BUF), which are not supported".into(),
        ));
        return;
    }
    st.format = Some(fmt);
    st.emit(CaptureEvent::Resized {
        stream: st.stream_id,
        width: fmt.width,
        height: fmt.height,
    });
    let (words, offsets) = pod::buffer_params(st.cursor_meta);
    let base = words.as_ptr().cast::<u8>();
    // SAFETY: offsets point at whole pods inside `words`, which lives across the call
    // (libpipewire copies the params).
    unsafe {
        let mut params: Vec<*const c_void> = offsets.iter().map(|&o| base.add(o).cast()).collect();
        (st.lib.stream_update_params)(st.stream, params.as_mut_ptr(), params.len() as u32);
    }
}

unsafe extern "C" fn on_process(data: Data) {
    // SAFETY: data is the State registered with the listener.
    let st = unsafe { &mut *data.cast::<State>() };
    let mut best: *mut PwBuffer = std::ptr::null_mut();
    loop {
        // SAFETY: called on the loop thread with a live stream.
        let b = unsafe { (st.lib.stream_dequeue_buffer)(st.stream) };
        if b.is_null() {
            break;
        }
        // SAFETY: a dequeued buffer stays valid until it is queued again.
        let has_video = unsafe { read_cursor(st, b) };
        if has_video {
            if !best.is_null() {
                // SAFETY: returning an older buffer we hold.
                unsafe { (st.lib.stream_queue_buffer)(st.stream, best) };
            }
            best = b;
        } else {
            // SAFETY: returning a buffer we hold.
            unsafe { (st.lib.stream_queue_buffer)(st.stream, b) };
        }
    }
    if best.is_null() {
        return;
    }
    // SAFETY: `best` is held until queued below.
    let frame = unsafe { read_frame(st, best) };
    // SAFETY: returning the buffer we hold.
    unsafe { (st.lib.stream_queue_buffer)(st.stream, best) };
    if let Some(f) = frame {
        st.emit(CaptureEvent::Frame(f));
    }
}

/// Finds metadata of a type in a buffer.
///
/// # Safety
/// `buf` must be a dequeued, mapped buffer.
unsafe fn meta(buf: *mut PwBuffer, kind: u32) -> Option<&'static [u8]> {
    // SAFETY: per the contract, the spa_buffer and its meta array are valid while held.
    unsafe {
        let sb = (*buf).buffer;
        if sb.is_null() || (*sb).metas.is_null() {
            return None;
        }
        let metas = std::slice::from_raw_parts((*sb).metas, (*sb).n_metas as usize);
        let m = metas.iter().find(|m| m.kind == kind && !m.data.is_null())?;
        Some(std::slice::from_raw_parts(
            m.data.cast::<u8>(),
            m.size as usize,
        ))
    }
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_ne_bytes([s[0], s[1], s[2], s[3]]))
}

fn i32_at(b: &[u8], at: usize) -> Option<i32> {
    u32_at(b, at).map(|v| v as i32)
}

/// Emits cursor metadata of a buffer; returns whether the buffer also carries a picture.
///
/// # Safety
/// `buf` must be a dequeued, mapped buffer.
unsafe fn read_cursor(st: &mut State, buf: *mut PwBuffer) -> bool {
    // SAFETY: per the contract.
    if let Some(m) = unsafe { meta(buf, pod::META_CURSOR) } {
        if let Some(update) = parse_cursor(st.stream_id, m) {
            let key = (update.visible, update.x, update.y);
            if update.shape.is_some() || st.last_cursor != Some(key) {
                st.last_cursor = Some(key);
                st.emit(CaptureEvent::Cursor(update));
            }
        }
    }
    // SAFETY: per the contract, datas and chunk are valid while held.
    unsafe {
        let sb = (*buf).buffer;
        if sb.is_null() || (*sb).n_datas == 0 || (*sb).datas.is_null() {
            return false;
        }
        let d = &*(*sb).datas;
        if d.data.is_null() || d.chunk.is_null() {
            return false;
        }
        let c = &*d.chunk;
        c.size > 0 && c.flags & CHUNK_FLAG_CORRUPTED == 0
    }
}

/// Parses `struct spa_meta_cursor` with an optional `struct spa_meta_bitmap`.
pub fn parse_cursor(stream: u32, m: &[u8]) -> Option<CursorUpdate> {
    let id = u32_at(m, 0)?;
    if id == 0 {
        return Some(CursorUpdate {
            stream,
            visible: false,
            x: 0,
            y: 0,
            shape: None,
        });
    }
    let (x, y) = (i32_at(m, 8)?, i32_at(m, 12)?);
    let (hx, hy) = (i32_at(m, 16)?, i32_at(m, 20)?);
    let bitmap_offset = u32_at(m, 24)? as usize;
    let mut update = CursorUpdate {
        stream,
        visible: true,
        x,
        y,
        shape: None,
    };
    if bitmap_offset >= pod::META_CURSOR_SIZE {
        let bm = m.get(bitmap_offset..)?;
        let format = u32_at(bm, 0)?;
        let (w, h) = (u32_at(bm, 4)?, u32_at(bm, 8)?);
        let stride = i32_at(bm, 12)?;
        let offset = u32_at(bm, 16)? as usize;
        if format != 0 {
            if w == 0 || h == 0 || offset == 0 {
                update.visible = false;
                update.shape = Some(CursorShape {
                    width: 0,
                    height: 0,
                    hotspot_x: 0,
                    hotspot_y: 0,
                    bgra: Vec::new(),
                });
            } else if w <= 1024 && h <= 1024 && stride >= (w * 4) as i32 {
                let stride = stride as usize;
                let rows = bm
                    .get(offset..offset.checked_add(stride * (h as usize - 1) + w as usize * 4)?)?;
                let mut bgra = Vec::with_capacity((w * h * 4) as usize);
                for r in 0..h as usize {
                    let row = &rows[r * stride..r * stride + w as usize * 4];
                    for px in row.as_chunks::<4>().0 {
                        let [b, g, r_, a] = match format {
                            pod::VIDEO_RGBA | pod::VIDEO_RGBX => [px[2], px[1], px[0], px[3]],
                            pod::VIDEO_BGRA | pod::VIDEO_BGRX => [px[0], px[1], px[2], px[3]],
                            pod::VIDEO_ARGB => [px[3], px[2], px[1], px[0]],
                            pod::VIDEO_ABGR => [px[1], px[2], px[3], px[0]],
                            _ => return Some(update),
                        };
                        let a = if matches!(format, pod::VIDEO_RGBX | pod::VIDEO_BGRX) {
                            255
                        } else {
                            a
                        };
                        bgra.extend_from_slice(&[b, g, r_, a]);
                    }
                }
                update.shape = Some(CursorShape {
                    width: w,
                    height: h,
                    hotspot_x: hx,
                    hotspot_y: hy,
                    bgra,
                });
            }
        }
    }
    Some(update)
}

/// Copies the picture of a buffer, cropped, as packed BGRX.
///
/// # Safety
/// `buf` must be a dequeued, mapped buffer whose first data block has a picture.
unsafe fn read_frame(st: &mut State, buf: *mut PwBuffer) -> Option<Frame> {
    let fmt = st.format?;
    // SAFETY: per the contract; the mapping covers maxsize bytes.
    let (bytes, chunk) = unsafe {
        let sb = (*buf).buffer;
        let d = &*(*sb).datas;
        let c = &*d.chunk;
        let bytes = std::slice::from_raw_parts(d.data.cast::<u8>(), d.maxsize as usize);
        (bytes, (c.offset, c.size, c.stride))
    };
    let mut timestamp = monotonic_ns();
    // SAFETY: per the contract.
    if let Some(h) = unsafe { meta(buf, pod::META_HEADER) } {
        let flags = u32_at(h, 0).unwrap_or(0);
        if flags & HEADER_FLAG_CORRUPTED != 0 {
            return None;
        }
        // Use the producer's time when it is on our clock (mutter's is), else arrival time.
        let pts = i64::from(u32_at(h, 8)?) | (i64::from(u32_at(h, 12)?) << 32);
        if pts > 0 && (pts - timestamp).abs() < 1_000_000_000 {
            timestamp = pts;
        }
    }
    // SAFETY: per the contract.
    let crop = unsafe { meta(buf, pod::META_VIDEO_CROP) }.and_then(|m| {
        let (x, y) = (i32_at(m, 0)?, i32_at(m, 4)?);
        let (w, h) = (u32_at(m, 8)?, u32_at(m, 12)?);
        (x >= 0 && y >= 0 && w > 0 && h > 0).then_some((x as u32, y as u32, w, h))
    });
    convert(bytes, chunk, fmt, crop, st.stream_id, timestamp)
}

/// Converts a picture to packed BGRX, honouring stride, chunk offset and crop.
pub fn convert(
    bytes: &[u8],
    (offset, _size, stride): (u32, u32, i32),
    fmt: pod::VideoFormat,
    crop: Option<(u32, u32, u32, u32)>,
    stream: u32,
    timestamp_ns: i64,
) -> Option<Frame> {
    let swap = match fmt.format {
        pod::VIDEO_BGRX | pod::VIDEO_BGRA => false,
        pod::VIDEO_RGBX | pod::VIDEO_RGBA => true,
        _ => return None,
    };
    let stride = if stride > 0 {
        stride as usize
    } else {
        fmt.width as usize * 4
    };
    let (x, y, w, h) = match crop {
        Some((x, y, w, h)) if x + w <= fmt.width && y + h <= fmt.height => (x, y, w, h),
        _ => (0, 0, fmt.width, fmt.height),
    };
    if stride < fmt.width as usize * 4 {
        return None;
    }
    let base = if bytes.is_empty() {
        0
    } else {
        offset as usize % bytes.len()
    };
    let (w, h) = (w as usize, h as usize);
    let first = base + y as usize * stride + x as usize * 4;
    let last_end = first + (h - 1) * stride + w * 4;
    if last_end > bytes.len() {
        return None;
    }
    let mut out = vec![0u8; w * h * 4];
    for r in 0..h {
        let src = &bytes[first + r * stride..first + r * stride + w * 4];
        let dst = &mut out[r * w * 4..(r + 1) * w * 4];
        if swap {
            for (d, s) in dst
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<4>().0)
            {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = 255;
            }
        } else {
            dst.copy_from_slice(src);
        }
    }
    Some(Frame {
        stream,
        width: w as u32,
        height: h as u32,
        stride: w as u32 * 4,
        bytes: out,
        timestamp_ns,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(format: u32, w: u32, h: u32) -> pod::VideoFormat {
        pod::VideoFormat {
            format,
            width: w,
            height: h,
            modifier: false,
        }
    }

    #[test]
    fn rgbx_is_swapped_and_stride_honoured() {
        // 2x2 RGBx with a 12-byte stride (4 bytes padding per row).
        let src = [
            1, 2, 3, 0, 4, 5, 6, 0, 9, 9, 9, 9, //
            7, 8, 9, 0, 10, 11, 12, 0, 9, 9, 9, 9,
        ];
        let f = convert(&src, (0, 24, 12), fmt(pod::VIDEO_RGBX, 2, 2), None, 5, 1).unwrap();
        assert_eq!((f.width, f.height, f.stride), (2, 2, 8));
        assert_eq!(
            f.bytes,
            [3, 2, 1, 255, 6, 5, 4, 255, 9, 8, 7, 255, 12, 11, 10, 255]
        );
    }

    #[test]
    fn crop_and_bounds() {
        let src: Vec<u8> = (0..4 * 4 * 4).map(|i| i as u8).collect();
        let f = convert(
            &src,
            (0, 64, 16),
            fmt(pod::VIDEO_BGRX, 4, 4),
            Some((1, 2, 2, 2)),
            1,
            0,
        )
        .unwrap();
        assert_eq!((f.width, f.height), (2, 2));
        assert_eq!(&f.bytes[..4], &src[2 * 16 + 4..2 * 16 + 8]);
        // Crop outside the picture falls back to the whole picture.
        let f = convert(
            &src,
            (0, 64, 16),
            fmt(pod::VIDEO_BGRX, 4, 4),
            Some((3, 3, 2, 2)),
            1,
            0,
        )
        .unwrap();
        assert_eq!(f.width, 4);
        // Too little memory for the format: no frame, no panic.
        assert!(convert(
            &src[..60],
            (0, 64, 16),
            fmt(pod::VIDEO_BGRX, 4, 4),
            None,
            1,
            0
        )
        .is_none());
        assert!(convert(&src, (0, 64, 8), fmt(pod::VIDEO_BGRX, 4, 4), None, 1, 0).is_none());
    }

    #[test]
    fn cursor_meta_parses() {
        let mut m = vec![0u8; pod::META_CURSOR_SIZE + pod::META_BITMAP_SIZE + 2 * 2 * 4];
        let put =
            |m: &mut Vec<u8>, at: usize, v: u32| m[at..at + 4].copy_from_slice(&v.to_ne_bytes());
        put(&mut m, 0, 1); // id
        put(&mut m, 8, 100);
        put(&mut m, 12, 50);
        put(&mut m, 16, 1);
        put(&mut m, 20, 1);
        put(&mut m, 24, pod::META_CURSOR_SIZE as u32);
        let b = pod::META_CURSOR_SIZE;
        put(&mut m, b, pod::VIDEO_RGBA);
        put(&mut m, b + 4, 2);
        put(&mut m, b + 8, 2);
        put(&mut m, b + 12, 8);
        put(&mut m, b + 16, pod::META_BITMAP_SIZE as u32);
        let px = b + pod::META_BITMAP_SIZE;
        m[px..px + 4].copy_from_slice(&[10, 20, 30, 255]);
        let c = parse_cursor(3, &m).unwrap();
        assert!(c.visible);
        assert_eq!((c.x, c.y), (100, 50));
        let s = c.shape.unwrap();
        assert_eq!((s.width, s.height, s.hotspot_x), (2, 2, 1));
        assert_eq!(&s.bgra[..4], &[30, 20, 10, 255]);
        // Hidden cursor and truncated metadata.
        put(&mut m, 0, 0);
        assert!(!parse_cursor(3, &m).unwrap().visible);
        put(&mut m, 0, 1);
        assert!(parse_cursor(3, &m[..40]).is_none());
    }
}
