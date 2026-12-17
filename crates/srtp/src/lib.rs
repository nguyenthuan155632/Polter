//! RFC 3711 SRTP/SRTCP (AES_CM_128_HMAC_SHA1_80) and small crypto helpers, sans-IO.
#![deny(unsafe_op_in_unsafe_fn)]

pub mod crypto;
#[cfg(target_os = "linux")]
mod linux;
pub mod srtp;

pub use crate::crypto::{mac_sha1, mac_sha256, random_bytes, zeroize, CryptoError};
pub use crate::srtp::{
    srtp_global_init, Srtp, SrtpError, SrtpKeys, AUTH_TAG_LEN, REPLAY_SPAN, RTCP_INDEX_LEN,
    RTCP_TRAILER_LEN, SRTP_AES128_CM_HMAC_SHA1_80, TRACKED_SOURCES,
};
