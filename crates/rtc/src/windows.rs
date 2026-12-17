//! Windows: the session socket, wake signal, `WSAPoll`/`select` and the clock come from
//! `polter-win-system`, which also turns off the UDP reset reports one unreachable peer would
//! otherwise raise on the shared socket. Error numbers are the Winsock ones.

use std::net::{Ipv4Addr, Ipv6Addr};

use polter_win_system::net as wnet;

pub(crate) use wnet::WakeSignal;

use super::{BoundSocket, RawSock};

/// `WSAEINTR`.
pub(crate) const EINTR: i32 = wnet::EINTR;
/// `WSAEWOULDBLOCK`.
pub(crate) const EAGAIN: i32 = wnet::EAGAIN;
/// `WSAENOBUFS`.
pub(crate) const ENOBUFS: i32 = wnet::ENOBUFS;

/// The performance counter as (seconds, nanoseconds). It keeps counting while the computer
/// sleeps; after a wake the consent check ends a session that saw no STUN for 30 s, which a
/// sleep that long would have ended anyway.
pub(super) fn monotonic() -> (i64, i64) {
    let ns = polter_win_system::clock::uptime_ns();
    ((ns / 1_000_000_000) as i64, (ns % 1_000_000_000) as i64)
}

/// Raises the I/O thread to `THREAD_PRIORITY_HIGHEST` (allowed without administrator rights).
pub(super) fn raise_thread_priority() {
    let _ = wnet::raise_thread_priority();
}

/// Creates and binds the session socket: dual-stack when possible, non-blocking, 1 MiB buffers.
pub(crate) fn create_udp_socket() -> Option<BoundSocket> {
    let b = wnet::create_udp_socket()?;
    Some(BoundSocket {
        sock: b.sock,
        fd: b.raw,
        v4_mapped: b.v4_mapped,
        near_port: b.near_port,
    })
}

/// `WSAPoll` on the socket and the wake socket: (socket readable, wake readable).
pub(crate) fn poll_sock_and_pipe(
    raw_fd: RawSock,
    want_write: bool,
    signal_fd: RawSock,
    timeout_millis: i32,
) -> Result<(bool, bool), i32> {
    wnet::poll_sock_and_wake(raw_fd, want_write, signal_fd, timeout_millis)
}

/// `select` for readability with a microsecond timeout: (ready count, socket, wake).
pub(crate) fn select_sock_and_pipe(
    raw_fd: RawSock,
    signal_fd: RawSock,
    timeout_us: u64,
) -> Result<(i32, bool, bool), i32> {
    wnet::select_sock_and_wake(raw_fd, signal_fd, timeout_us)
}

/// Text up to its first NUL.
fn text_of(text: &[u8]) -> Option<&str> {
    let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
    std::str::from_utf8(&text[..end]).ok()
}

/// Dotted-quad IPv4 text to octets (the standard library parser: four decimal parts, no
/// leading zeros, as `inet_pton` wants).
pub(crate) fn inet_pton4(text: &[u8]) -> Option<[u8; 4]> {
    text_of(text)?.parse::<Ipv4Addr>().ok().map(|a| a.octets())
}

/// IPv6 text to octets; a zone (`%...`) is rejected as by `inet_pton`.
pub(crate) fn inet_pton6(text: &[u8]) -> Option<[u8; 16]> {
    text_of(text)?.parse::<Ipv6Addr>().ok().map(|a| a.octets())
}
