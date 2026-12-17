//! Message authentication: the FINGERPRINT checksum and the two MESSAGE-INTEGRITY flavours.

use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use sha2::Sha256;

use crate::{attr, StunError, FINGERPRINT_MASK, HEADER_LEN, INTEGRITY_REACH};

/// CRC-32 (IEEE 802.3, reflected, polynomial 0xEDB88320) of `data`.
pub fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(0xFFFF_FFFF_u32, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |c, _| {
            (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg())
        })
    })
}

fn keyed<M: Mac + KeyInit, const N: usize>(key: &[u8], parts: &[&[u8]]) -> Option<[u8; N]> {
    let mut mac = <M as KeyInit>::new_from_slice(key).ok()?;
    for part in parts {
        mac.update(part);
    }
    <[u8; N]>::try_from(mac.finalize().into_bytes().as_slice()).ok()
}

/// HMAC-SHA1 of `data` under `key`.
pub fn mac_sha1(key: &[u8], data: &[u8]) -> Result<[u8; 20], StunError> {
    keyed::<Hmac<Sha1>, 20>(key, &[data]).ok_or(StunError::Invalid)
}

/// HMAC-SHA256 of `data` under `key`.
pub fn mac_sha256(key: &[u8], data: &[u8]) -> Result<[u8; 32], StunError> {
    keyed::<Hmac<Sha256>, 32>(key, &[data]).ok_or(StunError::Invalid)
}

/// Compares two equally long byte strings without an early exit.
pub(crate) fn bytes_match(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The FINGERPRINT value of a message whose fingerprint attribute starts at `covered.len()`.
pub(crate) fn fingerprint(covered: &[u8]) -> u32 {
    crc32(covered) ^ FINGERPRINT_MASK
}

/// Which keyed digest protects a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Integrity {
    /// MESSAGE-INTEGRITY, HMAC-SHA1.
    Sha1,
    /// MESSAGE-INTEGRITY-SHA256, HMAC-SHA256.
    Sha256,
}

/// A computed integrity tag; only the first `len` bytes are meaningful.
pub(crate) struct Tag {
    bytes: [u8; 32],
    len: usize,
}

impl Tag {
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl Integrity {
    /// Attribute type carrying this digest.
    pub(crate) const fn attribute(self) -> u16 {
        match self {
            Integrity::Sha1 => attr::MESSAGE_INTEGRITY,
            Integrity::Sha256 => attr::MESSAGE_INTEGRITY_SHA256,
        }
    }

    /// Digest length in bytes.
    pub(crate) const fn tag_len(self) -> usize {
        match self {
            Integrity::Sha1 => 20,
            Integrity::Sha256 => 32,
        }
    }

    /// Size of the whole attribute, header included.
    pub(crate) const fn attribute_len(self) -> usize {
        4 + self.tag_len()
    }

    fn digest(self, key: &[u8], parts: &[&[u8]]) -> Option<Tag> {
        let mut bytes = [0u8; 32];
        match self {
            Integrity::Sha1 => {
                bytes[..20].copy_from_slice(&keyed::<Hmac<Sha1>, 20>(key, parts)?);
            }
            Integrity::Sha256 => bytes = keyed::<Hmac<Sha256>, 32>(key, parts)?,
        }
        Some(Tag {
            bytes,
            len: self.tag_len(),
        })
    }

    /// Tag over `message`, whose length field already counts this attribute.
    pub(crate) fn seal(self, key: &[u8], message: &[u8]) -> Result<Tag, StunError> {
        self.digest(key, &[message]).ok_or(StunError::Invalid)
    }

    /// Checks the integrity attribute that starts at `at` in `message`. The digest is taken
    /// over the message up to `at`, with the length field counting up to the end of this
    /// attribute.
    pub(crate) fn verifies(self, message: &[u8], at: usize, key: &[u8]) -> bool {
        if key.is_empty() || !(HEADER_LEN..=INTEGRITY_REACH).contains(&at) {
            return false;
        }
        let counted = ((at - HEADER_LEN + self.attribute_len()) as u16).to_be_bytes();
        let carried = &message[at + 4..at + self.attribute_len()];
        self.digest(key, &[&message[..2], &counted, &message[4..at]])
            .is_some_and(|tag| bytes_match(tag.as_bytes(), carried))
    }
}
