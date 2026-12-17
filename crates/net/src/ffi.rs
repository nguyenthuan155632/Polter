//! Calls into the C library: interface addresses and file access checks.

use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};

/// `AF_INET`.
pub const AF_INET: u8 = 2;
/// Family of link-layer (MAC) addresses: `AF_LINK` on Darwin.
#[cfg(target_os = "macos")]
pub const AF_LINK: u8 = 18;
/// Family of link-layer (MAC) addresses: `AF_PACKET` on Linux.
#[cfg(target_os = "linux")]
pub const AF_LINK: u8 = 17;
/// `IFF_UP`.
pub const IFF_UP: u32 = 0x1;
/// `IFF_LOOPBACK`.
pub const IFF_LOOPBACK: u32 = 0x8;
/// `IFF_POINTOPOINT`.
pub const IFF_POINTOPOINT: u32 = 0x10;
/// `IFF_RUNNING`.
pub const IFF_RUNNING: u32 = 0x40;

#[repr(C)]
struct IfAddrs {
    ifa_next: *mut IfAddrs,
    ifa_name: *const c_char,
    ifa_flags: c_uint,
    ifa_addr: *const SockAddr,
    ifa_netmask: *const SockAddr,
    ifa_dstaddr: *const SockAddr,
    ifa_data: *mut c_void,
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct SockAddr {
    sa_len: u8,
    sa_family: u8,
    sa_data: [c_char; 14],
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct SockAddrIn {
    sin_len: u8,
    sin_family: u8,
    sin_port: u16,
    sin_addr: u32,
    sin_zero: [c_char; 8],
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct SockAddrDl {
    sdl_len: u8,
    sdl_family: u8,
    sdl_index: u16,
    sdl_type: u8,
    sdl_nlen: u8,
    sdl_alen: u8,
    sdl_slen: u8,
    sdl_data: [u8; 12],
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct SockAddr {
    sa_family: u16,
    sa_data: [c_char; 14],
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct SockAddrIn {
    sin_family: u16,
    sin_port: u16,
    sin_addr: u32,
    sin_zero: [c_char; 8],
}

/// `struct sockaddr_ll`.
#[cfg(target_os = "linux")]
#[repr(C)]
struct SockAddrLl {
    sll_family: u16,
    sll_protocol: u16,
    sll_ifindex: i32,
    sll_hatype: u16,
    sll_pkttype: u8,
    sll_halen: u8,
    sll_addr: [u8; 8],
}

extern "C" {
    fn getifaddrs(ifap: *mut *mut IfAddrs) -> c_int;
    fn freeifaddrs(ifa: *mut IfAddrs);
    fn access(path: *const c_char, mode: c_int) -> c_int;
}

const X_OK: c_int = 1;

/// A socket address from an interface entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IfSockAddr {
    /// IPv4 address in host byte order.
    Inet(u32),
    /// Link-layer address: `sdl_nlen`, `sdl_alen` and the fixed 12-byte `sdl_data` field.
    Link {
        /// Length of the interface name at the start of `data`.
        nlen: u8,
        /// Length of the address after the name.
        alen: u8,
        /// The `sdl_data` bytes of the C structure.
        data: [u8; 12],
    },
    /// Any other family.
    Other(u8),
}

/// One `getifaddrs` entry, copied out of C memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IfEntry {
    /// Interface name, e.g. `en0`.
    pub name: String,
    /// `IFF_*` flags.
    pub flags: u32,
    /// Interface address.
    pub addr: Option<IfSockAddr>,
    /// Netmask.
    pub netmask: Option<IfSockAddr>,
}

/// Copies one socket address.
///
/// # Safety
/// `sa` must be null or point to a socket address whose length covers its family's structure.
#[cfg(target_os = "macos")]
unsafe fn read_sockaddr(sa: *const SockAddr) -> Option<IfSockAddr> {
    if sa.is_null() {
        return None;
    }
    // SAFETY: `sa` is non-null and points to at least a `sockaddr` header per the contract.
    let family = unsafe { (*sa).sa_family };
    Some(match family {
        AF_INET => {
            // SAFETY: an AF_INET address from getifaddrs is a full `sockaddr_in`.
            let sin = unsafe { &*(sa as *const SockAddrIn) };
            IfSockAddr::Inet(u32::from_be(sin.sin_addr))
        }
        AF_LINK => {
            // SAFETY: an AF_LINK address from getifaddrs is at least a full `sockaddr_dl`.
            let sdl = unsafe { &*(sa as *const SockAddrDl) };
            IfSockAddr::Link {
                nlen: sdl.sdl_nlen,
                alen: sdl.sdl_alen,
                data: sdl.sdl_data,
            }
        }
        other => IfSockAddr::Other(other),
    })
}

/// Copies one socket address. A packet (link-layer) address becomes [`IfSockAddr::Link`] with
/// no name part (`nlen` 0) and the hardware address at the start of `data`.
///
/// # Safety
/// `sa` must be null or point to a socket address whose length covers its family's structure.
#[cfg(target_os = "linux")]
unsafe fn read_sockaddr(sa: *const SockAddr) -> Option<IfSockAddr> {
    if sa.is_null() {
        return None;
    }
    // SAFETY: `sa` is non-null and points to at least a `sockaddr` header per the contract.
    let family = unsafe { (*sa).sa_family };
    Some(match u8::try_from(family) {
        Ok(AF_INET) => {
            // SAFETY: an AF_INET address from getifaddrs is a full `sockaddr_in`.
            let sin = unsafe { &*(sa as *const SockAddrIn) };
            IfSockAddr::Inet(u32::from_be(sin.sin_addr))
        }
        Ok(AF_LINK) => {
            // SAFETY: an AF_PACKET address from getifaddrs is a full `sockaddr_ll`.
            let sll = unsafe { &*(sa as *const SockAddrLl) };
            let alen = sll.sll_halen.min(8);
            let mut data = [0u8; 12];
            data[..usize::from(alen)].copy_from_slice(&sll.sll_addr[..usize::from(alen)]);
            IfSockAddr::Link {
                nlen: 0,
                alen,
                data,
            }
        }
        Ok(other) => IfSockAddr::Other(other),
        Err(_) => IfSockAddr::Other(u8::MAX),
    })
}

/// Lists interface addresses; empty if `getifaddrs` fails.
pub fn interface_entries() -> Vec<IfEntry> {
    let mut head: *mut IfAddrs = std::ptr::null_mut();
    // SAFETY: `head` is a valid out-pointer; on success the list is freed below.
    if unsafe { getifaddrs(&mut head) } != 0 || head.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut cursor = head;
    while !cursor.is_null() {
        // SAFETY: `cursor` walks the list returned by getifaddrs, which stays valid until freeifaddrs.
        let entry = unsafe { &*cursor };
        let name = if entry.ifa_name.is_null() {
            String::new()
        } else {
            // SAFETY: `ifa_name` is a NUL-terminated C string owned by the list.
            unsafe { CStr::from_ptr(entry.ifa_name) }
                .to_string_lossy()
                .into_owned()
        };
        // SAFETY: address pointers are null or valid socket addresses owned by the list.
        let (addr, netmask) = unsafe {
            (
                read_sockaddr(entry.ifa_addr),
                read_sockaddr(entry.ifa_netmask),
            )
        };
        out.push(IfEntry {
            name,
            flags: entry.ifa_flags,
            addr,
            netmask,
        });
        cursor = entry.ifa_next;
    }
    // SAFETY: `head` came from a successful getifaddrs call and is freed once.
    unsafe { freeifaddrs(head) };
    #[cfg(target_os = "linux")]
    add_sysfs_link_addresses(&mut out);
    out
}

/// Adds the `/sys/class/net/<name>/address` MAC of IPv4 interfaces that came without a packet
/// address (a sandbox can hide those entries).
#[cfg(target_os = "linux")]
fn add_sysfs_link_addresses(entries: &mut Vec<IfEntry>) {
    let mut missing: Vec<String> = Vec::new();
    for e in entries.iter() {
        let has_link = entries
            .iter()
            .any(|o| o.name == e.name && matches!(o.addr, Some(IfSockAddr::Link { .. })));
        if matches!(e.addr, Some(IfSockAddr::Inet(_))) && !has_link && !missing.contains(&e.name) {
            missing.push(e.name.clone());
        }
    }
    for name in missing {
        if name.is_empty() || name.contains('/') || name.starts_with('.') {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(format!("/sys/class/net/{name}/address")) else {
            continue;
        };
        let Some(mac) = crate::wol::read_mac(text.trim()) else {
            continue;
        };
        let mut data = [0u8; 12];
        data[..6].copy_from_slice(&mac);
        entries.push(IfEntry {
            name,
            flags: 0,
            addr: Some(IfSockAddr::Link {
                nlen: 0,
                alen: 6,
                data,
            }),
            netmask: None,
        });
    }
}

/// True if `path` names a file the process may execute (`FileManager.isExecutableFile`).
pub fn can_execute(path: &str) -> bool {
    let Ok(c) = CString::new(path) else {
        return false;
    };
    // SAFETY: `c` is a valid NUL-terminated string for the duration of the call.
    unsafe { access(c.as_ptr(), X_OK) == 0 }
}
