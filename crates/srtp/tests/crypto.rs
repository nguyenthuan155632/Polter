//! Crypto helper tests: RFC 2202 / RFC 4231 HMAC vectors, random bytes, zeroize.

use polter_srtp::{hmac_sha1, hmac_sha256, random_bytes, zeroize};

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn hmac_sha1_rfc2202() {
    let out = hmac_sha1(&[0x0b; 20], b"Hi There").unwrap();
    assert_eq!(
        &out[..],
        &hex("b617318655057264e28bc0b6fb378c8ef146be00")[..]
    );
    let out = hmac_sha1(b"Jefe", b"what do ya want for nothing?").unwrap();
    assert_eq!(
        &out[..],
        &hex("effcdf6ae5eb2fa2d27416d5f184df9c259a7c79")[..]
    );
    let out = hmac_sha1(
        &[0xaa; 80],
        b"Test Using Larger Than Block-Size Key - Hash Key First",
    )
    .unwrap();
    assert_eq!(
        &out[..],
        &hex("aa4ae5e15272d00e95705637ce8a3b55ed402112")[..]
    );
    let out = hmac_sha1(b"", b"").unwrap();
    assert_eq!(
        &out[..],
        &hex("fbdb1d1b18aa6c08324b7d64b71fb76370690e1d")[..]
    );
}

#[test]
fn hmac_sha256_rfc4231() {
    let out = hmac_sha256(&[0x0b; 20], b"Hi There").unwrap();
    assert_eq!(
        &out[..],
        &hex("b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7")[..]
    );
    let out = hmac_sha256(b"Jefe", b"what do ya want for nothing?").unwrap();
    assert_eq!(
        &out[..],
        &hex("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843")[..]
    );
    let out = hmac_sha256(
        &[0xaa; 131],
        b"Test Using Larger Than Block-Size Key - Hash Key First",
    )
    .unwrap();
    assert_eq!(
        &out[..],
        &hex("60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54")[..]
    );
}

#[test]
fn random_bytes_fills_and_varies() {
    assert!(random_bytes(&mut []).is_ok());
    let mut a = [0u8; 32];
    let mut b = [0u8; 32];
    random_bytes(&mut a).unwrap();
    random_bytes(&mut b).unwrap();
    assert_ne!(a, [0u8; 32]);
    assert_ne!(a, b);
}

#[test]
fn zeroize_clears() {
    let mut buf = [0xA5u8; 17];
    zeroize(&mut buf);
    assert_eq!(buf, [0u8; 17]);
    zeroize(&mut []);
}
