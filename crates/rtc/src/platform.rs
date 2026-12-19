//! System calls the standard library does not offer: socket options set before `bind`, the
//! wake pipe, `poll`/`select` on two descriptors, `inet_pton`, the monotonic clock and the
//! I/O thread's priority. Constants, structure layouts and the calls whose types differ live in
//! the per-system module `os`. On Windows `os` is a thin layer over `polter-win-system`, and the
//! Unix descriptor code below is left out.

#[cfg(unix)]
use std::ffi::{c_char, c_int, c_void};
use std::net::UdpSocket;
#[cfg(unix)]
use std::os::fd::{FromRawFd, RawFd};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod os;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod os;
#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod os;

#[cfg(target_os = "windows")]
pub(crate) use os::{
    create_udp_socket, inet_pton4, inet_pton6, poll_sock_and_pipe, select_sock_and_pipe, WakeSignal,
};
pub(crate) use os::{EAGAIN, EINTR, ENOBUFS};

/// A socket as the I/O loop waits on it: a descriptor on Unix, a `SOCKET` on Windows.
#[cfg(unix)]
pub(crate) type RawSock = RawFd;
/// A socket as the I/O loop waits on it: a descriptor on Unix, a `SOCKET` on Windows.
#[cfg(target_os = "windows")]
pub(crate) type RawSock = std::os::windows::io::RawSocket;

/// True when `select` can take the socket: Unix `fd_set`s hold descriptors below
/// `SELECT_LIMIT`; a Windows `FD_SET` lists sockets by handle, so any socket fits.
#[cfg(unix)]
pub(crate) fn selectable(fd: RawSock) -> bool {
    (0..os::SELECT_LIMIT).contains(&fd)
}

/// True when `select` can take the socket: Unix `fd_set`s hold descriptors below
/// `SELECT_LIMIT`; a Windows `FD_SET` lists sockets by handle, so any socket fits.
#[cfg(target_os = "windows")]
pub(crate) fn selectable(_sock: RawSock) -> bool {
    true
}

/// True for a receive error that only says one datagram was longer than the buffer: Windows
/// reports it (`WSAEMSGSIZE`) where Unix truncates silently. The datagram is gone either way.
#[cfg(target_os = "windows")]
pub(crate) fn datagram_truncated(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(polter_win_system::net::MSG_TOO_BIG)
}

/// True for a receive error that only says one datagram was longer than the buffer: Windows
/// reports it (`WSAEMSGSIZE`) where Unix truncates silently. Never on Unix.
#[cfg(unix)]
pub(crate) fn datagram_truncated(_err: &std::io::Error) -> bool {
    false
}

#[cfg(unix)]
const POLLIN: i16 = 0x0001;
#[cfg(unix)]
const POLLOUT: i16 = 0x0004;

/// `struct pollfd` (same layout on both systems).
#[cfg(unix)]
#[repr(C)]
pub(crate) struct PollEntry {
    fd: c_int,
    events: i16,
    revents: i16,
}

#[cfg(unix)]
extern "C" {
    fn setsockopt(fd: c_int, level: c_int, name: c_int, value: *const c_void, len: u32) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, n: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, n: usize) -> isize;
    fn inet_pton(af: c_int, src: *const c_char, dst: *mut c_void) -> c_int;
}

#[cfg(unix)]
fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Monotonic milliseconds.
pub(crate) fn now_millis() -> u64 {
    let (secs, nanos) = os::monotonic();
    (secs as u64) * 1000 + (nanos / 1_000_000) as u64
}

/// Monotonic microseconds.
pub(crate) fn now_micros() -> u64 {
    let (secs, nanos) = os::monotonic();
    (secs as u64) * 1_000_000 + (nanos / 1000) as u64
}

/// Wall-clock microseconds since the Unix epoch.
pub(crate) fn unix_micros() -> u64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() * 1_000_000 + u64::from(d.subsec_micros()),
        Err(_) => 0,
    }
}

/// Raises the calling thread's scheduling priority as far as the system allows (errors ignored).
pub(crate) fn set_thread_qos_user_interactive() {
    os::raise_thread_priority();
}

/// `inet_pton(AF_INET, ...)`: the address octets, or `None` when the text is rejected.
#[cfg(unix)]
pub(crate) fn inet_pton4(text: &[u8]) -> Option<[u8; 4]> {
    let c = c_text(text)?;
    let mut out = [0u8; 4];
    // SAFETY: `c` is NUL-terminated and `out` has room for an `in_addr` (4 bytes).
    let rc = unsafe { inet_pton(os::V4_FAMILY, c.as_ptr().cast(), out.as_mut_ptr().cast()) };
    (rc == 1).then_some(out)
}

/// `inet_pton(AF_INET6, ...)`: the address octets, or `None` when the text is rejected.
#[cfg(unix)]
pub(crate) fn inet_pton6(text: &[u8]) -> Option<[u8; 16]> {
    let c = c_text(text)?;
    let mut out = [0u8; 16];
    // SAFETY: `c` is NUL-terminated and `out` has room for an `in6_addr` (16 bytes).
    let rc = unsafe { inet_pton(os::V6_FAMILY, c.as_ptr().cast(), out.as_mut_ptr().cast()) };
    (rc == 1).then_some(out)
}

/// Copy of `text` up to its first NUL, NUL-terminated.
#[cfg(unix)]
fn c_text(text: &[u8]) -> Option<Vec<u8>> {
    let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
    let mut v = Vec::with_capacity(end + 1);
    v.extend_from_slice(&text[..end]);
    v.push(0);
    Some(v)
}

#[cfg(unix)]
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

#[cfg(unix)]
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
    pub(crate) fd: RawSock,
    /// True when bound to the IPv6 wildcard with IPv4-mapped peers.
    pub(crate) v4_mapped: bool,
    /// Bound local port.
    pub(crate) near_port: u16,
}

/// Ports the session socket may bind, read once from `POLTER_RTC_PORTS` (`<lo>-<hi>` or one
/// port); `None` for any free port. An invalid value is ignored with a warning.
#[cfg(unix)]
fn port_range() -> Option<(u16, u16)> {
    static RANGE: std::sync::OnceLock<Option<(u16, u16)>> = std::sync::OnceLock::new();
    *RANGE.get_or_init(|| {
        let text = std::env::var("POLTER_RTC_PORTS").ok()?;
        let range = parse_port_range(&text);
        if range.is_none() {
            eprintln!("polter: ignoring POLTER_RTC_PORTS={text:?}: expected <lo>-<hi> or a port");
        }
        range
    })
}

/// `<lo>-<hi>` or a single port, with `0 < lo <= hi`.
#[cfg(unix)]
pub(crate) fn parse_port_range(text: &str) -> Option<(u16, u16)> {
    let text = text.trim();
    let (lo, hi) = text.split_once('-').unwrap_or((text, text));
    let lo: u16 = lo.trim().parse().ok()?;
    let hi: u16 = hi.trim().parse().ok()?;
    (lo > 0 && lo <= hi).then_some((lo, hi))
}

/// Binds `fd` to the first free port of `range` (any free port when `None`) with `bind`.
#[cfg(unix)]
fn bind_in(
    fd: RawFd,
    range: Option<(u16, u16)>,
    bind: fn(RawFd, u16) -> Option<u16>,
) -> Option<u16> {
    match range {
        None => bind(fd, 0),
        Some((lo, hi)) => (lo..=hi).find_map(|port| bind(fd, port)),
    }
}

/// Creates and binds the session socket the way the engine always has, on a port from
/// `POLTER_RTC_PORTS` when it is set.
#[cfg(unix)]
pub(crate) fn create_udp_socket() -> Option<BoundSocket> {
    create_udp_socket_in(port_range())
}

/// [`create_udp_socket`] on the first free port of `range`; `None` when none is free.
#[cfg(unix)]
pub(crate) fn create_udp_socket_in(range: Option<(u16, u16)>) -> Option<BoundSocket> {
    let mut bound: Option<(RawFd, u16, bool)> = None;
    let fd = os::datagram_socket(os::V6_FAMILY);
    if fd >= 0 {
        let port = if set_int_opt(fd, os::V6_LEVEL, os::V6_ONLY_OPT, 0) {
            bind_in(fd, range, os::bind_v6_any)
        } else {
            None
        };
        match port {
            Some(p) => bound = Some((fd, p, true)),
            None => close_fd(fd),
        }
    }
    if bound.is_none() {
        let fd = os::datagram_socket(os::V4_FAMILY);
        if fd < 0 {
            return None;
        }
        let Some(port) = bind_in(fd, range, os::bind_v4_any) else {
            close_fd(fd);
            return None;
        };
        bound = Some((fd, port, false));
    }
    let (fd, near_port, mapped) = bound?;
    // SAFETY: `fd` is an open datagram socket owned by nobody else; the UdpSocket takes it.
    let sock = unsafe { UdpSocket::from_raw_fd(fd) };
    let _ = sock.set_nonblocking(true);
    let buffer_bytes: c_int = 1024 * 1024;
    for (forced, plain) in [
        (os::SEND_BUFFER_FORCE_OPT, os::SEND_BUFFER_OPT),
        (os::RECV_BUFFER_FORCE_OPT, os::RECV_BUFFER_OPT),
    ] {
        // The forced option passes the system maximum when the process may; else the plain
        // option asks for as much as the maximum allows.
        let raised = forced.is_some_and(|opt| set_int_opt(fd, os::SOCKET_LEVEL, opt, buffer_bytes));
        if !raised {
            let _ = set_int_opt(fd, os::SOCKET_LEVEL, plain, buffer_bytes);
        }
    }
    Some(BoundSocket {
        sock,
        fd,
        v4_mapped: mapped,
        near_port,
    })
}

/// Non-blocking self-pipe that wakes the I/O thread out of `poll`/`select`.
#[cfg(unix)]
pub(crate) struct WakeSignal {
    /// Read end.
    pub(crate) rd: RawFd,
    /// Write end.
    pub(crate) wr: RawFd,
}

#[cfg(unix)]
impl WakeSignal {
    /// Opens the pipe with both ends non-blocking.
    pub(crate) fn new() -> Option<WakeSignal> {
        let [rd, wr] = os::nonblocking_pipe()?;
        Some(WakeSignal { rd, wr })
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

#[cfg(unix)]
impl Drop for WakeSignal {
    fn drop(&mut self) {
        close_fd(self.rd);
        close_fd(self.wr);
    }
}

/// `poll` on the socket (POLLIN, plus POLLOUT when asked) and the wake pipe (POLLIN).
/// Returns (socket readable, pipe readable), or the errno of a failed call.
#[cfg(unix)]
pub(crate) fn poll_sock_and_pipe(
    raw_fd: RawFd,
    want_write: bool,
    signal_fd: RawFd,
    timeout_millis: i32,
) -> Result<(bool, bool), i32> {
    let mut fds = [
        PollEntry {
            fd: raw_fd,
            events: POLLIN | if want_write { POLLOUT } else { 0 },
            revents: 0,
        },
        PollEntry {
            fd: signal_fd,
            events: POLLIN,
            revents: 0,
        },
    ];
    if os::poll_entries(&mut fds, timeout_millis) < 0 {
        return Err(errno());
    }
    Ok((
        (fds[0].revents & POLLIN) != 0,
        (fds[1].revents & POLLIN) != 0,
    ))
}

/// `select` for readability of the socket and the wake pipe with a microsecond timeout
/// (both descriptors must be below `SELECT_LIMIT`). Returns (ready count, socket readable,
/// pipe readable), or the errno of a failed call.
#[cfg(unix)]
pub(crate) fn select_sock_and_pipe(
    raw_fd: RawFd,
    signal_fd: RawFd,
    timeout_us: u64,
) -> Result<(i32, bool, bool), i32> {
    if !selectable(raw_fd) || !selectable(signal_fd) {
        return Err(os::EBADF);
    }
    let mut set = os::DescriptorSet::default();
    set.insert(raw_fd);
    set.insert(signal_fd);
    let sr = os::select_read(raw_fd.max(signal_fd) + 1, &mut set, timeout_us.min(999_999));
    if sr < 0 {
        return Err(errno());
    }
    if sr == 0 {
        return Ok((0, false, false));
    }
    Ok((sr, set.contains(raw_fd), set.contains(signal_fd)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_is_monotonic_and_consistent() {
        let a = now_micros();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let b = now_micros();
        assert!(b >= a + 15_000, "{a} -> {b}");
        let ms = now_millis();
        assert!(ms >= b / 1000 && ms <= b / 1000 + 1000);
    }

    #[test]
    fn socket_binds_nonblocking_with_buffers() {
        let bound = create_udp_socket().expect("socket");
        assert!(bound.near_port != 0);
        let mut buf = [0u8; 16];
        let err = bound.sock.recv_from(&mut buf).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(EAGAIN));
        // Loopback datagram through the same socket reaches it.
        let target: std::net::SocketAddr = if bound.v4_mapped {
            format!("[::1]:{}", bound.near_port).parse().unwrap()
        } else {
            format!("127.0.0.1:{}", bound.near_port).parse().unwrap()
        };
        bound.sock.send_to(b"ping", target).unwrap();
        let wake = WakeSignal::new().unwrap();
        let (sock_r, pipe_r) = poll_sock_and_pipe(bound.fd, false, wake.rd, 1000).unwrap();
        assert!(sock_r && !pipe_r);
        assert_eq!(bound.sock.recv_from(&mut buf).unwrap().0, 4);
    }

    #[test]
    fn port_ranges_parse() {
        assert_eq!(parse_port_range("40000-40010"), Some((40000, 40010)));
        assert_eq!(parse_port_range(" 40000 - 40000 "), Some((40000, 40000)));
        assert_eq!(parse_port_range("41000"), Some((41000, 41000)));
        assert_eq!(parse_port_range("0-10"), None);
        assert_eq!(parse_port_range("10-9"), None);
        assert_eq!(parse_port_range("70000"), None);
        assert_eq!(parse_port_range("a-b"), None);
        assert_eq!(parse_port_range(""), None);
    }

    #[test]
    fn socket_binds_the_first_free_port_of_a_range() {
        // A free port pair found by binding to any port, then released.
        let probe = create_udp_socket_in(None).expect("socket");
        let lo = probe.near_port;
        drop(probe);
        let Some(hi) = lo.checked_add(1) else { return };
        let first = create_udp_socket_in(Some((lo, hi))).expect("first port");
        assert_eq!(first.near_port, lo);
        let second = create_udp_socket_in(Some((lo, hi)));
        if let Some(second) = &second {
            assert_eq!(second.near_port, hi);
        }
        // The range is exhausted: no fallback to an ephemeral port.
        if second.is_some() {
            assert!(create_udp_socket_in(Some((lo, hi))).is_none());
        }
        assert!(create_udp_socket_in(Some((lo, lo))).is_none());
    }

    #[test]
    fn wake_pipe_wakes_poll_and_select() {
        let bound = create_udp_socket().expect("socket");
        let wake = WakeSignal::new().unwrap();
        assert_eq!(
            select_sock_and_pipe(bound.fd, wake.rd, 2000).unwrap(),
            (0, false, false)
        );
        wake.wake();
        let (n, sock_r, pipe_r) = select_sock_and_pipe(bound.fd, wake.rd, 500_000).unwrap();
        assert_eq!((n, sock_r, pipe_r), (1, false, true));
        assert_eq!(
            poll_sock_and_pipe(bound.fd, false, wake.rd, 1000).unwrap(),
            (false, true)
        );
        wake.drain();
        assert_eq!(
            poll_sock_and_pipe(bound.fd, false, wake.rd, 0).unwrap(),
            (false, false)
        );
    }

    #[test]
    fn inet_pton_parses_both_families() {
        assert_eq!(inet_pton4(b"100.64.1.2"), Some([100, 64, 1, 2]));
        assert_eq!(inet_pton4(b"1.2.3"), None);
        let six = inet_pton6(b"fd7a:115c:a1e0::1").unwrap();
        assert_eq!(&six[..4], &[0xfd, 0x7a, 0x11, 0x5c]);
        assert_eq!(six[15], 1);
        assert_eq!(inet_pton6(b"zz::1"), None);
    }
}
