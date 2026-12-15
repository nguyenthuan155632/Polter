//! C functions of Carbon, IOKit, Security, ServiceManagement and libc that the `objc2`
//! crates do not cover.

use std::ffi::{c_char, c_int, c_void};

use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CFType};
use polter_brand::APP_NAME;

/// `OSStatus`.
pub type OSStatus = i32;
/// `errSecSuccess`.
pub const ERR_SEC_SUCCESS: OSStatus = 0;

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn IsSecureEventInputEnabled() -> u8;
}

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOPMAssertionDeclareUserActivity(
        assertion_name: &CFString,
        user_type: u32,
        assertion_id: *mut u32,
    ) -> c_int;
    fn IOPMAssertionRelease(assertion_id: u32) -> c_int;
}

#[link(name = "Security", kind = "framework")]
extern "C" {
    pub fn SecCodeCopySelf(flags: u32, code: *mut *mut CFType) -> OSStatus;
    pub fn SecCodeCopyStaticCode(
        code: *const CFType,
        flags: u32,
        static_code: *mut *mut CFType,
    ) -> OSStatus;
    pub fn SecCodeCopyDesignatedRequirement(
        code: *const CFType,
        flags: u32,
        requirement: *mut *mut CFType,
    ) -> OSStatus;
    pub fn SecCodeCopyGuestWithAttributes(
        host: *const CFType,
        attributes: *const CFDictionary,
        flags: u32,
        guest: *mut *mut CFType,
    ) -> OSStatus;
    pub fn SecCodeCheckValidity(
        code: *const CFType,
        flags: u32,
        requirement: *const CFType,
    ) -> OSStatus;
    pub static kSecGuestAttributeAudit: Option<&'static CFString>;
}

#[link(name = "ServiceManagement", kind = "framework")]
extern "C" {
    static SMAppServiceErrorDomain: *const c_void;
}

extern "C" {
    fn clock_gettime_nsec_np(clock_id: u32) -> u64;
    pub fn getsockopt(
        socket: c_int,
        level: c_int,
        option_name: c_int,
        option_value: *mut c_void,
        option_len: *mut u32,
    ) -> c_int;
    pub fn setsockopt(
        socket: c_int,
        level: c_int,
        option_name: c_int,
        option_value: *const c_void,
        option_len: u32,
    ) -> c_int;
    pub fn socket(domain: c_int, ty: c_int, protocol: c_int) -> c_int;
    pub fn bind(socket: c_int, address: *const c_void, address_len: u32) -> c_int;
    pub fn listen(socket: c_int, backlog: c_int) -> c_int;
    pub fn accept(socket: c_int, address: *mut c_void, address_len: *mut u32) -> c_int;
    pub fn close(fd: c_int) -> c_int;
    pub fn signal(signum: c_int, handler: usize) -> usize;
    pub fn strncpy(dst: *mut c_char, src: *const c_char, n: usize) -> *mut c_char;
}

/// `AF_UNIX`.
pub const AF_UNIX: c_int = 1;
/// `SOCK_STREAM`.
pub const SOCK_STREAM: c_int = 1;
/// `SOL_SOCKET`.
pub const SOL_SOCKET: c_int = 0xFFFF;
/// `SO_NOSIGPIPE`.
pub const SO_NOSIGPIPE: c_int = 0x1022;
/// `SOL_LOCAL`.
pub const SOL_LOCAL: c_int = 0;
/// `LOCAL_PEERTOKEN`.
pub const LOCAL_PEERTOKEN: c_int = 0x006;
/// `SIGPIPE`.
pub const SIGPIPE: c_int = 13;
/// `SIG_IGN`.
pub const SIG_IGN: usize = 1;
/// `CLOCK_UPTIME_RAW`.
const CLOCK_UPTIME_RAW: u32 = 8;

/// `struct sockaddr_un`.
#[repr(C)]
pub struct SockaddrUn {
    /// `sun_len`.
    pub sun_len: u8,
    /// `sun_family`.
    pub sun_family: u8,
    /// `sun_path`.
    pub sun_path: [c_char; 104],
}

/// Whether some process has secure keyboard entry on (a password field or the Lock Screen).
pub fn is_secure_event_input_enabled() -> bool {
    // SAFETY: takes no arguments and only reads system state.
    unsafe { IsSecureEventInputEnabled() != 0 }
}

/// Seconds since boot, not counting sleep (`ProcessInfo.systemUptime`).
pub fn system_uptime() -> f64 {
    // SAFETY: CLOCK_UPTIME_RAW is a valid clock id; the call has no other inputs.
    let nanos = unsafe { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) };
    nanos as f64 / 1e9
}

/// Declares local user activity so a dark or sleeping display wakes at once.
pub fn wake_display() {
    let name = CFString::from_str(&format!("{APP_NAME} remote desktop session"));
    let mut id: u32 = 0;
    // SAFETY: `name` is a live CFString and `id` a valid out pointer; 0 is kIOPMUserActiveLocal.
    let result = unsafe { IOPMAssertionDeclareUserActivity(&name, 0, &mut id) };
    if result == 0 {
        // SAFETY: `id` is the assertion just created by the call above.
        unsafe { IOPMAssertionRelease(id) };
    }
}

/// Keeps the ServiceManagement framework linked so its Objective-C classes load.
pub fn service_management_linked() -> bool {
    // SAFETY: only the address of the framework's exported constant is taken, never read.
    !std::ptr::addr_of!(SMAppServiceErrorDomain).is_null()
}

/// Takes ownership of a +1 CoreFoundation reference returned through an out pointer.
///
/// # Safety
///
/// `ptr` must be null or a reference the caller owns (from a Copy or Create function).
pub unsafe fn adopt(ptr: *mut CFType) -> Option<CFRetained<CFType>> {
    let ptr = std::ptr::NonNull::new(ptr)?;
    // SAFETY: the caller owns this reference, per the function contract.
    Some(unsafe { CFRetained::from_raw(ptr) })
}
