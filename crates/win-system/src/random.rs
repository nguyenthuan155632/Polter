//! The system random source (`BCryptGenRandom` with the system-preferred generator).

use windows_sys::Win32::Security::Cryptography::{
    BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
};

/// Fills `out` with cryptographically secure random bytes; false when the system refused.
pub fn fill_random(out: &mut [u8]) -> bool {
    for chunk in out.chunks_mut(u32::MAX as usize) {
        // SAFETY: `chunk` is writable for its length; no algorithm handle is needed with the
        // system-preferred flag.
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                chunk.as_mut_ptr(),
                chunk.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status < 0 {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_and_differs() {
        let mut a = [0u8; 64];
        let mut b = [0u8; 64];
        assert!(fill_random(&mut a) && fill_random(&mut b));
        assert_ne!(a, b);
        assert_ne!(a, [0u8; 64]);
        assert!(fill_random(&mut []));
        let mut big = vec![0u8; 1 << 20];
        assert!(fill_random(&mut big));
        let zeros = big.iter().filter(|&&x| x == 0).count();
        assert!(zeros < 6000, "{zeros}");
    }
}
