//! RFC 3711 SRTP/SRTCP (AES_CM_128_HMAC_SHA1_80) and small crypto helpers, sans-IO.
#![deny(unsafe_op_in_unsafe_fn)]

pub mod crypto;
pub mod srtp;

pub use crate::crypto::{hmac_sha1, hmac_sha256, random_bytes, zeroize, CryptoError};
pub use crate::srtp::{
    srtp_global_init, Srtp, SrtpError, SrtpKeys, SRTCP_INDEX_LEN, SRTCP_TRAILER_LEN,
    SRTP_AES128_CM_HMAC_SHA1_80, SRTP_AUTH_TAG_LEN, SRTP_MAX_SSRCS, SRTP_REPLAY_WINDOW,
};
