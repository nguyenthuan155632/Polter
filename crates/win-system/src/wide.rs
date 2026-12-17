//! UTF-16 string helpers for the wide Windows calls.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

/// `text` as UTF-16 with a terminating NUL.
pub fn to_wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// UTF-16 up to the first NUL (or the end), lossily decoded.
pub fn from_wide(units: &[u16]) -> String {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// Reads a NUL-terminated UTF-16 string.
///
/// # Safety
///
/// `ptr` must be null or point to a NUL-terminated UTF-16 string.
pub(crate) unsafe fn from_wide_ptr(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    // SAFETY: the string is NUL-terminated per the contract, so every read up to the NUL is valid.
    while unsafe { *ptr.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` units were just read from `ptr`.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(ptr, len) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let w = to_wide("Tiếng Việt 😀");
        assert_eq!(*w.last().unwrap(), 0);
        assert_eq!(from_wide(&w), "Tiếng Việt 😀");
        // SAFETY: `w` is NUL-terminated.
        assert_eq!(unsafe { from_wide_ptr(w.as_ptr()) }, "Tiếng Việt 😀");
    }
}
