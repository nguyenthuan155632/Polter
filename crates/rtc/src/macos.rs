//! macOS (Darwin) constants, structure layouts and the calls whose types differ by system.

use std::ffi::{c_int, c_long, c_uint, c_void};
use std::os::fd::RawFd;

use super::PollEntry;

pub(super) const V4_FAMILY: c_int = 2;
pub(super) const V6_FAMILY: c_int = 30;
const DATAGRAM: c_int = 2;
pub(super) const V6_LEVEL: c_int = 41;
pub(super) const V6_ONLY_OPT: c_int = 27;
pub(super) const SOCKET_LEVEL: c_int = 0xffff;
pub(super) const SEND_BUFFER_OPT: c_int = 0x1001;
pub(super) const RECV_BUFFER_OPT: c_int = 0x1002;
/// Darwin has no option that passes the buffer size limit.
pub(super) const SEND_BUFFER_FORCE_OPT: Option<c_int> = None;
/// Darwin has no option that passes the buffer size limit.
pub(super) const RECV_BUFFER_FORCE_OPT: Option<c_int> = None;
const GET_FLAGS: c_int = 3;
const SET_FLAGS: c_int = 4;
const NON_BLOCKING: c_int = 0x0004;
const MONOTONIC_CLOCK: c_uint = 6;
const INTERACTIVE_QOS: c_uint = 0x21;
/// `FD_SETSIZE` of Darwin's `fd_set`.
pub(crate) const SELECT_LIMIT: RawFd = 1024;

/// `EINTR`.
pub(crate) const EINTR: i32 = 4;
/// `EBADF`.
pub(super) const EBADF: i32 = 9;
/// `EAGAIN` / `EWOULDBLOCK`.
pub(crate) const EAGAIN: i32 = 35;
/// `ENOBUFS`.
pub(crate) const ENOBUFS: i32 = 55;

#[repr(C)]
struct V4Endpoint {
    size: u8,
    family: u8,
    port: u16,
    addr: [u8; 4],
    pad: [u8; 8],
}

#[repr(C)]
struct V6Endpoint {
    size: u8,
    family: u8,
    port: u16,
    flow: u32,
    addr: [u8; 16],
    scope: u32,
}

#[repr(C)]
struct Timespec {
    secs: i64,
    nanos: c_long,
}

#[repr(C)]
struct Timeval {
    secs: i64,
    micros: i32,
}

/// Darwin's `fd_set`: 1024 bits in 32-bit words.
#[repr(C)]
#[derive(Default)]
pub(super) struct DescriptorSet {
    words: [i32; 32],
}

impl DescriptorSet {
    /// Adds `fd` (must be below `SELECT_LIMIT`).
    pub(super) fn insert(&mut self, fd: RawFd) {
        let i = fd as usize;
        self.words[i / 32] |= 1i32 << (i % 32);
    }

    /// True if `fd` (below `SELECT_LIMIT`) is in the set.
    pub(super) fn contains(&self, fd: RawFd) -> bool {
        let i = fd as usize;
        self.words[i / 32] & (1i32 << (i % 32)) != 0
    }
}

extern "C" {
    fn socket(domain: c_int, ty: c_int, protocol: c_int) -> c_int;
    fn bind(fd: c_int, addr: *const c_void, len: u32) -> c_int;
    fn getsockname(fd: c_int, addr: *mut c_void, len: *mut u32) -> c_int;
    fn pipe(fds: *mut c_int) -> c_int;
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    fn poll(fds: *mut PollEntry, nfds: c_uint, timeout: c_int) -> c_int;
    fn select(
        nfds: c_int,
        readfds: *mut DescriptorSet,
        writefds: *mut DescriptorSet,
        errorfds: *mut DescriptorSet,
        timeout: *mut Timeval,
    ) -> c_int;
    fn clock_gettime(clock_id: c_uint, tp: *mut Timespec) -> c_int;
    fn pthread_set_qos_class_self_np(qos: c_uint, relative_priority: c_int) -> c_int;
}

/// Monotonic clock as (seconds, nanoseconds).
pub(super) fn monotonic() -> (i64, i64) {
    let mut ts = Timespec { secs: 0, nanos: 0 };
    // SAFETY: `ts` is a valid, writable timespec for the duration of the call.
    unsafe { clock_gettime(MONOTONIC_CLOCK, &mut ts) };
    (ts.secs, ts.nanos)
}

/// Puts the calling thread in the user-interactive QoS class.
pub(super) fn raise_thread_priority() {
    // SAFETY: plain call on the current thread with constant arguments.
    unsafe { pthread_set_qos_class_self_np(INTERACTIVE_QOS, 0) };
}

/// A new datagram socket of `family`, or -1.
pub(super) fn datagram_socket(family: c_int) -> RawFd {
    // SAFETY: plain socket(2) call.
    unsafe { socket(family, DATAGRAM, 0) }
}

/// Binds `fd` to `[::]:port` (0 for any free port); the bound port.
pub(super) fn bind_v6_any(fd: RawFd, port: u16) -> Option<u16> {
    let mut b6 = V6Endpoint {
        size: std::mem::size_of::<V6Endpoint>() as u8,
        family: V6_FAMILY as u8,
        port: port.to_be(),
        flow: 0,
        addr: [0; 16],
        scope: 0,
    };
    let len = std::mem::size_of::<V6Endpoint>() as u32;
    // SAFETY: `b6` is a valid sockaddr_in6 of `len` bytes.
    if unsafe { bind(fd, (&b6 as *const V6Endpoint).cast(), len) } != 0 {
        return None;
    }
    let mut alen = len;
    // SAFETY: `b6` is writable for `alen` bytes.
    if unsafe { getsockname(fd, (&mut b6 as *mut V6Endpoint).cast(), &mut alen) } != 0 {
        return None;
    }
    Some(u16::from_be(b6.port))
}

/// Binds `fd` to `0.0.0.0:port` (0 for any free port); the bound port.
pub(super) fn bind_v4_any(fd: RawFd, port: u16) -> Option<u16> {
    let mut b4 = V4Endpoint {
        size: std::mem::size_of::<V4Endpoint>() as u8,
        family: V4_FAMILY as u8,
        port: port.to_be(),
        addr: [0; 4],
        pad: [0; 8],
    };
    let len = std::mem::size_of::<V4Endpoint>() as u32;
    // SAFETY: `b4` is a valid sockaddr_in of `len` bytes.
    if unsafe { bind(fd, (&b4 as *const V4Endpoint).cast(), len) } != 0 {
        return None;
    }
    let mut alen = len;
    // SAFETY: `b4` is writable for `alen` bytes.
    if unsafe { getsockname(fd, (&mut b4 as *mut V4Endpoint).cast(), &mut alen) } != 0 {
        return None;
    }
    Some(u16::from_be(b4.port))
}

fn make_nonblocking(fd: RawFd) {
    // SAFETY: fcntl on a descriptor this module owns.
    unsafe {
        let flags = fcntl(fd, GET_FLAGS, 0);
        if flags >= 0 {
            fcntl(fd, SET_FLAGS, flags | NON_BLOCKING);
        }
    }
}

/// A pipe with both ends non-blocking: `[read, write]`.
pub(super) fn nonblocking_pipe() -> Option<[RawFd; 2]> {
    let mut fds: [c_int; 2] = [-1, -1];
    // SAFETY: `fds` has room for the two descriptors pipe(2) writes.
    if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
        return None;
    }
    make_nonblocking(fds[0]);
    make_nonblocking(fds[1]);
    Some(fds)
}

/// `poll(2)` over `fds`.
pub(super) fn poll_entries(fds: &mut [PollEntry], timeout_millis: i32) -> c_int {
    // SAFETY: `fds` is a valid array of `fds.len()` pollfd structures.
    unsafe { poll(fds.as_mut_ptr(), fds.len() as c_uint, timeout_millis) }
}

/// `select(2)` for readability of `set` with a timeout below one second.
pub(super) fn select_read(nfds: c_int, set: &mut DescriptorSet, timeout_us: u64) -> c_int {
    let mut tv = Timeval {
        secs: 0,
        micros: timeout_us as i32,
    };
    // SAFETY: `set` and `tv` are valid for the call; the other sets are null.
    unsafe {
        select(
            nfds,
            set,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut tv,
        )
    }
}
