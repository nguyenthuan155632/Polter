//! libpulse and libpulse-simple loaded at run time. PipeWire serves the same API through
//! pipewire-pulse, so this covers both sound servers.
//!
//! The record stream uses the simple API. A small non-threaded `pa_context` next to it answers
//! "which sink is the default now", so capture can follow a change of the default sink, and
//! connects with no autospawn so "no server" is reported instead of a server being started.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::dl::Library;
use crate::AudioError;

/// Packages that ship the client libraries, for the error text.
pub(crate) const MISSING: &str = "libpulse-simple.so.0 not found: install libpulse0 \
     (Debian/Ubuntu), pulseaudio-libs (Fedora) or libpulse (Arch) for sound";

const PA_STREAM_RECORD: c_int = 2;
const PA_SAMPLE_S16LE: c_int = 3;
const PA_CONTEXT_NOAUTOSPAWN: c_int = 1;
const PA_CONTEXT_READY: c_int = 4;
const PA_CONTEXT_FAILED: c_int = 5;
const PA_CONTEXT_TERMINATED: c_int = 6;
const PA_OPERATION_RUNNING: c_int = 0;
/// `PA_ERR_CONNECTIONREFUSED`.
const PA_ERR_CONNECTIONREFUSED: i32 = 6;
/// `PA_ERR_TIMEOUT`.
const PA_ERR_TIMEOUT: i32 = 7;

#[repr(C)]
struct SampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

#[repr(C)]
struct BufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

/// Leading fields of `pa_server_info`; only read through a pointer the library hands out, so
/// declaring the prefix is enough.
#[repr(C)]
struct ServerInfoPrefix {
    user_name: *const c_char,
    host_name: *const c_char,
    server_version: *const c_char,
    server_name: *const c_char,
    sample_spec: SampleSpec,
    default_sink_name: *const c_char,
}

type ServerInfoCb = unsafe extern "C" fn(*mut c_void, *const ServerInfoPrefix, *mut c_void);

struct Pulse {
    simple_new: unsafe extern "C" fn(
        *const c_char,
        *const c_char,
        c_int,
        *const c_char,
        *const c_char,
        *const SampleSpec,
        *const c_void,
        *const BufferAttr,
        *mut c_int,
    ) -> *mut c_void,
    simple_read: unsafe extern "C" fn(*mut c_void, *mut c_void, usize, *mut c_int) -> c_int,
    simple_free: unsafe extern "C" fn(*mut c_void),
    mainloop_new: unsafe extern "C" fn() -> *mut c_void,
    mainloop_free: unsafe extern "C" fn(*mut c_void),
    mainloop_get_api: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    mainloop_prepare: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    mainloop_poll: unsafe extern "C" fn(*mut c_void) -> c_int,
    mainloop_dispatch: unsafe extern "C" fn(*mut c_void) -> c_int,
    context_new: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    context_connect:
        unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *const c_void) -> c_int,
    context_get_state: unsafe extern "C" fn(*mut c_void) -> c_int,
    context_errno: unsafe extern "C" fn(*mut c_void) -> c_int,
    context_disconnect: unsafe extern "C" fn(*mut c_void),
    context_unref: unsafe extern "C" fn(*mut c_void),
    context_get_server_info:
        unsafe extern "C" fn(*mut c_void, ServerInfoCb, *mut c_void) -> *mut c_void,
    operation_get_state: unsafe extern "C" fn(*mut c_void) -> c_int,
    operation_cancel: unsafe extern "C" fn(*mut c_void),
    operation_unref: unsafe extern "C" fn(*mut c_void),
    strerror: unsafe extern "C" fn(c_int) -> *const c_char,
}

fn pulse() -> Option<&'static Pulse> {
    static PULSE: OnceLock<Option<Pulse>> = OnceLock::new();
    PULSE
        .get_or_init(|| {
            let simple = Library::open(&["libpulse-simple.so.0"])?;
            let core = Library::open(&["libpulse.so.0"])?;
            // SAFETY: each type is the C prototype from the pulse headers for that symbol
            // (enums are C ints, size_t is usize).
            unsafe {
                Some(Pulse {
                    simple_new: simple.get(c"pa_simple_new")?,
                    simple_read: simple.get(c"pa_simple_read")?,
                    simple_free: simple.get(c"pa_simple_free")?,
                    mainloop_new: core.get(c"pa_mainloop_new")?,
                    mainloop_free: core.get(c"pa_mainloop_free")?,
                    mainloop_get_api: core.get(c"pa_mainloop_get_api")?,
                    mainloop_prepare: core.get(c"pa_mainloop_prepare")?,
                    mainloop_poll: core.get(c"pa_mainloop_poll")?,
                    mainloop_dispatch: core.get(c"pa_mainloop_dispatch")?,
                    context_new: core.get(c"pa_context_new")?,
                    context_connect: core.get(c"pa_context_connect")?,
                    context_get_state: core.get(c"pa_context_get_state")?,
                    context_errno: core.get(c"pa_context_errno")?,
                    context_disconnect: core.get(c"pa_context_disconnect")?,
                    context_unref: core.get(c"pa_context_unref")?,
                    context_get_server_info: core.get(c"pa_context_get_server_info")?,
                    operation_get_state: core.get(c"pa_operation_get_state")?,
                    operation_cancel: core.get(c"pa_operation_cancel")?,
                    operation_unref: core.get(c"pa_operation_unref")?,
                    strerror: core.get(c"pa_strerror")?,
                })
            }
        })
        .as_ref()
}

/// Whether the client libraries load.
pub(crate) fn available() -> Result<(), AudioError> {
    pulse()
        .map(|_| ())
        .ok_or(AudioError::MissingLibrary(MISSING))
}

/// Text of a pulse error code.
pub(crate) fn error_text(code: i32) -> String {
    let Some(p) = pulse() else {
        return format!("error {code}");
    };
    // SAFETY: pa_strerror returns a static string or null.
    let text = unsafe { (p.strerror)(code) };
    if text.is_null() {
        return format!("error {code}");
    }
    // SAFETY: non-null, NUL-terminated static string.
    unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned()
}

/// Control connection used to ask the server for its default sink.
pub(crate) struct Control {
    p: &'static Pulse,
    mainloop: *mut c_void,
    context: *mut c_void,
}

// SAFETY: the mainloop and context are used from one thread at a time only (the owner's).
unsafe impl Send for Control {}

impl Control {
    /// Connects without autospawn, waiting up to `timeout`.
    pub(crate) fn connect(timeout: Duration) -> Result<Control, AudioError> {
        let p = pulse().ok_or(AudioError::MissingLibrary(MISSING))?;
        // SAFETY: no preconditions.
        let mainloop = unsafe { (p.mainloop_new)() };
        if mainloop.is_null() {
            return Err(AudioError::NoServer(PA_ERR_CONNECTIONREFUSED));
        }
        // SAFETY: live mainloop; the api pointer lives as long as it.
        let context =
            unsafe { (p.context_new)((p.mainloop_get_api)(mainloop), c"polter".as_ptr()) };
        let control = Control {
            p,
            mainloop,
            context,
        };
        if context.is_null() {
            return Err(AudioError::NoServer(PA_ERR_CONNECTIONREFUSED));
        }
        // SAFETY: live context; default server, no spawn api.
        let rc = unsafe {
            (p.context_connect)(context, ptr::null(), PA_CONTEXT_NOAUTOSPAWN, ptr::null())
        };
        if rc < 0 {
            return Err(AudioError::NoServer(control.errno()));
        }
        let deadline = Instant::now() + timeout;
        loop {
            match control.state() {
                PA_CONTEXT_READY => return Ok(control),
                PA_CONTEXT_FAILED | PA_CONTEXT_TERMINATED => {
                    return Err(AudioError::NoServer(control.errno()))
                }
                _ => {}
            }
            if !control.iterate(deadline) {
                return Err(AudioError::NoServer(PA_ERR_TIMEOUT));
            }
        }
    }

    fn state(&self) -> c_int {
        // SAFETY: live context.
        unsafe { (self.p.context_get_state)(self.context) }
    }

    fn errno(&self) -> i32 {
        // SAFETY: live context.
        unsafe { (self.p.context_errno)(self.context) }
    }

    /// Runs one mainloop round, blocking no later than `deadline`. False on timeout or error.
    fn iterate(&self, deadline: Instant) -> bool {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        let timeout_us = left.as_micros().min(c_int::MAX as u128) as c_int;
        // SAFETY: live mainloop, driven from this thread only.
        unsafe {
            (self.p.mainloop_prepare)(self.mainloop, timeout_us) >= 0
                && (self.p.mainloop_poll)(self.mainloop) >= 0
                && (self.p.mainloop_dispatch)(self.mainloop) >= 0
        }
    }

    /// Name of the default sink, or an error when the connection is gone or slow.
    pub(crate) fn default_sink(&self, timeout: Duration) -> Result<Option<String>, AudioError> {
        if self.state() != PA_CONTEXT_READY {
            return Err(AudioError::NoServer(self.errno()));
        }
        let mut answer: Option<Option<String>> = None;
        // SAFETY: live context; `answer` outlives the operation, which is cancelled below if
        // it has not completed, so the callback never runs after this function returns.
        let op = unsafe {
            (self.p.context_get_server_info)(
                self.context,
                on_server_info,
                ptr::from_mut(&mut answer).cast(),
            )
        };
        if op.is_null() {
            return Err(AudioError::NoServer(self.errno()));
        }
        let deadline = Instant::now() + timeout;
        // SAFETY: live operation.
        while unsafe { (self.p.operation_get_state)(op) } == PA_OPERATION_RUNNING {
            if !self.iterate(deadline) || self.state() != PA_CONTEXT_READY {
                break;
            }
        }
        // SAFETY: live operation; one still running is cancelled so the callback cannot fire
        // later, then our reference is dropped.
        unsafe {
            if (self.p.operation_get_state)(op) == PA_OPERATION_RUNNING {
                (self.p.operation_cancel)(op);
            }
            (self.p.operation_unref)(op);
        }
        answer.ok_or(AudioError::NoServer(PA_ERR_TIMEOUT))
    }
}

unsafe extern "C" fn on_server_info(
    _context: *mut c_void,
    info: *const ServerInfoPrefix,
    userdata: *mut c_void,
) {
    // SAFETY: `userdata` is the `answer` of `default_sink`, alive while the operation runs.
    let Some(answer) = (unsafe { userdata.cast::<Option<Option<String>>>().as_mut() }) else {
        return;
    };
    // SAFETY: the library passes a valid info struct (or null) for the callback's duration.
    let name = unsafe { info.as_ref() }
        .map(|i| i.default_sink_name)
        .filter(|n| !n.is_null())
        // SAFETY: non-null, NUL-terminated string owned by the info struct.
        .map(|n| unsafe { CStr::from_ptr(n) }.to_string_lossy().into_owned());
    *answer = Some(name);
}

impl Drop for Control {
    fn drop(&mut self) {
        // SAFETY: context and mainloop are owned here and released once, context first.
        unsafe {
            if !self.context.is_null() {
                (self.p.context_disconnect)(self.context);
                (self.p.context_unref)(self.context);
            }
            (self.p.mainloop_free)(self.mainloop);
        }
    }
}

/// A record stream of 48 kHz stereo s16 from a monitor source.
pub(crate) struct Record {
    p: &'static Pulse,
    simple: *mut c_void,
}

// SAFETY: pa_simple runs its own threaded mainloop and may be used from any one thread.
unsafe impl Send for Record {}

impl Record {
    /// Opens `device` (a source name, or `@DEFAULT_MONITOR@`) with `fragment_bytes` fragments.
    pub(crate) fn open(device: &str, fragment_bytes: u32) -> Result<Record, AudioError> {
        let p = pulse().ok_or(AudioError::MissingLibrary(MISSING))?;
        let device = CString::new(device).map_err(|_| AudioError::Stream(0))?;
        let spec = SampleSpec {
            format: PA_SAMPLE_S16LE,
            rate: 48_000,
            channels: 2,
        };
        // Small fragments keep latency low; the server-side buffer stays at its default.
        let attr = BufferAttr {
            maxlength: u32::MAX,
            tlength: u32::MAX,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: fragment_bytes,
        };
        let mut err: c_int = 0;
        // SAFETY: all strings are NUL-terminated and live; spec and attr are valid structs;
        // a null channel map selects the default stereo map.
        let simple = unsafe {
            (p.simple_new)(
                ptr::null(),
                c"Polter".as_ptr(),
                PA_STREAM_RECORD,
                device.as_ptr(),
                c"System audio".as_ptr(),
                &spec,
                ptr::null(),
                &attr,
                &mut err,
            )
        };
        if simple.is_null() {
            return Err(AudioError::Stream(err));
        }
        Ok(Record { p, simple })
    }

    /// Fills `buf` with PCM, blocking until it is full.
    pub(crate) fn read(&mut self, buf: &mut [i16]) -> Result<(), AudioError> {
        let mut err: c_int = 0;
        // SAFETY: live stream; `buf` is writable for its full byte length.
        let rc = unsafe {
            (self.p.simple_read)(
                self.simple,
                buf.as_mut_ptr().cast(),
                size_of_val(buf),
                &mut err,
            )
        };
        if rc < 0 {
            Err(AudioError::Stream(err))
        } else {
            Ok(())
        }
    }
}

impl Drop for Record {
    fn drop(&mut self) {
        // SAFETY: created by pa_simple_new, freed once.
        unsafe { (self.p.simple_free)(self.simple) };
    }
}
