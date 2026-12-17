//! Linux system random source.

use std::ffi::{c_uint, c_void};
use std::io::Read;

extern "C" {
    // glibc 2.25 and later.
    fn getrandom(buf: *mut c_void, buflen: usize, flags: c_uint) -> isize;
}

const EINTR: i32 = 4;

/// Fills `out` from the kernel's random pool: `getrandom` (blocks only until the pool is first
/// seeded at boot), else `/dev/urandom` when a sandbox filters the system call. False when both fail.
pub(crate) fn fill_random(out: &mut [u8]) -> bool {
    let mut filled = 0usize;
    while filled < out.len() {
        let rest = &mut out[filled..];
        // SAFETY: `rest` is a valid, writable buffer of exactly `rest.len()` bytes.
        let n = unsafe { getrandom(rest.as_mut_ptr().cast(), rest.len(), 0) };
        if n > 0 {
            filled += n as usize;
            continue;
        }
        if n < 0 && std::io::Error::last_os_error().raw_os_error() == Some(EINTR) {
            continue;
        }
        return std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(rest))
            .is_ok();
    }
    true
}
