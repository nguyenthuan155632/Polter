//! Error type carrying a user-facing message and the HTTP status the routes answer with.

use std::fmt;

/// A transfer failure: message shown to the viewer plus the HTTP status code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferError {
    /// User-facing message.
    pub message: String,
    /// HTTP status the route answers with.
    pub status: u16,
}

impl TransferError {
    /// Builds an error with an explicit status.
    pub fn new(message: impl Into<String>, status: u16) -> Self {
        Self {
            message: message.into(),
            status,
        }
    }

    /// Builds a status-500 error from an OS error, worded like a Foundation POSIX error.
    pub fn from_io(err: &std::io::Error) -> Self {
        Self::new(posix_description(err), 500)
    }
}

impl fmt::Display for TransferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TransferError {}

/// Describes an OS error the way Foundation describes an `NSPOSIXErrorDomain` error.
pub(crate) fn posix_description(err: &std::io::Error) -> String {
    match err.raw_os_error() {
        Some(code) => format!(
            "The operation couldn\u{2019}t be completed. {}",
            strerror(code)
        ),
        None => format!("The operation couldn\u{2019}t be completed. {err}"),
    }
}

/// The system's message for an error code, without Rust's "(os error N)" suffix.
#[cfg(not(unix))]
fn strerror(code: i32) -> String {
    let text = std::io::Error::from_raw_os_error(code).to_string();
    match text.rfind(" (os error ") {
        Some(at) => text[..at].trim_end_matches(['.', ' ']).to_string(),
        None => text,
    }
}

#[cfg(unix)]
fn strerror(code: i32) -> String {
    let mut buf = [0 as libc::c_char; 256];
    // SAFETY: `buf` is a writable buffer of the given length; strerror_r NUL-terminates it.
    let rc = unsafe { libc::strerror_r(code, buf.as_mut_ptr(), buf.len()) };
    if rc != 0 {
        return format!("Unknown error: {code}");
    }
    // SAFETY: strerror_r succeeded, so `buf` holds a NUL-terminated C string.
    let cstr = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) };
    cstr.to_string_lossy().into_owned()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn posix_errors_read_like_foundation() {
        let err = std::io::Error::from_raw_os_error(libc::EACCES);
        assert_eq!(
            posix_description(&err),
            "The operation couldn\u{2019}t be completed. Permission denied"
        );
        let err = std::io::Error::from_raw_os_error(libc::EEXIST);
        assert_eq!(TransferError::from_io(&err).status, 500);
        assert_eq!(
            TransferError::from_io(&err).to_string(),
            "The operation couldn\u{2019}t be completed. File exists"
        );
    }
}
