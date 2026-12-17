//! Hashing, the TLS 1.2 PRF and the system random source.

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

#[cfg(target_os = "macos")]
extern "C" {
    fn arc4random_buf(buf: *mut core::ffi::c_void, nbytes: usize);
}

/// Fills `buf` with cryptographically secure random bytes from the system.
#[cfg(target_os = "macos")]
pub(crate) fn random_bytes(buf: &mut [u8]) {
    if buf.is_empty() {
        return;
    }
    // SAFETY: `buf` is a valid, writable region of exactly `buf.len()` bytes for the duration of
    // the call; arc4random_buf writes exactly that many bytes and cannot fail.
    unsafe { arc4random_buf(buf.as_mut_ptr().cast(), buf.len()) }
}

/// Fills `buf` with cryptographically secure random bytes from the system.
///
/// Keys and nonces from a failed source would be predictable, so when neither `getrandom` nor
/// `/dev/urandom` delivers, the process stops instead of going on with weak secrets.
#[cfg(target_os = "linux")]
pub(crate) fn random_bytes(buf: &mut [u8]) {
    if !crate::linux::fill_random(buf) {
        eprintln!("DTLS: the system random source failed; stopping.");
        std::process::abort();
    }
}

/// Fills `buf` with cryptographically secure random bytes from the system.
///
/// As on Linux, a failed `BCryptGenRandom` stops the process instead of going on with weak secrets.
#[cfg(target_os = "windows")]
pub(crate) fn random_bytes(buf: &mut [u8]) {
    if !polter_win_system::random::fill_random(buf) {
        eprintln!("DTLS: the system random source failed; stopping.");
        std::process::abort();
    }
}

/// SHA-256 of `data`.
pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// HMAC-SHA-256 of the concatenation of `parts`.
fn mac_sha256(key: &[u8], parts: &[&[u8]]) -> Option<[u8; 32]> {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).ok()?;
    for p in parts {
        mac.update(p);
    }
    let tag = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&tag);
    Some(out)
}

/// TLS 1.2 PRF with SHA-256 (RFC 5246 section 5): fills `out` from `secret`, `label` and `seed`.
pub(crate) fn prf(secret: &[u8], label: &[u8], seed: &[u8], out: &mut [u8]) -> Option<()> {
    let mut a = mac_sha256(secret, &[label, seed])?;
    let mut pos = 0usize;
    while pos < out.len() {
        let block = mac_sha256(secret, &[&a, label, seed])?;
        let n = (out.len() - pos).min(block.len());
        out[pos..pos + n].copy_from_slice(&block[..n]);
        pos += n;
        a = mac_sha256(secret, &[&a])?;
    }
    Some(())
}

/// Overwrites a secret buffer with zeros.
pub(crate) fn wipe(buf: &mut [u8]) {
    buf.fill(0);
    std::hint::black_box(buf);
}

/// Compares two byte strings in time independent of where they differ.
pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prf_sha256_known_answer() {
        // Widely published TLS 1.2 PRF-SHA256 test vector (IETF TLS WG mailing list).
        let secret = hex("9bbe436ba940f017b17652849a71db35");
        let seed = hex("a0ba9f936cda311827a6f796ffd5198c");
        let mut out = [0u8; 100];
        prf(&secret, b"test label", &seed, &mut out).unwrap();
        let expected = hex(
            "e3f229ba727be17b8d122620557cd453c2aab21d07c3d495329b52d4e61edb5a6b301791e90d35c9c9a46b4e14baf9af0fa022f7077def17abfd3797c0564bab4fbc91666e9def9b97fce34f796789baa48082d122ee42c5a72e5a5110fff70187347b66",
        );
        assert_eq!(out.to_vec(), expected);
    }

    #[test]
    fn random_bytes_fills() {
        let mut a = [0u8; 32];
        let mut b = [0u8; 32];
        random_bytes(&mut a);
        random_bytes(&mut b);
        assert_ne!(a, b);
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }
}
