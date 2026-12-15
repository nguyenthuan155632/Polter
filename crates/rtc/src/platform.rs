//! System calls the standard library does not offer: socket options set before `bind`, the
//! wake pipe, `poll`/`select` on two descriptors, `inet_pton`, the monotonic clock and the
//! I/O thread's QoS class. macOS (Darwin) constants and structure layouts.

use std::ffi::{c_char, c_int, c_long, c_short, c_uint, c_void};
use std::net::UdpSocket;
use std::os::fd::{FromRawFd, RawFd};
use std::time::{SystemTime, UNIX_EPOCH};

const AF_INET: c_int = 2;
const AF_INET6: c_int = 30;
const SOCK_DGRAM: c_int = 2;
const IPPROTO_IPV6: c_int = 41;
const IPV6_V6ONLY: c_int = 27;
const SOL_SOCKET: c_int = 0xffff;
const SO_SNDBUF: c_int = 0x1001;
const SO_RCVBUF: c_int = 0x1002;
const F_GETFL: c_int = 3;
const F_SETFL: c_int = 4;
const O_NONBLOCK: c_int = 0x0004;
const POLLIN: c_short = 0x0001;
const POLLOUT: c_short = 0x0004;
const CLOCK_MONOTONIC: c_uint = 6;
const QOS_CLASS_USER_INTERACTIVE: c_uint = 0x21;
/// `FD_SETSIZE` of Darwin's `fd_set`.
pub(crate) const FD_SETSIZE: RawFd = 1024;

/// `EINTR`.
pub(crate) const EINTR: i32 = 4;
/// `EAGAIN` / `EWOULDBLOCK`.
pub(crate) const EAGAIN: i32 = 35;
/// `ENOBUFS`.
pub(crate) const ENOBUFS: i32 = 55;

#[repr(C)]
struct SockaddrIn {
    sin_len: u8,
    sin_family: u8,
    sin_port: u16,
    sin_addr: [u8; 4],
    sin_zero: [u8; 8],
}

#[repr(C)]
struct SockaddrIn6 {
    sin6_len: u8,
    sin6_family: u8,
    sin6_port: u16,
    sin6_flowinfo: u32,
    sin6_addr: [u8; 16],
    sin6_scope_id: u32,
}

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: c_short,
    revents: c_short,
}

#[repr(C)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: c_long,
}

#[repr(C)]
struct Timeval {
    tv_sec: i64,
    tv_usec: i32,
}

#[repr(C)]
struct FdSet {
    fds_bits: [i32; 32],
}

extern "C" {
    fn socket(domain: c_int, ty: c_int, protocol: c_int) -> c_int;
    fn setsockopt(fd: c_int, level: c_int, name: c_int, value: *const c_void, len: u32) -> c_int;
    fn bind(fd: c_int, addr: *const c_void, len: u32) -> c_int;
    fn getsockname(fd: c_int, addr: *mut c_void, len: *mut u32) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn pipe(fds: *mut c_int) -> c_int;
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, n: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, n: usize) -> isize;
    fn poll(fds: *mut PollFd, nfds: c_uint, timeout: c_int) -> c_int;
    fn select(
        nfds: c_int,
        readfds: *mut FdSet,
        writefds: *mut FdSet,
        errorfds: *mut FdSet,
        timeout: *mut Timeval,
    ) -> c_int;
    fn inet_pton(af: c_int, src: *const c_char, dst: *mut c_void) -> c_int;
    fn clock_gettime(clock_id: c_uint, tp: *mut Timespec) -> c_int;
    fn pthread_set_qos_class_self_np(qos: c_uint, relative_priority: c_int) -> c_int;
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Monotonic milliseconds (`CLOCK_MONOTONIC`).
pub(crate) fn now_ms() -> u64 {
    let ts = monotonic();
    (ts.tv_sec as u64) * 1000 + (ts.tv_nsec / 1_000_000) as u64
}

/// Monotonic microseconds (`CLOCK_MONOTONIC`).
pub(crate) fn now_us() -> u64 {
    let ts = monotonic();
    (ts.tv_sec as u64) * 1_000_000 + (ts.tv_nsec / 1000) as u64
}

fn monotonic() -> Timespec {
    let mut ts = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable timespec for the duration of the call.
    unsafe { clock_gettime(CLOCK_MONOTONIC, &mut ts) };
    ts
}

/// Wall-clock microseconds since the Unix epoch.
pub(crate) fn now_unix_us() -> u64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() * 1_000_000 + u64::from(d.subsec_micros()),
        Err(_) => 0,
    }
}

/// Raises the calling thread to the user-interactive QoS class (errors ignored).
pub(crate) fn set_thread_qos_user_interactive() {
    // SAFETY: plain call on the current thread with constant arguments.
    unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
}

/// `inet_pton(AF_INET, ...)`: the address octets, or `None` when the text is rejected.
pub(crate) fn inet_pton4(text: &[u8]) -> Option<[u8; 4]> {
    let c = c_text(text)?;
    let mut out = [0u8; 4];
    // SAFETY: `c` is NUL-terminated and `out` has room for an `in_addr` (4 bytes).
    let rc = unsafe { inet_pton(AF_INET, c.as_ptr().cast(), out.as_mut_ptr().cast()) };
    (rc == 1).then_some(out)
}

/// `inet_pton(AF_INET6, ...)`: the address octets, or `None` when the text is rejected.
pub(crate) fn inet_pton6(text: &[u8]) -> Option<[u8; 16]> {
    let c = c_text(text)?;
    let mut out = [0u8; 16];
    // SAFETY: `c` is NUL-terminated and `out` has room for an `in6_addr` (16 bytes).
    let rc = unsafe { inet_pton(AF_INET6, c.as_ptr().cast(), out.as_mut_ptr().cast()) };
    (rc == 1).then_some(out)
}

/// Copy of `text` up to its first NUL, NUL-terminated.
fn c_text(text: &[u8]) -> Option<Vec<u8>> {
    let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
    let mut v = Vec::with_capacity(end + 1);
    v.extend_from_slice(&text[..end]);
    v.push(0);
    Some(v)
}

fn set_int_opt(fd: RawFd, level: c_int, name: c_int, value: c_int) -> bool {
    // SAFETY: `value` lives across the call and its size is passed.
    unsafe {
        setsockopt(
            fd,
            level,
            name,
            (&value as *const c_int).cast(),
            std::mem::size_of::<c_int>() as u32,
        ) == 0
    }
}

fn close_fd(fd: RawFd) {
    // SAFETY: `fd` is a descriptor this module opened and nothing else owns.
    unsafe { close(fd) };
}

/// The session's UDP socket: dual-stack `[::]:0` with `IPV6_V6ONLY` cleared when possible,
/// else `0.0.0.0:0`; non-blocking, 1 MiB send and receive buffers.
pub(crate) struct BoundSocket {
    /// The socket.
    pub(crate) sock: UdpSocket,
    /// Its descriptor (owned by `sock`).
    pub(crate) fd: RawFd,
    /// True when bound to the IPv6 wildcard with IPv4-mapped peers.
    pub(crate) is_dual_stack: bool,
    /// Bound local port.
    pub(crate) local_port: u16,
}

/// Creates and binds the session socket the way the engine always has.
pub(crate) fn create_udp_socket() -> Option<BoundSocket> {
    let mut dual_stack = false;
    let mut local_port = 0u16;
    // SAFETY: plain socket(2) call.
    let mut fd = unsafe { socket(AF_INET6, SOCK_DGRAM, 0) };
    if fd >= 0 {
        if set_int_opt(fd, IPPROTO_IPV6, IPV6_V6ONLY, 0) {
            let mut b6 = SockaddrIn6 {
                sin6_len: std::mem::size_of::<SockaddrIn6>() as u8,
                sin6_family: AF_INET6 as u8,
                sin6_port: 0,
                sin6_flowinfo: 0,
                sin6_addr: [0; 16],
                sin6_scope_id: 0,
            };
            let len = std::mem::size_of::<SockaddrIn6>() as u32;
            // SAFETY: `b6` is a valid sockaddr_in6 of `len` bytes.
            if unsafe { bind(fd, (&b6 as *const SockaddrIn6).cast(), len) } == 0 {
                let mut alen = len;
                // SAFETY: `b6` is writable for `alen` bytes.
                if unsafe { getsockname(fd, (&mut b6 as *mut SockaddrIn6).cast(), &mut alen) } == 0
                {
                    local_port = u16::from_be(b6.sin6_port);
                    dual_stack = true;
                }
            }
        }
        if !dual_stack {
            close_fd(fd);
            fd = -1;
        }
    }
    if !dual_stack {
        // SAFETY: plain socket(2) call.
        fd = unsafe { socket(AF_INET, SOCK_DGRAM, 0) };
        if fd < 0 {
            return None;
        }
        let mut b4 = SockaddrIn {
            sin_len: std::mem::size_of::<SockaddrIn>() as u8,
            sin_family: AF_INET as u8,
            sin_port: 0,
            sin_addr: [0; 4],
            sin_zero: [0; 8],
        };
        let len = std::mem::size_of::<SockaddrIn>() as u32;
        // SAFETY: `b4` is a valid sockaddr_in of `len` bytes.
        if unsafe { bind(fd, (&b4 as *const SockaddrIn).cast(), len) } != 0 {
            close_fd(fd);
            return None;
        }
        let mut alen = len;
        // SAFETY: `b4` is writable for `alen` bytes.
        if unsafe { getsockname(fd, (&mut b4 as *mut SockaddrIn).cast(), &mut alen) } != 0 {
            close_fd(fd);
            return None;
        }
        local_port = u16::from_be(b4.sin_port);
    }
    // SAFETY: `fd` is an open datagram socket owned by nobody else; the UdpSocket takes it.
    let sock = unsafe { UdpSocket::from_raw_fd(fd) };
    let _ = sock.set_nonblocking(true);
    let buf_sz: c_int = 1024 * 1024;
    let _ = set_int_opt(fd, SOL_SOCKET, SO_SNDBUF, buf_sz);
    let _ = set_int_opt(fd, SOL_SOCKET, SO_RCVBUF, buf_sz);
    Some(BoundSocket {
        sock,
        fd,
        is_dual_stack: dual_stack,
        local_port,
    })
}

fn set_nonblocking(fd: RawFd) {
    // SAFETY: fcntl on a descriptor this module owns.
    unsafe {
        let flags = fcntl(fd, F_GETFL, 0);
        if flags >= 0 {
            fcntl(fd, F_SETFL, flags | O_NONBLOCK);
        }
    }
}

/// Non-blocking self-pipe that wakes the I/O thread out of `poll`/`select`.
pub(crate) struct WakePipe {
    /// Read end.
    pub(crate) rd: RawFd,
    /// Write end.
    pub(crate) wr: RawFd,
}

impl WakePipe {
    /// Opens the pipe with both ends non-blocking.
    pub(crate) fn new() -> Option<WakePipe> {
        let mut fds: [c_int; 2] = [-1, -1];
        // SAFETY: `fds` has room for the two descriptors pipe(2) writes.
        if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
            return None;
        }
        set_nonblocking(fds[0]);
        set_nonblocking(fds[1]);
        Some(WakePipe {
            rd: fds[0],
            wr: fds[1],
        })
    }

    /// Writes one byte (errors, including a full pipe, are ignored).
    pub(crate) fn wake(&self) {
        let b = 1u8;
        // SAFETY: one readable byte from a live local.
        unsafe { write(self.wr, (&b as *const u8).cast(), 1) };
    }

    /// Reads everything queued in the pipe.
    pub(crate) fn drain(&self) {
        let mut drain = [0u8; 64];
        // SAFETY: `drain` is writable for its full length.
        while unsafe { read(self.rd, drain.as_mut_ptr().cast(), drain.len()) } > 0 {}
    }
}

impl Drop for WakePipe {
    fn drop(&mut self) {
        close_fd(self.rd);
        close_fd(self.wr);
    }
}

/// `poll` on the socket (POLLIN, plus POLLOUT when asked) and the wake pipe (POLLIN).
/// Returns (socket readable, pipe readable), or the errno of a failed call.
pub(crate) fn poll_sock_and_pipe(
    sock_fd: RawFd,
    want_write: bool,
    pipe_fd: RawFd,
    timeout_ms: i32,
) -> Result<(bool, bool), i32> {
    let mut fds = [
        PollFd {
            fd: sock_fd,
            events: POLLIN | if want_write { POLLOUT } else { 0 },
            revents: 0,
        },
        PollFd {
            fd: pipe_fd,
            events: POLLIN,
            revents: 0,
        },
    ];
    // SAFETY: `fds` is a valid array of two pollfd structures.
    let pr = unsafe { poll(fds.as_mut_ptr(), 2, timeout_ms) };
    if pr < 0 {
        return Err(errno());
    }
    Ok((
        (fds[0].revents & POLLIN) != 0,
        (fds[1].revents & POLLIN) != 0,
    ))
}

fn fd_set_insert(set: &mut FdSet, fd: RawFd) {
    let i = fd as usize;
    set.fds_bits[i / 32] |= 1i32 << (i % 32);
}

fn fd_set_contains(set: &FdSet, fd: RawFd) -> bool {
    let i = fd as usize;
    set.fds_bits[i / 32] & (1i32 << (i % 32)) != 0
}

/// `select` for readability of the socket and the wake pipe with a microsecond timeout
/// (both descriptors must be below `FD_SETSIZE`). Returns (ready count, socket readable,
/// pipe readable), or the errno of a failed call.
pub(crate) fn select_sock_and_pipe(
    sock_fd: RawFd,
    pipe_fd: RawFd,
    timeout_us: u64,
) -> Result<(i32, bool, bool), i32> {
    let mut rfds = FdSet { fds_bits: [0; 32] };
    fd_set_insert(&mut rfds, sock_fd);
    fd_set_insert(&mut rfds, pipe_fd);
    let max_fd = sock_fd.max(pipe_fd);
    let mut tv = Timeval {
        tv_sec: 0,
        tv_usec: timeout_us as i32,
    };
    // SAFETY: `rfds` and `tv` are valid for the call; the other sets are null.
    let sr = unsafe {
        select(
            max_fd + 1,
            &mut rfds,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut tv,
        )
    };
    if sr < 0 {
        return Err(errno());
    }
    if sr == 0 {
        return Ok((0, false, false));
    }
    Ok((
        sr,
        fd_set_contains(&rfds, sock_fd),
        fd_set_contains(&rfds, pipe_fd),
    ))
}
