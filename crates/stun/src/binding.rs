//! ICE connectivity checks: answering the viewer's Binding Requests, authenticating the
//! responses to ours, and writing both message kinds.

use std::net::SocketAddr;

use crate::auth::{bytes_match, fingerprint, Integrity};
use crate::codec::{be32, Attributes, Header, MessageWriter};
use crate::{
    attr, method, same_endpoint, Inbound, PendingCheck, StunError, TxnId, CHECK_PRIORITY,
    HEADER_LEN, MAGIC_COOKIE, USERNAME_LIMIT,
};

/// Bytes of `text` up to its first NUL; credentials end there.
fn until_nul(text: &str) -> &[u8] {
    let bytes = text.as_bytes();
    let end = bytes.iter().position(|&c| c == 0).unwrap_or(bytes.len());
    &bytes[..end]
}

/// Integrity attributes found (and verified) in a message.
#[derive(Default, Clone, Copy)]
struct Seals {
    sha1: bool,
    sha256: bool,
}

impl Seals {
    fn any(self) -> bool {
        self.sha1 || self.sha256
    }
}

/// Walks every attribute of `message`, verifying integrity attributes against `key` and the
/// fingerprint against the bytes before it. Attributes that precede the first integrity
/// attribute are handed to `unprotected`; later ones are ignored. Nothing may follow
/// FINGERPRINT, and FINGERPRINT may not come before integrity.
fn audit(
    message: &[u8],
    end: usize,
    key: &[u8],
    mut unprotected: impl FnMut(u16, &[u8]) -> Result<(), StunError>,
) -> Result<Seals, StunError> {
    let mut seals = Seals::default();
    let mut closed = false;
    for item in Attributes::new(message, end) {
        let found = item?;
        if closed {
            return Err(StunError::Fingerprint);
        }
        match found.kind {
            attr::MESSAGE_INTEGRITY => {
                let flavour = Integrity::Sha1;
                if seals.any()
                    || found.value.len() != flavour.tag_len()
                    || !flavour.verifies(message, found.at, key)
                {
                    return Err(StunError::Integrity);
                }
                seals.sha1 = true;
            }
            attr::MESSAGE_INTEGRITY_SHA256 => {
                let flavour = Integrity::Sha256;
                if seals.sha256
                    || found.value.len() != flavour.tag_len()
                    || !flavour.verifies(message, found.at, key)
                {
                    return Err(StunError::Integrity);
                }
                seals.sha256 = true;
            }
            attr::FINGERPRINT => {
                if !seals.any()
                    || found.value.len() != 4
                    || be32(found.value) != fingerprint(&message[..found.at])
                {
                    return Err(StunError::Fingerprint);
                }
                closed = true;
            }
            other if !seals.any() => unprotected(other, found.value)?,
            _ => {}
        }
    }
    Ok(seals)
}

/// Reads the class and number of an ERROR-CODE value as one 300..=699 code.
fn failure_code(value: &[u8]) -> Result<u16, StunError> {
    let (class, number) = match value {
        [_, _, class, number, ..] => (class & 0x07, *number),
        _ => return Err(StunError::Invalid),
    };
    if !(3..=6).contains(&class) || number > 99 {
        return Err(StunError::Invalid);
    }
    Ok(u16::from(class) * 100 + u16::from(number))
}

/// Authenticates a Binding Success or Error Response against `outstanding` and `far_secret`.
fn accept_response(
    message: &[u8],
    header: &Header,
    from: Option<&SocketAddr>,
    far_secret: &[u8],
    outstanding: &[PendingCheck],
) -> Result<Inbound, StunError> {
    let from = match from {
        Some(addr) if !far_secret.is_empty() && !outstanding.is_empty() => addr,
        _ => return Err(StunError::Unauthenticated),
    };
    let check = outstanding
        .iter()
        .position(|pending| pending.answers(&header.txn, from))
        .ok_or(StunError::Unauthenticated)?;

    let failed = header.method == method::FAILURE;
    let mut code = 0;
    let seals = audit(message, header.end, far_secret, |kind, value| {
        if failed && kind == attr::ERROR_CODE {
            code = failure_code(value)?;
        }
        Ok(())
    })?;
    if !seals.any() {
        return Err(StunError::Integrity);
    }
    match (failed, code) {
        (false, _) => Ok(Inbound::Success { check }),
        (true, 0) => Err(StunError::Invalid),
        (true, code) => Ok(Inbound::Failure { check, code }),
    }
}

/// Authenticates a Binding Request and, when `reply` has room and the sender is known, writes
/// the Binding Success Response.
fn accept_request(
    message: &[u8],
    header: &Header,
    from: Option<&SocketAddr>,
    near_user: &[u8],
    near_secret: &str,
    far_user: &[u8],
    reply: &mut [u8],
) -> Result<Inbound, StunError> {
    let key = until_nul(near_secret);
    if near_user.is_empty() || key.is_empty() || far_user.is_empty() {
        return Err(StunError::Invalid);
    }
    if near_user.len() + 1 + far_user.len() >= USERNAME_LIMIT {
        return Err(StunError::Invalid);
    }
    let username = [near_user, b":", far_user].concat();

    // The full USERNAME and a valid integrity attribute are required; USERNAME and
    // USE-CANDIDATE that come after integrity are ignored.
    let mut nominated = false;
    let mut named = false;
    let seals = audit(message, header.end, key, |kind, value| {
        match kind {
            attr::USE_CANDIDATE => nominated = true,
            attr::USERNAME => {
                if !bytes_match(value, &username) {
                    return Err(StunError::Username);
                }
                named = true;
            }
            _ => {}
        }
        Ok(())
    })?;
    if !named || !seals.any() {
        return Err(StunError::Integrity);
    }

    let reply_len = match from {
        Some(addr) if !reply.is_empty() => {
            write_binding_success(&header.txn, addr, near_secret, seals.sha256, reply).unwrap_or(0)
        }
        _ => 0,
    };
    Ok(Inbound::Request {
        nominated,
        reply_len,
    })
}

/// Handles one STUN message: authenticates a Binding Request (USERNAME
/// `near_user:far_user`, integrity keyed by `near_secret`) and writes the Binding Success
/// Response for `from` into `reply`, or authenticates a Binding (Error) Response against
/// `outstanding` and `far_secret`. Other message types are accepted and ignored.
/// An empty `reply` or a missing `from` means no response is built for a request.
#[allow(clippy::too_many_arguments)]
pub fn process_message(
    message: &[u8],
    from: Option<&SocketAddr>,
    near_user: &str,
    near_secret: &str,
    far_user: &str,
    far_secret: &str,
    outstanding: &[PendingCheck],
    reply: &mut [u8],
) -> Result<Inbound, StunError> {
    let header = Header::parse(message)?;
    match header.method {
        method::SUCCESS | method::FAILURE => {
            accept_response(message, &header, from, until_nul(far_secret), outstanding)
        }
        method::REQUEST => accept_request(
            message,
            &header,
            from,
            until_nul(near_user),
            near_secret,
            until_nul(far_user),
            reply,
        ),
        _ => Ok(Inbound::Ignored),
    }
}

/// XOR-MAPPED-ADDRESS value for `reflexive`: family, port and address, each masked with the
/// cookie (and, for IPv6, the transaction ID). IPv4-mapped IPv6 is reported as IPv4.
fn masked_address(reflexive: &SocketAddr, txn: &TxnId) -> ([u8; 20], usize) {
    let mut value = [0u8; 20];
    let port = reflexive.port() ^ (MAGIC_COOKIE >> 16) as u16;
    value[2..4].copy_from_slice(&port.to_be_bytes());
    let ip = match reflexive {
        SocketAddr::V4(addr) => Ok(*addr.ip()),
        SocketAddr::V6(addr) => addr.ip().to_ipv4_mapped().ok_or(addr.ip().octets()),
    };
    match ip {
        Ok(v4) => {
            value[1] = 0x01;
            let masked = u32::from_be_bytes(v4.octets()) ^ MAGIC_COOKIE;
            value[4..8].copy_from_slice(&masked.to_be_bytes());
            (value, 8)
        }
        Err(v6) => {
            value[1] = 0x02;
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            mask[4..].copy_from_slice(txn);
            for ((out, octet), m) in value[4..].iter_mut().zip(v6).zip(mask) {
                *out = octet ^ m;
            }
            (value, 20)
        }
    }
}

/// Writes a Binding Success Response (XOR-MAPPED-ADDRESS, MESSAGE-INTEGRITY or
/// MESSAGE-INTEGRITY-SHA256 keyed by `near_secret`, FINGERPRINT) into `out`; returns its
/// length.
pub fn write_binding_success(
    txn: &TxnId,
    reflexive: &SocketAddr,
    near_secret: &str,
    sha256: bool,
    out: &mut [u8],
) -> Result<usize, StunError> {
    let key = until_nul(near_secret);
    if key.is_empty() {
        return Err(StunError::Invalid);
    }
    let flavour = if sha256 {
        Integrity::Sha256
    } else {
        Integrity::Sha1
    };
    let (address, address_len) = masked_address(reflexive, txn);

    let total = HEADER_LEN + 4 + address_len + flavour.attribute_len() + 8;
    let out = out.get_mut(..total).ok_or(StunError::Invalid)?;
    let mut writer = MessageWriter::begin(out, method::SUCCESS, txn);
    writer
        .attribute(attr::XOR_MAPPED_ADDRESS, address_len)
        .copy_from_slice(&address[..address_len]);
    writer.seal(flavour, key)?;
    Ok(writer.finish())
}

/// Writes a Binding Request (USERNAME `far_user:near_user`, PRIORITY, ICE-CONTROLLED with
/// `tie_break`, MESSAGE-INTEGRITY keyed by `far_secret`, FINGERPRINT) into `out`; returns its
/// length.
pub fn write_binding_request(
    far_user: &str,
    near_user: &str,
    far_secret: &str,
    tie_break: u64,
    txn: &TxnId,
    out: &mut [u8],
) -> Result<usize, StunError> {
    let far_user = until_nul(far_user);
    let near_user = until_nul(near_user);
    let name_len = far_user.len() + 1 + near_user.len();
    if name_len >= USERNAME_LIMIT {
        return Err(StunError::Invalid);
    }

    let flavour = Integrity::Sha1;
    // Header, USERNAME (padded), PRIORITY, ICE-CONTROLLED, MESSAGE-INTEGRITY, FINGERPRINT.
    let total = HEADER_LEN + 4 + ((name_len + 3) & !3) + 8 + 12 + flavour.attribute_len() + 8;
    let out = out.get_mut(..total).ok_or(StunError::Invalid)?;
    let mut writer = MessageWriter::begin(out, method::REQUEST, txn);

    let name = writer.attribute(attr::USERNAME, name_len);
    name[..far_user.len()].copy_from_slice(far_user);
    name[far_user.len()] = b':';
    name[far_user.len() + 1..].copy_from_slice(near_user);

    writer
        .attribute(attr::PRIORITY, 4)
        .copy_from_slice(&CHECK_PRIORITY.to_be_bytes());
    writer
        .attribute(attr::ICE_CONTROLLED, 8)
        .copy_from_slice(&tie_break.to_be_bytes());
    writer.seal(flavour, until_nul(far_secret))?;
    Ok(writer.finish())
}

impl PendingCheck {
    /// True when a response carrying `txn` from `from` answers this check. Unused slots
    /// (all-zero ID) and checks without a destination never match.
    fn answers(&self, txn: &TxnId, from: &SocketAddr) -> bool {
        self.txn.iter().any(|&b| b != 0)
            && bytes_match(txn, &self.txn)
            && self
                .target
                .as_ref()
                .is_some_and(|to| same_endpoint(from, to))
    }
}
