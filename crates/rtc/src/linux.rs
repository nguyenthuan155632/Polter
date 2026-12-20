//! Linux (glibc, x86_64 and aarch64) constants, structure layouts and the calls whose types
//! differ by system.

use std::ffi::{c_int, c_ulong, c_void};
use std::os::fd::RawFd;

use super::PollEntry;

pub(super) const V4_FAMILY: c_int = 2;
pub(super) const V6_FAMILY: c_int = 10;
const DATAGRAM: c_int = 2;
const CLOSE_ON_EXEC: c_int = 0o2_000_000;
const NON_BLOCKING: c_int = 0o4000;
pub(super) const V6_LEVEL: c_int = 41;
pub(super) const V6_ONLY_OPT: c_int = 26;
pub(super) const SOCKET_LEVEL: c_int = 1;
pub(super) const SEND_BUFFER_OPT: c_int = 7;
pub(super) const RECV_BUFFER_OPT: c_int = 8;
/// `SO_SNDBUFFORCE`: passes `net.core.wmem_max` with `CAP_NET_ADMIN`.
pub(super) const SEND_BUFFER_FORCE_OPT: Option<c_int> = Some(32);
/// `SO_RCVBUFFORCE`: passes `net.core.rmem_max` with `CAP_NET_ADMIN`.
pub(super) const RECV_BUFFER_FORCE_OPT: Option<c_int> = Some(33);
const MONOTONIC_CLOCK: c_int = 1;
const PROCESS_PRIORITY: c_int = 0;
/// Nice value asked for the I/O thread; refused without `CAP_SYS_NICE` or a raised `RLIMIT_NICE`.
const IO_THREAD_NICE: c_int = -10;
/// `FD_SETSIZE` of glibc's `fd_set`.
pub(crate) const SELECT_LIMIT: RawFd = 1024;

/// `EINTR`.
pub(crate) const EINTR: i32 = 4;
/// `EBADF`.
pub(super) const EBADF: i32 = 9;
/// `EAGAIN` / `EWOULDBLOCK`.
pub(crate) const EAGAIN: i32 = 11;
/// `ENOBUFS`.
pub(crate) const ENOBUFS: i32 = 105;

#[repr(C)]
struct V4Endpoint {
    family: u16,
    port: u16,
    addr: [u8; 4],
    pad: [u8; 8],
}

#[repr(C)]
struct V6Endpoint {
    family: u16,
    port: u16,
    flow: u32,
    addr: [u8; 16],
    scope: u32,
}

#[repr(C)]
struct Timespec {
    secs: i64,
    nanos: i64,
}

#[repr(C)]
struct Timeval {
    secs: i64,
    micros: i64,
}

const WORD_BITS: usize = c_ulong::BITS as usize;

/// glibc's `fd_set`: 1024 bits in `unsigned long` words.
#[repr(C)]
#[derive(Default)]
pub(super) struct DescriptorSet {
    words: [c_ulong; 1024 / WORD_BITS],
}

impl DescriptorSet {
    /// Adds `fd` (must be below `SELECT_LIMIT`).
    pub(super) fn insert(&mut self, fd: RawFd) {
        let i = fd as usize;
        self.words[i / WORD_BITS] |= 1 << (i % WORD_BITS);
    }

    /// True if `fd` (below `SELECT_LIMIT`) is in the set.
    pub(super) fn contains(&self, fd: RawFd) -> bool {
        let i = fd as usize;
        self.words[i / WORD_BITS] & (1 << (i % WORD_BITS)) != 0
    }
}

extern "C" {
    fn socket(domain: c_int, ty: c_int, protocol: c_int) -> c_int;
    fn bind(fd: c_int, addr: *const c_void, len: u32) -> c_int;
    fn getsockname(fd: c_int, addr: *mut c_void, len: *mut u32) -> c_int;
    fn pipe2(fds: *mut c_int, flags: c_int) -> c_int;
    fn poll(fds: *mut PollEntry, nfds: c_ulong, timeout: c_int) -> c_int;
    fn select(
        nfds: c_int,
        readfds: *mut DescriptorSet,
        writefds: *mut DescriptorSet,
        errorfds: *mut DescriptorSet,
        timeout: *mut Timeval,
    ) -> c_int;
    fn clock_gettime(clock_id: c_int, tp: *mut Timespec) -> c_int;
    fn gettid() -> c_int;
    fn setpriority(which: c_int, who: u32, prio: c_int) -> c_int;
}

/// `CLOCK_MONOTONIC` as (seconds, nanoseconds); stops during suspend like Darwin's clock.
pub(super) fn monotonic() -> (i64, i64) {
    let mut ts = Timespec { secs: 0, nanos: 0 };
    // SAFETY: `ts` is a valid, writable timespec for the duration of the call.
    unsafe { clock_gettime(MONOTONIC_CLOCK, &mut ts) };
    (ts.secs, ts.nanos)
}

/// Lowers the calling thread's nice value; Linux applies it to the one thread named by its id.
/// Ordinary users may not raise priority, so failure is expected and ignored.
pub(super) fn raise_thread_priority() {
    // SAFETY: plain calls on the current thread with constant arguments.
    unsafe {
        let tid = gettid();
        setpriority(PROCESS_PRIORITY, tid as u32, IO_THREAD_NICE);
    }
}

/// A new close-on-exec datagram socket of `family`, or -1.
pub(super) fn datagram_socket(family: c_int) -> RawFd {
    // SAFETY: plain socket(2) call.
    unsafe { socket(family, DATAGRAM | CLOSE_ON_EXEC, 0) }
}

/// Binds `fd` to `[::]:port` (0 for any free port); the bound port.
pub(super) fn bind_v6_any(fd: RawFd, port: u16) -> Option<u16> {
    let mut b6 = V6Endpoint {
        family: V6_FAMILY as u16,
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
        family: V4_FAMILY as u16,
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

/// A close-on-exec pipe with both ends non-blocking: `[read, write]`.
pub(super) fn nonblocking_pipe() -> Option<[RawFd; 2]> {
    let mut fds: [c_int; 2] = [-1, -1];
    // SAFETY: `fds` has room for the two descriptors pipe2(2) writes.
    if unsafe { pipe2(fds.as_mut_ptr(), NON_BLOCKING | CLOSE_ON_EXEC) } != 0 {
        return None;
    }
    Some(fds)
}

/// `poll(2)` over `fds`.
pub(super) fn poll_entries(fds: &mut [PollEntry], timeout_millis: i32) -> c_int {
    // SAFETY: `fds` is a valid array of `fds.len()` pollfd structures.
    unsafe { poll(fds.as_mut_ptr(), fds.len() as c_ulong, timeout_millis) }
}

/// `select(2)` for readability of `set` with a timeout below one second.
pub(super) fn select_read(nfds: c_int, set: &mut DescriptorSet, timeout_us: u64) -> c_int {
    let mut tv = Timeval {
        secs: 0,
        micros: timeout_us as i64,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_match_glibc() {
        assert_eq!(std::mem::size_of::<V4Endpoint>(), 16);
        assert_eq!(std::mem::size_of::<V6Endpoint>(), 28);
        assert_eq!(std::mem::size_of::<Timeval>(), 16);
        assert_eq!(std::mem::size_of::<DescriptorSet>(), 128);
        assert_eq!(std::mem::size_of::<PollEntry>(), 8);
    }
}
