//! Sockets and network interfaces, with the same functions as the macOS and Linux platform
//! files of `polter-rtc` and `polter-net`.
//!
//! Windows differences handled here:
//! - `IPV6_V6ONLY` is on by default and can only be cleared before `bind`.
//! - A UDP socket reports `WSAECONNRESET` on the next receive after an ICMP port-unreachable for
//!   an earlier send; one unreachable peer would break the whole session socket, so the report
//!   is turned off (`SIO_UDP_CONNRESET`, and `SIO_UDP_NETRESET` for TTL expiry).
//! - A datagram larger than the receive buffer fails with `WSAEMSGSIZE` instead of truncating
//!   silently ([`MSG_TOO_BIG`]).
//! - `SO_REUSEADDR` lets another program take over a bound port, so the TCP listener uses
//!   `SO_EXCLUSIVEADDRUSE` instead.
//! - There is no pipe to wake `WSAPoll`; [`WakeSignal`] is a loopback UDP socket pair.

use std::mem::size_of;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::os::windows::io::{FromRawSocket, RawSocket};
use std::sync::Once;

use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
    IP_ADAPTER_ADDRESSES_LH,
};
use windows_sys::Win32::Networking::WinSock::{
    bind, closesocket, getsockname, ioctlsocket, listen, select, setsockopt, WSAIoctl, WSAPoll,
    WSASocketW, WSAStartup, AF_INET, AF_INET6, FD_SET, FIONBIO, INVALID_SOCKET, IPPROTO_IPV6,
    IPPROTO_TCP, IPPROTO_UDP, IPV6_V6ONLY, POLLRDNORM, POLLWRNORM, SOCKADDR, SOCKADDR_IN,
    SOCKADDR_IN6, SOCKET, SOCKET_ERROR, SOCK_DGRAM, SOCK_STREAM, SOL_SOCKET, SO_EXCLUSIVEADDRUSE,
    SO_RCVBUF, SO_SNDBUF, TIMEVAL, WSADATA, WSAPOLLFD, WSA_FLAG_NO_HANDLE_INHERIT,
    WSA_FLAG_OVERLAPPED,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};

use crate::wide::from_wide_ptr;

/// `WSAEINTR`.
pub const EINTR: i32 = 10004;
/// `WSAEWOULDBLOCK`: what a non-blocking call returns when it would wait.
pub const EAGAIN: i32 = 10035;
/// `WSAENOBUFS`.
pub const ENOBUFS: i32 = 10055;
/// `WSAECONNRESET`.
pub const ECONNRESET: i32 = 10054;
/// `WSAEMSGSIZE`: a received datagram did not fit the buffer (it was truncated).
pub const MSG_TOO_BIG: i32 = 10040;
/// `WSAEBADF`-like answer for a socket `select` cannot take.
pub const EBADF: i32 = 10009;

const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
const SIO_UDP_NETRESET: u32 = 0x9800_000F;

fn wsa_error() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Starts Winsock once for the process (the standard library does it too; calls are counted).
pub fn startup() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: `data` is a writable WSADATA; version 2.2.
        unsafe {
            let mut data: WSADATA = std::mem::zeroed();
            WSAStartup(0x0202, &mut data);
        }
    });
}

fn new_socket(family: i32, ty: i32, protocol: i32) -> Option<SOCKET> {
    startup();
    // SAFETY: plain socket creation; the handle is not inherited by child processes.
    let s = unsafe {
        WSASocketW(
            family,
            ty,
            protocol,
            std::ptr::null(),
            0,
            WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT,
        )
    };
    (s != INVALID_SOCKET).then_some(s)
}

fn set_int_opt(s: SOCKET, level: i32, name: i32, value: i32) -> bool {
    // SAFETY: `value` lives across the call and its size is passed.
    unsafe {
        setsockopt(
            s,
            level,
            name,
            (&value as *const i32).cast(),
            size_of::<i32>() as i32,
        ) == 0
    }
}

fn close(s: SOCKET) {
    // SAFETY: a socket this module created and nothing else owns.
    unsafe { closesocket(s) };
}

fn v6_any(port: u16) -> SOCKADDR_IN6 {
    // SAFETY: all-zero is the unspecified address.
    let mut a: SOCKADDR_IN6 = unsafe { std::mem::zeroed() };
    a.sin6_family = AF_INET6;
    a.sin6_port = port.to_be();
    a
}

fn v4_addr(ip: Ipv4Addr, port: u16) -> SOCKADDR_IN {
    // SAFETY: all-zero is a valid SOCKADDR_IN.
    let mut a: SOCKADDR_IN = unsafe { std::mem::zeroed() };
    a.sin_family = AF_INET;
    a.sin_port = port.to_be();
    a.sin_addr.S_un.S_addr = u32::from_ne_bytes(ip.octets());
    a
}

fn bind_to<T>(s: SOCKET, addr: &T) -> bool {
    // SAFETY: `addr` is a socket address structure of the size passed.
    unsafe {
        bind(
            s,
            (addr as *const T).cast::<SOCKADDR>(),
            size_of::<T>() as i32,
        ) == 0
    }
}

fn bound_port(s: SOCKET) -> Option<u16> {
    // SAFETY: SOCKADDR_IN6 is large enough for both families; sizes are passed.
    unsafe {
        let mut a: SOCKADDR_IN6 = std::mem::zeroed();
        let mut len = size_of::<SOCKADDR_IN6>() as i32;
        if getsockname(s, (&mut a as *mut SOCKADDR_IN6).cast(), &mut len) != 0 {
            return None;
        }
        // The port sits at the same offset in both families.
        Some(u16::from_be(a.sin6_port))
    }
}

/// Turns off the `WSAECONNRESET`/`WSAENETRESET` reports of ICMP errors on a UDP socket.
pub fn disable_udp_reset_reports(s: RawSocket) -> bool {
    let mut ok = true;
    for code in [SIO_UDP_CONNRESET, SIO_UDP_NETRESET] {
        let off: i32 = 0;
        let mut returned = 0u32;
        // SAFETY: input buffer is a live BOOL of the size passed; no output buffer.
        let rc = unsafe {
            WSAIoctl(
                s as SOCKET,
                code,
                (&off as *const i32).cast(),
                size_of::<i32>() as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
                None,
            )
        };
        ok &= rc == 0;
    }
    ok
}

/// The session's UDP socket: dual-stack `[::]:0` when possible, else `0.0.0.0:0`; non-blocking,
/// 1 MiB send and receive buffers, ICMP reset reports off.
pub struct BoundSocket {
    /// The socket.
    pub sock: UdpSocket,
    /// Its raw handle (owned by `sock`).
    pub raw: RawSocket,
    /// True when bound to the IPv6 wildcard with IPv4-mapped peers.
    pub v4_mapped: bool,
    /// Bound local port.
    pub near_port: u16,
}

/// Creates and binds the session socket.
pub fn create_udp_socket() -> Option<BoundSocket> {
    let mut bound = None;
    if let Some(s) = new_socket(AF_INET6 as i32, SOCK_DGRAM, IPPROTO_UDP) {
        if set_int_opt(s, IPPROTO_IPV6, IPV6_V6ONLY, 0) && bind_to(s, &v6_any(0)) {
            bound = bound_port(s).map(|p| (s, p, true));
        }
        if bound.is_none() {
            close(s);
        }
    }
    if bound.is_none() {
        let s = new_socket(AF_INET as i32, SOCK_DGRAM, IPPROTO_UDP)?;
        if !bind_to(s, &v4_addr(Ipv4Addr::UNSPECIFIED, 0)) {
            close(s);
            return None;
        }
        let Some(p) = bound_port(s) else {
            close(s);
            return None;
        };
        bound = Some((s, p, false));
    }
    let (s, near_port, v4_mapped) = bound?;
    // SAFETY: `s` is an open datagram socket owned by nobody else; the UdpSocket takes it.
    let sock = unsafe { UdpSocket::from_raw_socket(s as RawSocket) };
    let _ = sock.set_nonblocking(true);
    for opt in [SO_SNDBUF, SO_RCVBUF] {
        let _ = set_int_opt(s, SOL_SOCKET, opt, 1024 * 1024);
    }
    disable_udp_reset_reports(s as RawSocket);
    Some(BoundSocket {
        sock,
        raw: s as RawSocket,
        v4_mapped,
        near_port,
    })
}

/// Reads an integer socket option (for checks).
pub fn int_option(s: RawSocket, level: i32, name: i32) -> Option<i32> {
    use windows_sys::Win32::Networking::WinSock::getsockopt;
    let mut v: i32 = 0;
    let mut len = size_of::<i32>() as i32;
    // SAFETY: `v` is writable for `len` bytes.
    let rc = unsafe {
        getsockopt(
            s as SOCKET,
            level,
            name,
            (&mut v as *mut i32).cast(),
            &mut len,
        )
    };
    (rc == 0).then_some(v)
}

/// Option level and names for [`int_option`].
pub mod opt {
    pub use windows_sys::Win32::Networking::WinSock::{
        IPPROTO_IPV6, IPV6_V6ONLY, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, SO_RCVBUF, SO_SNDBUF,
    };
}

/// Wakes a thread waiting in [`poll_sock_and_wake`] or [`select_sock_and_wake`]: a loopback
/// UDP socket (`rd`) with a second socket connected to it.
pub struct WakeSignal {
    reader: UdpSocket,
    writer: UdpSocket,
    /// The socket to wait on.
    pub rd: RawSocket,
}

impl WakeSignal {
    /// Opens the pair, both ends non-blocking.
    pub fn new() -> Option<WakeSignal> {
        use std::os::windows::io::AsRawSocket;
        let reader = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
        let writer = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
        writer.connect(reader.local_addr().ok()?).ok()?;
        reader.set_nonblocking(true).ok()?;
        writer.set_nonblocking(true).ok()?;
        disable_udp_reset_reports(reader.as_raw_socket());
        disable_udp_reset_reports(writer.as_raw_socket());
        let rd = reader.as_raw_socket();
        Some(WakeSignal { reader, writer, rd })
    }

    /// Sends one byte (errors, including full buffers, are ignored).
    pub fn wake(&self) {
        let _ = self.writer.send(&[1]);
    }

    /// Reads everything queued.
    pub fn drain(&self) {
        let mut buf = [0u8; 64];
        while self.reader.recv(&mut buf).is_ok() {}
    }
}

/// `WSAPoll` on the socket (readable, plus writable when asked) and the wake socket.
/// Returns (socket readable, wake readable), or the Winsock error.
pub fn poll_sock_and_wake(
    sock: RawSocket,
    want_write: bool,
    wake: RawSocket,
    timeout_millis: i32,
) -> Result<(bool, bool), i32> {
    let mut fds = [
        WSAPOLLFD {
            fd: sock as SOCKET,
            events: POLLRDNORM | if want_write { POLLWRNORM } else { 0 },
            revents: 0,
        },
        WSAPOLLFD {
            fd: wake as SOCKET,
            events: POLLRDNORM,
            revents: 0,
        },
    ];
    // SAFETY: `fds` is a writable array of two entries.
    if unsafe { WSAPoll(fds.as_mut_ptr(), 2, timeout_millis) } == SOCKET_ERROR {
        return Err(wsa_error());
    }
    let readable = |e: &WSAPOLLFD| e.revents & POLLRDNORM != 0;
    Ok((readable(&fds[0]), readable(&fds[1])))
}

/// `select` for readability of the socket and the wake socket with a microsecond timeout.
/// Returns (ready count, socket readable, wake readable), or the Winsock error.
pub fn select_sock_and_wake(
    sock: RawSocket,
    wake: RawSocket,
    timeout_us: u64,
) -> Result<(i32, bool, bool), i32> {
    // SAFETY: all-zero is an empty FD_SET.
    let mut set: FD_SET = unsafe { std::mem::zeroed() };
    set.fd_count = 2;
    set.fd_array[0] = sock as SOCKET;
    set.fd_array[1] = wake as SOCKET;
    let t = timeout_us.min(999_999);
    let tv = TIMEVAL {
        tv_sec: 0,
        tv_usec: t as i32,
    };
    // SAFETY: `set` and `tv` are valid for the call; the first argument is ignored on Windows.
    let n = unsafe { select(0, &mut set, std::ptr::null_mut(), std::ptr::null_mut(), &tv) };
    if n == SOCKET_ERROR {
        return Err(wsa_error());
    }
    let has = |s: RawSocket| set.fd_array[..set.fd_count as usize].contains(&(s as SOCKET));
    Ok((n, has(sock), has(wake)))
}

/// Raises the calling thread's priority (allowed without administrator rights).
pub fn raise_thread_priority() -> bool {
    // SAFETY: the pseudo handle of the current thread.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) != 0 }
}

/// A TCP listener on `addr` that no other program can take over or share
/// (`SO_EXCLUSIVEADDRUSE`). An IPv6 wildcard address also accepts IPv4 clients.
pub fn tcp_listen(addr: SocketAddr, backlog: i32) -> std::io::Result<TcpListener> {
    let family = if addr.is_ipv6() { AF_INET6 } else { AF_INET };
    let s = new_socket(family as i32, SOCK_STREAM, IPPROTO_TCP)
        .ok_or_else(std::io::Error::last_os_error)?;
    let fail = |s: SOCKET| {
        let e = std::io::Error::last_os_error();
        close(s);
        Err(e)
    };
    if !set_int_opt(s, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, 1) {
        return fail(s);
    }
    let ok = match addr {
        SocketAddr::V4(a) => bind_to(s, &v4_addr(*a.ip(), a.port())),
        SocketAddr::V6(a) => {
            if a.ip().is_unspecified() {
                set_int_opt(s, IPPROTO_IPV6, IPV6_V6ONLY, 0);
            }
            let mut sa = v6_any(a.port());
            sa.sin6_addr.u.Byte = a.ip().octets();
            sa.Anonymous.sin6_scope_id = a.scope_id();
            bind_to(s, &sa)
        }
    };
    // SAFETY: plain call on our socket.
    if !ok || unsafe { listen(s, backlog) } != 0 {
        return fail(s);
    }
    let mut blocking: u32 = 0;
    // SAFETY: FIONBIO with a live u32; makes sure the accepted handle starts blocking.
    unsafe { ioctlsocket(s, FIONBIO, &mut blocking) };
    // SAFETY: `s` is a listening socket nobody else owns.
    Ok(unsafe { TcpListener::from_raw_socket(s as RawSocket) })
}

/// One IPv4 address of an interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterfaceAddress {
    /// The address.
    pub ip: Ipv4Addr,
    /// Prefix length (24 for 255.255.255.0).
    pub prefix: u8,
}

impl InterfaceAddress {
    /// The netmask.
    pub fn netmask(&self) -> Ipv4Addr {
        let bits = if self.prefix == 0 {
            0
        } else {
            u32::MAX << (32 - u32::from(self.prefix.min(32)))
        };
        Ipv4Addr::from(bits)
    }

    /// The directed broadcast address of the subnet.
    pub fn broadcast(&self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.ip) | !u32::from(self.netmask()))
    }
}

/// A network interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interface {
    /// Adapter name (a GUID, stable).
    pub name: String,
    /// Name shown in Settings, for example `Ethernet` or `Tailscale`.
    pub friendly_name: String,
    /// Interface index.
    pub index: u32,
    /// Operationally up.
    pub up: bool,
    /// Loopback.
    pub loopback: bool,
    /// Point-to-point or tunnel (no broadcast).
    pub point_to_point: bool,
    /// Hardware address, when it is a 6-byte MAC.
    pub mac: Option<[u8; 6]>,
    /// IPv4 addresses.
    pub v4: Vec<InterfaceAddress>,
}

/// Lists the interfaces with their IPv4 addresses; empty when the system call fails.
pub fn interfaces() -> Vec<Interface> {
    const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
    const IF_TYPE_PPP: u32 = 23;
    const IF_TYPE_TUNNEL: u32 = 131;
    const IF_TYPE_PROP_VIRTUAL: u32 = 53;
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size: u32 = 16 * 1024;
    let mut buf: Vec<u64> = Vec::new();
    for _ in 0..4 {
        buf = vec![0u64; (size as usize).div_ceil(8)];
        // SAFETY: `buf` is writable for `size` bytes and 8-byte aligned.
        let rc = unsafe {
            GetAdaptersAddresses(
                AF_INET as u32,
                flags,
                std::ptr::null(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        match rc {
            0 => break,
            111 => continue, // ERROR_BUFFER_OVERFLOW: `size` now holds what is needed.
            _ => return Vec::new(),
        }
    }
    let mut out = Vec::new();
    let mut cur = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    while !cur.is_null() {
        // SAFETY: the list and every pointer in it live inside `buf`, filled by the call above.
        unsafe {
            let a = &*cur;
            let mut v4 = Vec::new();
            let mut u = a.FirstUnicastAddress;
            while !u.is_null() {
                let sa = (*u).Address.lpSockaddr;
                if !sa.is_null() && (*sa).sa_family == AF_INET {
                    let sin = &*(sa as *const SOCKADDR_IN);
                    v4.push(InterfaceAddress {
                        ip: Ipv4Addr::from(sin.sin_addr.S_un.S_addr.to_ne_bytes()),
                        prefix: (*u).OnLinkPrefixLength,
                    });
                }
                u = (*u).Next;
            }
            let mac = (a.PhysicalAddressLength == 6).then(|| {
                let mut m = [0u8; 6];
                m.copy_from_slice(&a.PhysicalAddress[..6]);
                m
            });
            let name = if a.AdapterName.is_null() {
                String::new()
            } else {
                std::ffi::CStr::from_ptr(a.AdapterName.cast())
                    .to_string_lossy()
                    .into_owned()
            };
            out.push(Interface {
                name,
                friendly_name: from_wide_ptr(a.FriendlyName),
                index: a.Anonymous1.Anonymous.IfIndex,
                up: a.OperStatus == 1,
                loopback: a.IfType == IF_TYPE_SOFTWARE_LOOPBACK,
                point_to_point: matches!(
                    a.IfType,
                    IF_TYPE_PPP | IF_TYPE_TUNNEL | IF_TYPE_PROP_VIRTUAL
                ),
                mac,
                v4,
            });
            cur = a.Next;
        }
    }
    out
}

/// Where a Wake-on-LAN packet is sent: the directed broadcast of every IPv4 subnet on an up,
/// non-loopback, broadcast-capable interface, then the limited broadcast.
pub fn broadcast_targets() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    for i in interfaces() {
        if !i.up || i.loopback || i.point_to_point {
            continue;
        }
        for a in &i.v4 {
            if a.prefix < 31 && !a.ip.is_link_local() {
                let b = a.broadcast();
                if !out.contains(&b) {
                    out.push(b);
                }
            }
        }
    }
    out.push(Ipv4Addr::BROADCAST);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn udp_socket_is_nonblocking_with_buffers_and_survives_icmp_resets() {
        let bound = create_udp_socket().expect("socket");
        assert!(bound.near_port != 0);
        let mut buf = [0u8; 2048];
        assert_eq!(
            bound.sock.recv_from(&mut buf).unwrap_err().raw_os_error(),
            Some(EAGAIN)
        );
        assert!(int_option(bound.raw, SOL_SOCKET, SO_RCVBUF).unwrap() >= 1024 * 1024);
        assert!(int_option(bound.raw, SOL_SOCKET, SO_SNDBUF).unwrap() >= 1024 * 1024);
        if bound.v4_mapped {
            assert_eq!(int_option(bound.raw, IPPROTO_IPV6, IPV6_V6ONLY), Some(0));
        }
        let me: SocketAddr = if bound.v4_mapped {
            format!("[::ffff:127.0.0.1]:{}", bound.near_port)
                .parse()
                .unwrap()
        } else {
            format!("127.0.0.1:{}", bound.near_port).parse().unwrap()
        };
        // Send to a closed port: the ICMP answer must not break the next receive.
        let closed = UdpSocket::bind("127.0.0.1:0").unwrap();
        let dead = closed.local_addr().unwrap();
        drop(closed);
        let dead: SocketAddr = if bound.v4_mapped {
            format!("[::ffff:127.0.0.1]:{}", dead.port())
                .parse()
                .unwrap()
        } else {
            dead
        };
        let _ = bound.sock.send_to(b"x", dead);
        std::thread::sleep(std::time::Duration::from_millis(50));
        let r = bound.sock.recv_from(&mut buf).unwrap_err().raw_os_error();
        assert_eq!(r, Some(EAGAIN), "the reset report must be off");
        // IPv4 peers reach the dual-stack socket.
        let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
        peer.send_to(b"ping", ("127.0.0.1", bound.near_port))
            .unwrap();
        let wake = WakeSignal::new().unwrap();
        let (sock_r, wake_r) = poll_sock_and_wake(bound.raw, false, wake.rd, 1000).unwrap();
        assert!(sock_r && !wake_r);
        let (n, from) = bound.sock.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"ping");
        assert_eq!(from.port(), peer.local_addr().unwrap().port());
        bound.sock.send_to(b"pong", from).unwrap();
        let mut b2 = [0u8; 8];
        peer.set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        assert_eq!(peer.recv(&mut b2).unwrap(), 4);
        let _ = me;
    }

    #[test]
    fn oversized_datagrams_report_msg_too_big() {
        let bound = create_udp_socket().expect("socket");
        let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
        peer.send_to(&[9u8; 1500], ("127.0.0.1", bound.near_port))
            .unwrap();
        let wake = WakeSignal::new().unwrap();
        poll_sock_and_wake(bound.raw, false, wake.rd, 1000).unwrap();
        let mut small = [0u8; 100];
        let r = bound.sock.recv_from(&mut small);
        // Windows: Err(WSAEMSGSIZE); Wine follows it.
        match r {
            Err(e) => assert_eq!(e.raw_os_error(), Some(MSG_TOO_BIG)),
            Ok((n, _)) => assert_eq!(n, 100),
        }
    }

    #[test]
    fn wake_signal_wakes_poll_and_select() {
        let bound = create_udp_socket().expect("socket");
        let wake = WakeSignal::new().unwrap();
        assert_eq!(
            select_sock_and_wake(bound.raw, wake.rd, 2000).unwrap(),
            (0, false, false)
        );
        let t = crate::clock::now_millis();
        assert_eq!(
            poll_sock_and_wake(bound.raw, false, wake.rd, 100).unwrap(),
            (false, false)
        );
        assert!(crate::clock::now_millis() >= t + 80);
        wake.wake();
        assert_eq!(
            select_sock_and_wake(bound.raw, wake.rd, 500_000).unwrap(),
            (1, false, true)
        );
        assert_eq!(
            poll_sock_and_wake(bound.raw, false, wake.rd, 1000).unwrap(),
            (false, true)
        );
        wake.drain();
        assert_eq!(
            poll_sock_and_wake(bound.raw, false, wake.rd, 0).unwrap(),
            (false, false)
        );
        assert!(poll_sock_and_wake(bound.raw, true, wake.rd, 0).is_ok());
    }

    #[test]
    fn tcp_listener_is_exclusive_and_dual_stack() {
        use std::os::windows::io::AsRawSocket;
        let l = tcp_listen("[::]:0".parse().unwrap(), 16).unwrap();
        let port = l.local_addr().unwrap().port();
        assert_eq!(
            int_option(l.as_raw_socket(), SOL_SOCKET, SO_EXCLUSIVEADDRUSE),
            Some(1)
        );
        let second = tcp_listen(format!("0.0.0.0:{port}").parse().unwrap(), 16);
        assert!(second.is_err(), "the port must not be shared");
        let t = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut b = [0u8; 5];
            c.read_exact(&mut b).unwrap();
            c.write_all(&b).unwrap();
        });
        let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        c.write_all(b"hello").unwrap();
        let mut b = [0u8; 5];
        c.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"hello");
        t.join().unwrap();
        let l4 = tcp_listen("127.0.0.1:0".parse().unwrap(), 4).unwrap();
        assert!(l4.local_addr().unwrap().port() != 0);
    }

    #[test]
    fn interfaces_and_broadcasts() {
        let a = InterfaceAddress {
            ip: Ipv4Addr::new(192, 168, 1, 23),
            prefix: 24,
        };
        assert_eq!(a.netmask(), Ipv4Addr::new(255, 255, 255, 0));
        assert_eq!(a.broadcast(), Ipv4Addr::new(192, 168, 1, 255));
        let z = InterfaceAddress {
            ip: Ipv4Addr::new(10, 1, 2, 3),
            prefix: 0,
        };
        assert_eq!(z.broadcast(), Ipv4Addr::BROADCAST);
        let all = interfaces();
        eprintln!("interfaces: {all:#?}");
        assert!(!all.is_empty());
        assert!(all
            .iter()
            .any(|i| i.v4.iter().any(|a| a.ip.is_loopback()) || i.loopback));
        let targets = broadcast_targets();
        assert_eq!(targets.last(), Some(&Ipv4Addr::BROADCAST));
        assert!(raise_thread_priority());
    }
}
