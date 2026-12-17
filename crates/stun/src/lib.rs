//! Host ICE and STUN Binding messages (RFC 5389 / RFC 8489), RFC 7983 + RFC 5761 packet
//! demultiplexing and the STUN FINGERPRINT CRC32.
//!
//! Sans-IO: every function takes bytes and socket addresses and writes bytes into a caller
//! buffer. Nothing here touches a socket or a clock.
#![deny(unsafe_op_in_unsafe_fn)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod auth;
mod binding;
mod codec;

use std::fmt;
use std::net::SocketAddr;

pub use auth::{crc32, mac_sha1, mac_sha256};
pub use binding::{process_message, write_binding_request, write_binding_success};

/// STUN magic cookie (RFC 5389 §6).
pub const MAGIC_COOKIE: u32 = 0x2112_A442;
/// Value XORed into the CRC32 of the FINGERPRINT attribute (RFC 5389 §15.5).
pub const FINGERPRINT_MASK: u32 = 0x5354_554E;

/// Length of the fixed message header.
pub(crate) const HEADER_LEN: usize = 20;

/// Message types of the Binding method.
pub mod method {
    /// Binding Request.
    pub const REQUEST: u16 = 0x0001;
    /// Binding Success Response.
    pub const SUCCESS: u16 = 0x0101;
    /// Binding Error Response.
    pub const FAILURE: u16 = 0x0111;
}

/// Attribute types read or written by this crate.
pub mod attr {
    /// USERNAME.
    pub const USERNAME: u16 = 0x0006;
    /// MESSAGE-INTEGRITY (HMAC-SHA1).
    pub const MESSAGE_INTEGRITY: u16 = 0x0008;
    /// ERROR-CODE.
    pub const ERROR_CODE: u16 = 0x0009;
    /// MESSAGE-INTEGRITY-SHA256.
    pub const MESSAGE_INTEGRITY_SHA256: u16 = 0x001C;
    /// XOR-MAPPED-ADDRESS.
    pub const XOR_MAPPED_ADDRESS: u16 = 0x0020;
    /// PRIORITY.
    pub const PRIORITY: u16 = 0x0024;
    /// USE-CANDIDATE.
    pub const USE_CANDIDATE: u16 = 0x0025;
    /// FINGERPRINT.
    pub const FINGERPRINT: u16 = 0x8028;
    /// ICE-CONTROLLED.
    pub const ICE_CONTROLLED: u16 = 0x8029;
}

/// PRIORITY value sent in every outgoing Binding Request.
pub const CHECK_PRIORITY: u32 = 0x6E00_01FF;

/// Integrity attributes that start past this offset are rejected.
pub const INTEGRITY_REACH: usize = 1500;

/// Upper bound on a USERNAME: `a:b` must be shorter than this.
pub const USERNAME_LIMIT: usize = 520;

/// Length in bytes of a STUN transaction ID.
pub const TXN_LEN: usize = 12;

/// A STUN transaction ID.
pub type TxnId = [u8; TXN_LEN];

/// Kind of a datagram received on the ICE socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum DatagramKind {
    /// None of the other kinds.
    Unknown = 0,
    /// STUN (first byte 0..=3).
    Stun = 1,
    /// DTLS (first byte 20..=63).
    Dtls = 2,
    /// RTP (first byte 128..=191, second byte outside 192..=223).
    Rtp = 3,
    /// RTCP (first byte 128..=191, second byte 192..=223).
    Rtcp = 4,
}

impl DatagramKind {
    /// Classifies a datagram as STUN, DTLS, RTP or RTCP (RFC 7983, RFC 5761 §4).
    pub fn of(datagram: &[u8]) -> Self {
        match *datagram {
            [0..=3, _, ..] => DatagramKind::Stun,
            [20..=63, _, ..] => DatagramKind::Dtls,
            // RTCP packet types 192..=223; the marker bit is not masked.
            [128..=191, 192..=223, ..] => DatagramKind::Rtcp,
            [128..=191, _, ..] => DatagramKind::Rtp,
            _ => DatagramKind::Unknown,
        }
    }
}

/// A Binding Request sent by us, kept so its response can be authenticated.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PendingCheck {
    /// Transaction ID; all zero marks an unused slot.
    pub txn: TxnId,
    /// Address the request was sent to; `None` never matches.
    pub target: Option<SocketAddr>,
    /// Send time in microseconds (kept for the caller, unused here).
    pub sent_micros: u64,
}

/// Error of a STUN operation; `code()` gives its negative numeric code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StunError {
    /// Malformed message, missing credentials, bad ERROR-CODE or output buffer too small (-1).
    Invalid,
    /// USERNAME is not ours followed by the peer's fragment (-2).
    Username,
    /// MESSAGE-INTEGRITY(-SHA256) missing, duplicated, malformed or wrong (-3).
    Integrity,
    /// FINGERPRINT wrong, before integrity, or followed by another attribute (-4).
    Fingerprint,
    /// Response not matching any outstanding transaction from that address (-5).
    Unauthenticated,
}

impl StunError {
    /// Numeric code of this error.
    pub fn code(self) -> i32 {
        match self {
            StunError::Invalid => -1,
            StunError::Username => -2,
            StunError::Integrity => -3,
            StunError::Fingerprint => -4,
            StunError::Unauthenticated => -5,
        }
    }
}

impl fmt::Display for StunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            StunError::Invalid => "invalid STUN message or arguments",
            StunError::Username => "STUN USERNAME mismatch",
            StunError::Integrity => "STUN message integrity check failed",
            StunError::Fingerprint => "STUN fingerprint check failed",
            StunError::Unauthenticated => "STUN response matches no transaction",
        })
    }
}

impl std::error::Error for StunError {}

/// What `process_message` found in an accepted message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inbound {
    /// A message type this crate does not act on.
    Ignored,
    /// An authenticated Binding Request.
    Request {
        /// USE-CANDIDATE came before the integrity attribute.
        nominated: bool,
        /// Bytes of Binding Success Response written to the reply buffer (0 when none).
        reply_len: usize,
    },
    /// An authenticated Binding Success Response.
    Success {
        /// Index of the answered check in the outstanding list.
        check: usize,
    },
    /// An authenticated Binding Error Response.
    Failure {
        /// Index of the answered check in the outstanding list.
        check: usize,
        /// Its ERROR-CODE, 300..=699.
        code: u16,
    },
}

impl Inbound {
    /// True for an authenticated Binding Request.
    pub fn is_request(&self) -> bool {
        matches!(self, Inbound::Request { .. })
    }

    /// True for a Binding Request that carried USE-CANDIDATE before its integrity attribute.
    pub fn nominated(&self) -> bool {
        matches!(
            self,
            Inbound::Request {
                nominated: true,
                ..
            }
        )
    }

    /// Bytes of response written for a request, 0 otherwise.
    pub fn reply_len(&self) -> usize {
        match *self {
            Inbound::Request { reply_len, .. } => reply_len,
            _ => 0,
        }
    }

    /// True for an authenticated Binding Success Response.
    pub fn is_success(&self) -> bool {
        matches!(self, Inbound::Success { .. })
    }

    /// Index of the outstanding check a response answered.
    pub fn answered_check(&self) -> Option<usize> {
        match *self {
            Inbound::Success { check } | Inbound::Failure { check, .. } => Some(check),
            _ => None,
        }
    }

    /// ERROR-CODE of a Binding Error Response, 0 otherwise.
    pub fn failure_code(&self) -> u16 {
        match *self {
            Inbound::Failure { code, .. } => code,
            _ => 0,
        }
    }
}

/// Splits an address into its port and, for IPv4 or `::ffff:a.b.c.d`, its IPv4 octets.
fn port_and_v4(addr: &SocketAddr) -> (u16, Option<[u8; 4]>) {
    match addr {
        SocketAddr::V4(v4) => (v4.port(), Some(v4.ip().octets())),
        SocketAddr::V6(v6) => (v6.port(), v6.ip().to_ipv4_mapped().map(|ip| ip.octets())),
    }
}

/// True when two addresses are the same endpoint; IPv4 equals its `::ffff:` mapped IPv6 form,
/// native IPv6 also compares the scope ID.
pub fn same_endpoint(a: &SocketAddr, b: &SocketAddr) -> bool {
    match (port_and_v4(a), port_and_v4(b)) {
        ((pa, _), (pb, _)) if pa != pb => false,
        ((_, Some(x)), (_, Some(y))) => x == y,
        ((_, None), (_, None)) => match (a, b) {
            (SocketAddr::V6(x), SocketAddr::V6(y)) => {
                x.ip() == y.ip() && x.scope_id() == y.scope_id()
            }
            _ => false,
        },
        _ => false,
    }
}
