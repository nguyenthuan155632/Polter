//! Small crypto helpers shared by the protocol crates: system random bytes, zeroization and
//! one-shot HMAC-SHA1 / HMAC-SHA256.

#[cfg(target_os = "macos")]
use core::ffi::c_void;
use core::sync::atomic::{compiler_fence, Ordering};

use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use sha2::Sha256;

/// Error of a crypto helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoError {
    /// The MAC could not be keyed.
    Hmac,
    /// The system random source failed.
    Random,
}

impl core::fmt::Display for CryptoError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            CryptoError::Hmac => f.write_str("HMAC computation failed"),
            CryptoError::Random => f.write_str("system random source failed"),
        }
    }
}

impl std::error::Error for CryptoError {}

#[cfg(target_os = "macos")]
extern "C" {
    // libSystem; never fails and never blocks.
    fn arc4random_buf(buf: *mut c_void, nbytes: usize);
}

/// Fills `out` with cryptographically secure random bytes from the system.
#[cfg(target_os = "macos")]
pub fn random_bytes(out: &mut [u8]) -> Result<(), CryptoError> {
    if out.is_empty() {
        return Ok(());
    }
    // SAFETY: `out` is a valid, writable buffer of exactly `out.len()` bytes.
    unsafe { arc4random_buf(out.as_mut_ptr().cast::<c_void>(), out.len()) };
    Ok(())
}

/// Fills `out` with cryptographically secure random bytes from the system.
#[cfg(target_os = "linux")]
pub fn random_bytes(out: &mut [u8]) -> Result<(), CryptoError> {
    if crate::linux::fill_random(out) {
        Ok(())
    } else {
        zeroize(out);
        Err(CryptoError::Random)
    }
}

/// Fills `out` with cryptographically secure random bytes from the system.
#[cfg(target_os = "windows")]
pub fn random_bytes(out: &mut [u8]) -> Result<(), CryptoError> {
    if polter_win_system::random::fill_random(out) {
        Ok(())
    } else {
        zeroize(out);
        Err(CryptoError::Random)
    }
}

/// Overwrites `buf` with zeros in a way the optimizer does not remove.
pub fn zeroize(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // SAFETY: `b` is a valid, aligned, exclusive reference to one byte.
        unsafe { core::ptr::write_volatile(b, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Computes HMAC-SHA1 of `data` under `key`.
pub fn mac_sha1(key: &[u8], data: &[u8]) -> Result<[u8; 20], CryptoError> {
    let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(key).map_err(|_| CryptoError::Hmac)?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().into())
}

/// Computes HMAC-SHA256 of `data` under `key`.
pub fn mac_sha256(key: &[u8], data: &[u8]) -> Result<[u8; 32], CryptoError> {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).map_err(|_| CryptoError::Hmac)?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().into())
}
