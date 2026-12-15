//! Host ICE and STUN Binding messages (RFC 5389 / RFC 8489), RFC 7983 + RFC 5761 packet
//! demultiplexing and the STUN FINGERPRINT CRC32.
//!
//! Sans-IO: every function takes bytes and socket addresses and writes bytes into a caller
//! buffer. Nothing here touches a socket or a clock.
#![deny(unsafe_op_in_unsafe_fn)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::fmt;
use std::net::SocketAddr;

use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use sha2::Sha256;

/// STUN magic cookie (RFC 5389 §6).
pub const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
/// Value XORed into the CRC32 of the FINGERPRINT attribute (RFC 5389 §15.5).
pub const STUN_FINGERPRINT_XOR: u32 = 0x5354_554E;

/// Message type of a Binding Request.
pub const STUN_METHOD_BINDING_REQUEST: u16 = 0x0001;
/// Message type of a Binding Success Response.
pub const STUN_METHOD_BINDING_RESPONSE: u16 = 0x0101;
/// Message type of a Binding Error Response.
pub const STUN_METHOD_BINDING_ERROR_RESPONSE: u16 = 0x0111;

/// USERNAME attribute type.
pub const STUN_ATTR_USERNAME: u16 = 0x0006;
/// MESSAGE-INTEGRITY (HMAC-SHA1) attribute type.
pub const STUN_ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
/// ERROR-CODE attribute type.
pub const STUN_ATTR_ERROR_CODE: u16 = 0x0009;
/// MESSAGE-INTEGRITY-SHA256 attribute type.
pub const STUN_ATTR_MESSAGE_INTEGRITY_SHA256: u16 = 0x001C;
/// XOR-MAPPED-ADDRESS attribute type.
pub const STUN_ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
/// PRIORITY attribute type.
pub const STUN_ATTR_PRIORITY: u16 = 0x0024;
/// USE-CANDIDATE attribute type.
pub const STUN_ATTR_USE_CANDIDATE: u16 = 0x0025;
/// FINGERPRINT attribute type.
pub const STUN_ATTR_FINGERPRINT: u16 = 0x8028;
/// ICE-CONTROLLED attribute type.
pub const STUN_ATTR_ICE_CONTROLLED: u16 = 0x8029;

/// PRIORITY value sent in every outgoing Binding Request.
pub const STUN_REQUEST_PRIORITY: u32 = 0x6E00_01FF;

/// Size of the scratch buffer used for integrity checks: MESSAGE-INTEGRITY attributes that
/// start past this offset are rejected.
pub const STUN_MI_SCRATCH_LEN: usize = 1500;

/// Size of the USERNAME scratch buffer: `a:b` must be shorter than this.
pub const STUN_USERNAME_CAP: usize = 520;

/// Length in bytes of a STUN transaction ID.
pub const STUN_TX_ID_LEN: usize = 12;

/// Kind of a datagram received on the ICE socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PktKind {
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

/// A Binding Request sent by us, kept so its response can be authenticated.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StunTx {
    /// Transaction ID; all zero marks an unused slot.
    pub id: [u8; STUN_TX_ID_LEN],
    /// Address the request was sent to; `None` never matches.
    pub dest: Option<SocketAddr>,
    /// Send time in microseconds (kept for the caller, unused here).
    pub sent_us: u64,
}

/// Error of a STUN operation; `code()` gives its negative numeric code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StunError {
    /// Malformed message, missing credentials, bad ERROR-CODE or output buffer too small (-1).
    Invalid,
    /// USERNAME does not match `local_ufrag:remote_ufrag` (-2).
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
        let s = match self {
            StunError::Invalid => "invalid STUN message or arguments",
            StunError::Username => "STUN USERNAME mismatch",
            StunError::Integrity => "STUN message integrity check failed",
            StunError::Fingerprint => "STUN fingerprint check failed",
            StunError::Unauthenticated => "STUN response matches no transaction",
        };
        f.write_str(s)
    }
}

impl std::error::Error for StunError {}

/// What `stun_handle_packet` found in an accepted packet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StunOutcome {
    /// Bytes of Binding Success Response written to `resp_buf` (0 when none).
    pub resp_len: usize,
    /// The packet was an authenticated Binding Request.
    pub is_binding_request: bool,
    /// The Binding Request carried USE-CANDIDATE before its integrity attribute.
    pub use_candidate: bool,
    /// The packet was an authenticated Binding Success Response.
    pub is_binding_response: bool,
    /// Index in `expected_txs` of the transaction a response answered.
    pub matched_tx_idx: Option<usize>,
    /// ERROR-CODE (300..=699) of an authenticated Binding Error Response, else 0.
    pub error_code: u16,
}

fn rd_be16(p: &[u8]) -> u16 {
    u16::from_be_bytes([p[0], p[1]])
}

fn rd_be32(p: &[u8]) -> u32 {
    u32::from_be_bytes([p[0], p[1], p[2], p[3]])
}

fn wr_be16(p: &mut [u8], v: u16) {
    p[..2].copy_from_slice(&v.to_be_bytes());
}

fn wr_be32(p: &mut [u8], v: u32) {
    p[..4].copy_from_slice(&v.to_be_bytes());
}

fn wr_be64(p: &mut [u8], v: u64) {
    p[..8].copy_from_slice(&v.to_be_bytes());
}

/// Bytes of `s` up to its first NUL; credentials end there.
fn until_nul(s: &str) -> &[u8] {
    let b = s.as_bytes();
    match b.iter().position(|&c| c == 0) {
        Some(i) => &b[..i],
        None => b,
    }
}

/// CRC-32 (IEEE 802.3, reflected, polynomial 0xEDB88320) of `data`.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Classifies a datagram as STUN, DTLS, RTP or RTCP (RFC 7983, RFC 5761 §4).
pub fn demux_packet(buf: &[u8]) -> PktKind {
    if buf.len() < 2 {
        return PktKind::Unknown;
    }
    let b0 = buf[0];
    if b0 <= 3 {
        return PktKind::Stun;
    }
    if (20..=63).contains(&b0) {
        return PktKind::Dtls;
    }
    if (128..=191).contains(&b0) {
        // RTCP packet types 192..223; the marker bit is not masked.
        if (192..=223).contains(&buf[1]) {
            return PktKind::Rtcp;
        }
        return PktKind::Rtp;
    }
    PktKind::Unknown
}

fn hmac_sha1_parts(key: &[u8], parts: &[&[u8]]) -> Option<[u8; 20]> {
    let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(key).ok()?;
    for p in parts {
        mac.update(p);
    }
    Some(mac.finalize().into_bytes().into())
}

fn hmac_sha256_parts(key: &[u8], parts: &[&[u8]]) -> Option<[u8; 32]> {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).ok()?;
    for p in parts {
        mac.update(p);
    }
    Some(mac.finalize().into_bytes().into())
}

/// HMAC-SHA1 of `data` under `key`.
pub fn hmac_sha1(key: &[u8], data: &[u8]) -> Result<[u8; 20], StunError> {
    hmac_sha1_parts(key, &[data]).ok_or(StunError::Invalid)
}

/// HMAC-SHA256 of `data` under `key`.
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> Result<[u8; 32], StunError> {
    hmac_sha256_parts(key, &[data]).ok_or(StunError::Invalid)
}

fn ct_memeq(a: &[u8], b: &[u8], n: usize) -> bool {
    let mut diff: u8 = 0;
    for i in 0..n {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// Splits an address into its port and, for IPv4 or `::ffff:a.b.c.d`, its IPv4 octets.
fn port_and_v4(a: &SocketAddr) -> (u16, Option<[u8; 4]>) {
    match a {
        SocketAddr::V4(sa) => (sa.port(), Some(sa.ip().octets())),
        SocketAddr::V6(sa6) => (sa6.port(), sa6.ip().to_ipv4_mapped().map(|v4| v4.octets())),
    }
}

/// True when two addresses are the same endpoint; IPv4 equals its `::ffff:` mapped IPv6 form,
/// native IPv6 also compares the scope ID.
pub fn sockaddr_eq(a: &SocketAddr, b: &SocketAddr) -> bool {
    let (a_port, a_v4) = port_and_v4(a);
    let (b_port, b_v4) = port_and_v4(b);
    if a_port != b_port {
        return false;
    }
    match (a_v4, b_v4) {
        (Some(x), Some(y)) => x == y,
        (None, None) => match (a, b) {
            (SocketAddr::V6(sa6), SocketAddr::V6(sb6)) => {
                sa6.ip() == sb6.ip() && sa6.scope_id() == sb6.scope_id()
            }
            _ => false,
        },
        _ => false,
    }
}

fn verify_stun_mi(pkt: &[u8], offset: usize, val_off: usize, pwd: &[u8]) -> bool {
    if pwd.is_empty() || !(20..=STUN_MI_SCRATCH_LEN).contains(&offset) {
        return false;
    }
    let len = ((offset - 20 + 24) as u16).to_be_bytes();
    match hmac_sha1_parts(pwd, &[&pkt[..2], &len, &pkt[4..offset]]) {
        Some(expected) => ct_memeq(&expected, &pkt[val_off..], 20),
        None => false,
    }
}

fn verify_stun_mi_sha256(pkt: &[u8], offset: usize, val_off: usize, pwd: &[u8]) -> bool {
    if pwd.is_empty() || !(20..=STUN_MI_SCRATCH_LEN).contains(&offset) {
        return false;
    }
    let len = ((offset - 20 + 36) as u16).to_be_bytes();
    match hmac_sha256_parts(pwd, &[&pkt[..2], &len, &pkt[4..offset]]) {
        Some(expected) => ct_memeq(&expected, &pkt[val_off..], 32),
        None => false,
    }
}

fn verify_stun_fingerprint(pkt: &[u8], offset: usize, val_off: usize) -> bool {
    let expected_fp = crc32(&pkt[..offset]) ^ STUN_FINGERPRINT_XOR;
    rd_be32(&pkt[val_off..]) == expected_fp
}

fn is_zero_tx_id(id: &[u8; STUN_TX_ID_LEN]) -> bool {
    id.iter().fold(0u8, |acc, &b| acc | b) == 0
}

/// Writes a Binding Success Response (XOR-MAPPED-ADDRESS, MESSAGE-INTEGRITY or
/// MESSAGE-INTEGRITY-SHA256 keyed by `local_pwd`, FINGERPRINT) into `out_buf`; returns its length.
pub fn stun_build_binding_response(
    tx_id: &[u8; STUN_TX_ID_LEN],
    mapped_addr: &SocketAddr,
    local_pwd: &str,
    use_sha256: bool,
    out_buf: &mut [u8],
) -> Result<usize, StunError> {
    let local_pwd = until_nul(local_pwd);
    if local_pwd.is_empty() {
        return Err(StunError::Invalid);
    }

    let mut is_v6 = false;
    let host_port = mapped_addr.port();
    let mut host_ip4: u32 = 0;
    let mut ip6 = [0u8; 16];

    match mapped_addr {
        SocketAddr::V4(sin) => host_ip4 = u32::from_be_bytes(sin.ip().octets()),
        SocketAddr::V6(sin6) => match sin6.ip().to_ipv4_mapped() {
            Some(v4) => host_ip4 = u32::from_be_bytes(v4.octets()),
            None => {
                is_v6 = true;
                ip6 = sin6.ip().octets();
            }
        },
    }

    let xma_attr_len = if is_v6 { 24 } else { 12 };
    let mi_attr_len = if use_sha256 { 36 } else { 24 };
    let needed = 20 + xma_attr_len + mi_attr_len + 8;
    if out_buf.len() < needed {
        return Err(StunError::Invalid);
    }

    // 20 B header, 12 B (IPv4) or 24 B (IPv6) XOR-MAPPED-ADDRESS,
    // 24 B MESSAGE-INTEGRITY or 36 B MESSAGE-INTEGRITY-SHA256, 8 B FINGERPRINT.
    let out = &mut out_buf[..needed];
    out.fill(0);
    wr_be16(&mut out[0..], STUN_METHOD_BINDING_RESPONSE);
    wr_be32(&mut out[4..], STUN_MAGIC_COOKIE);
    out[8..20].copy_from_slice(tx_id);

    let mut pos = 20;
    wr_be16(&mut out[pos..], STUN_ATTR_XOR_MAPPED_ADDRESS);
    let xport = host_port ^ (STUN_MAGIC_COOKIE >> 16) as u16;
    if !is_v6 {
        wr_be16(&mut out[pos + 2..], 8);
        out[pos + 4] = 0x00;
        out[pos + 5] = 0x01; // IPv4
        wr_be16(&mut out[pos + 6..], xport);
        wr_be32(&mut out[pos + 8..], host_ip4 ^ STUN_MAGIC_COOKIE);
        pos += 12;
    } else {
        wr_be16(&mut out[pos + 2..], 20);
        out[pos + 4] = 0x00;
        out[pos + 5] = 0x02; // IPv6
        wr_be16(&mut out[pos + 6..], xport);
        let mut xor_mask = [0u8; 16];
        wr_be32(&mut xor_mask, STUN_MAGIC_COOKIE);
        xor_mask[4..].copy_from_slice(tx_id);
        for i in 0..16 {
            out[pos + 8 + i] = ip6[i] ^ xor_mask[i];
        }
        pos += 24;
    }

    if use_sha256 {
        wr_be16(&mut out[2..], (pos - 20 + 36) as u16);
        let mi256 = hmac_sha256(local_pwd, &out[..pos])?;
        wr_be16(&mut out[pos..], STUN_ATTR_MESSAGE_INTEGRITY_SHA256);
        wr_be16(&mut out[pos + 2..], 32);
        out[pos + 4..pos + 36].copy_from_slice(&mi256);
        pos += 36;
    } else {
        wr_be16(&mut out[2..], (pos - 20 + 24) as u16);
        let mi = hmac_sha1(local_pwd, &out[..pos])?;
        wr_be16(&mut out[pos..], STUN_ATTR_MESSAGE_INTEGRITY);
        wr_be16(&mut out[pos + 2..], 20);
        out[pos + 4..pos + 24].copy_from_slice(&mi);
        pos += 24;
    }

    wr_be16(&mut out[2..], (pos - 20 + 8) as u16);
    let fp = crc32(&out[..pos]) ^ STUN_FINGERPRINT_XOR;
    wr_be16(&mut out[pos..], STUN_ATTR_FINGERPRINT);
    wr_be16(&mut out[pos + 2..], 4);
    wr_be32(&mut out[pos + 4..], fp);
    pos += 8;

    Ok(pos)
}

/// Authenticates a Binding Response or Error Response against `expected_txs` and `remote_pwd`.
fn handle_response(
    pkt: &[u8],
    msg_type: u16,
    end: usize,
    from: Option<&SocketAddr>,
    remote_pwd: &[u8],
    expected_txs: &[StunTx],
) -> Result<StunOutcome, StunError> {
    let from = match from {
        Some(f) if !remote_pwd.is_empty() && !expected_txs.is_empty() => f,
        _ => return Err(StunError::Unauthenticated),
    };
    let matched_idx = expected_txs
        .iter()
        .position(|tx| {
            !is_zero_tx_id(&tx.id)
                && ct_memeq(&pkt[8..20], &tx.id, STUN_TX_ID_LEN)
                && tx.dest.as_ref().is_some_and(|d| sockaddr_eq(from, d))
        })
        .ok_or(StunError::Unauthenticated)?;

    let mut saw_mi = false;
    let mut mi_valid = false;
    let mut saw_mi256 = false;
    let mut mi256_valid = false;
    let mut saw_fp = false;
    let mut error_code: u16 = 0;
    let mut offset = 20;
    while offset + 4 <= end {
        let attr_type = rd_be16(&pkt[offset..]);
        let attr_len = rd_be16(&pkt[offset + 2..]);
        let val_off = offset + 4;
        if usize::from(attr_len) > end - val_off {
            return Err(StunError::Invalid);
        }
        if saw_fp {
            return Err(StunError::Fingerprint);
        }
        if attr_type == STUN_ATTR_MESSAGE_INTEGRITY {
            if saw_mi || saw_mi256 || attr_len != 20 {
                return Err(StunError::Integrity);
            }
            saw_mi = true;
            mi_valid = verify_stun_mi(pkt, offset, val_off, remote_pwd);
            if !mi_valid {
                return Err(StunError::Integrity);
            }
        } else if attr_type == STUN_ATTR_MESSAGE_INTEGRITY_SHA256 {
            if saw_mi256 || attr_len != 32 {
                return Err(StunError::Integrity);
            }
            saw_mi256 = true;
            mi256_valid = verify_stun_mi_sha256(pkt, offset, val_off, remote_pwd);
            if !mi256_valid {
                return Err(StunError::Integrity);
            }
        } else if attr_type == STUN_ATTR_FINGERPRINT {
            if (!saw_mi && !saw_mi256)
                || attr_len != 4
                || !verify_stun_fingerprint(pkt, offset, val_off)
            {
                return Err(StunError::Fingerprint);
            }
            saw_fp = true;
        } else if msg_type == STUN_METHOD_BINDING_ERROR_RESPONSE
            && !saw_mi
            && !saw_mi256
            && attr_type == STUN_ATTR_ERROR_CODE
        {
            if attr_len < 4 {
                return Err(StunError::Invalid);
            }
            let err_class = pkt[val_off + 2] & 0x07;
            let err_num = pkt[val_off + 3];
            if !(3..=6).contains(&err_class) || err_num > 99 {
                return Err(StunError::Invalid);
            }
            error_code = u16::from(err_class) * 100 + u16::from(err_num);
        }
        let padded = (usize::from(attr_len) + 3) & !3;
        if padded > end - val_off {
            return Err(StunError::Invalid);
        }
        offset = val_off + padded;
    }

    if !((saw_mi && mi_valid) || (saw_mi256 && mi256_valid)) {
        return Err(StunError::Integrity);
    }
    let mut outcome = StunOutcome::default();
    if msg_type == STUN_METHOD_BINDING_ERROR_RESPONSE {
        if error_code == 0 {
            return Err(StunError::Invalid);
        }
        outcome.error_code = error_code;
    } else {
        outcome.is_binding_response = true;
    }
    outcome.matched_tx_idx = Some(matched_idx);
    Ok(outcome)
}

/// Handles one STUN packet: authenticates a Binding Request (USERNAME
/// `local_ufrag:remote_ufrag`, integrity keyed by `local_pwd`) and writes the Binding Success
/// Response to `from` into `resp_buf`, or authenticates a Binding (Error) Response against
/// `expected_txs` and `remote_pwd`. Other message types are accepted and ignored.
/// An empty `resp_buf` or a missing `from` means no response is built for a request.
#[allow(clippy::too_many_arguments)]
pub fn stun_handle_packet(
    pkt: &[u8],
    from: Option<&SocketAddr>,
    local_ufrag: &str,
    local_pwd: &str,
    remote_ufrag: &str,
    remote_pwd: &str,
    expected_txs: &[StunTx],
    resp_buf: &mut [u8],
) -> Result<StunOutcome, StunError> {
    if pkt.len() < 20 {
        return Err(StunError::Invalid);
    }
    if rd_be32(&pkt[4..]) != STUN_MAGIC_COOKIE {
        return Err(StunError::Invalid);
    }

    let msg_type = rd_be16(pkt);
    let msg_len = rd_be16(&pkt[2..]);
    if usize::from(msg_len) + 20 > pkt.len() || (msg_len & 3) != 0 {
        return Err(StunError::Invalid);
    }

    let end = 20 + usize::from(msg_len);

    if msg_type == STUN_METHOD_BINDING_RESPONSE || msg_type == STUN_METHOD_BINDING_ERROR_RESPONSE {
        return handle_response(
            pkt,
            msg_type,
            end,
            from,
            until_nul(remote_pwd),
            expected_txs,
        );
    }

    if msg_type != STUN_METHOD_BINDING_REQUEST {
        return Ok(StunOutcome::default());
    }

    let local_ufrag = until_nul(local_ufrag);
    let local_pwd_b = until_nul(local_pwd);
    let remote_ufrag = until_nul(remote_ufrag);
    if local_ufrag.is_empty() || local_pwd_b.is_empty() || remote_ufrag.is_empty() {
        return Err(StunError::Invalid);
    }

    let ulen = local_ufrag.len();
    let rulen = remote_ufrag.len();
    if ulen + 1 + rulen >= STUN_USERNAME_CAP {
        return Err(StunError::Invalid);
    }
    let mut expected_uname = Vec::with_capacity(ulen + 1 + rulen);
    expected_uname.extend_from_slice(local_ufrag);
    expected_uname.push(b':');
    expected_uname.extend_from_slice(remote_ufrag);
    let expected_uname_len = expected_uname.len();

    // Require the full USERNAME and a valid MESSAGE-INTEGRITY and/or MESSAGE-INTEGRITY-SHA256;
    // USERNAME and USE-CANDIDATE after integrity are ignored.
    let mut use_candidate = false;
    let mut saw_username = false;
    let mut saw_mi = false;
    let mut mi_valid = false;
    let mut saw_mi256 = false;
    let mut mi256_valid = false;
    let mut saw_fp = false;
    let mut offset = 20;

    while offset + 4 <= end {
        let attr_type = rd_be16(&pkt[offset..]);
        let attr_len = rd_be16(&pkt[offset + 2..]);
        let val_off = offset + 4;
        if usize::from(attr_len) > end - val_off {
            return Err(StunError::Invalid);
        }
        if saw_fp {
            return Err(StunError::Fingerprint);
        }
        if attr_type == STUN_ATTR_MESSAGE_INTEGRITY {
            if saw_mi || saw_mi256 || attr_len != 20 {
                return Err(StunError::Integrity);
            }
            saw_mi = true;
            mi_valid = verify_stun_mi(pkt, offset, val_off, local_pwd_b);
            if !mi_valid {
                return Err(StunError::Integrity);
            }
        } else if attr_type == STUN_ATTR_MESSAGE_INTEGRITY_SHA256 {
            if saw_mi256 || attr_len != 32 {
                return Err(StunError::Integrity);
            }
            saw_mi256 = true;
            mi256_valid = verify_stun_mi_sha256(pkt, offset, val_off, local_pwd_b);
            if !mi256_valid {
                return Err(StunError::Integrity);
            }
        } else if attr_type == STUN_ATTR_FINGERPRINT {
            if (!saw_mi && !saw_mi256)
                || attr_len != 4
                || !verify_stun_fingerprint(pkt, offset, val_off)
            {
                return Err(StunError::Fingerprint);
            }
            saw_fp = true;
        } else if !saw_mi && !saw_mi256 {
            if attr_type == STUN_ATTR_USE_CANDIDATE {
                use_candidate = true;
            } else if attr_type == STUN_ATTR_USERNAME {
                if usize::from(attr_len) != expected_uname_len
                    || !ct_memeq(&pkt[val_off..], &expected_uname, expected_uname_len)
                {
                    return Err(StunError::Username);
                }
                saw_username = true;
            }
        }
        let padded = (usize::from(attr_len) + 3) & !3;
        if padded > end - val_off {
            return Err(StunError::Invalid);
        }
        offset = val_off + padded;
    }

    if !saw_username || !((saw_mi && mi_valid) || (saw_mi256 && mi256_valid)) {
        return Err(StunError::Integrity);
    }

    let mut outcome = StunOutcome {
        is_binding_request: true,
        use_candidate,
        ..StunOutcome::default()
    };

    let from = match from {
        Some(f) if !resp_buf.is_empty() => f,
        _ => return Ok(outcome),
    };

    let mut tx_id = [0u8; STUN_TX_ID_LEN];
    tx_id.copy_from_slice(&pkt[8..20]);
    outcome.resp_len =
        stun_build_binding_response(&tx_id, from, local_pwd, saw_mi256, resp_buf).unwrap_or(0);
    Ok(outcome)
}

/// Writes a Binding Request (USERNAME `remote_ufrag:local_ufrag`, PRIORITY, ICE-CONTROLLED
/// with `tie_breaker`, MESSAGE-INTEGRITY keyed by `remote_pwd`, FINGERPRINT) into `out_buf`;
/// returns its length.
pub fn stun_build_binding_request(
    remote_ufrag: &str,
    local_ufrag: &str,
    remote_pwd: &str,
    tie_breaker: u64,
    tx_id: &[u8; STUN_TX_ID_LEN],
    out_buf: &mut [u8],
) -> Result<usize, StunError> {
    let remote_ufrag = until_nul(remote_ufrag);
    let local_ufrag = until_nul(local_ufrag);
    let remote_pwd = until_nul(remote_pwd);

    let rlen = remote_ufrag.len();
    let llen = local_ufrag.len();
    if rlen + 1 + llen >= STUN_USERNAME_CAP {
        return Err(StunError::Invalid);
    }
    let uname_len = rlen + 1 + llen;
    let uname_padded = (uname_len + 3) & !3;

    // Header(20) + USERNAME(4+padded) + PRIORITY(8) + ICE-CONTROLLED(12) + MI(24) + FP(8)
    let mi_off = 20 + 4 + uname_padded + 8 + 12;
    let fp_off = mi_off + 24;
    let total = fp_off + 8;
    if total > out_buf.len() {
        return Err(StunError::Invalid);
    }

    let out = &mut out_buf[..total];
    out.fill(0);
    wr_be16(&mut out[0..], STUN_METHOD_BINDING_REQUEST);
    wr_be16(&mut out[2..], (mi_off - 20 + 24) as u16);
    wr_be32(&mut out[4..], STUN_MAGIC_COOKIE);
    out[8..20].copy_from_slice(tx_id);

    let mut pos = 20;
    wr_be16(&mut out[pos..], STUN_ATTR_USERNAME);
    wr_be16(&mut out[pos + 2..], uname_len as u16);
    out[pos + 4..pos + 4 + rlen].copy_from_slice(remote_ufrag);
    out[pos + 4 + rlen] = b':';
    out[pos + 5 + rlen..pos + 4 + uname_len].copy_from_slice(local_ufrag);
    pos += 4 + uname_padded;

    wr_be16(&mut out[pos..], STUN_ATTR_PRIORITY);
    wr_be16(&mut out[pos + 2..], 4);
    wr_be32(&mut out[pos + 4..], STUN_REQUEST_PRIORITY);
    pos += 8;

    wr_be16(&mut out[pos..], STUN_ATTR_ICE_CONTROLLED);
    wr_be16(&mut out[pos + 2..], 8);
    wr_be64(&mut out[pos + 4..], tie_breaker);
    pos += 12;

    let mi = hmac_sha1(remote_pwd, &out[..pos])?;
    wr_be16(&mut out[pos..], STUN_ATTR_MESSAGE_INTEGRITY);
    wr_be16(&mut out[pos + 2..], 20);
    out[pos + 4..pos + 24].copy_from_slice(&mi);
    pos += 24;

    wr_be16(&mut out[2..], (total - 20) as u16);
    let fp = crc32(&out[..pos]) ^ STUN_FINGERPRINT_XOR;
    wr_be16(&mut out[pos..], STUN_ATTR_FINGERPRINT);
    wr_be16(&mut out[pos + 2..], 4);
    wr_be32(&mut out[pos + 4..], fp);

    Ok(total)
}
