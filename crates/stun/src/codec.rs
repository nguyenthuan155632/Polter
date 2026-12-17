//! Byte-level STUN framing: the fixed header, an attribute reader and a message writer.

use crate::auth::{fingerprint, Integrity};
use crate::{attr, StunError, TxnId, HEADER_LEN, MAGIC_COOKIE};

pub(crate) fn be16(bytes: &[u8]) -> u16 {
    u16::from_be_bytes([bytes[0], bytes[1]])
}

pub(crate) fn be32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// The fixed 20-byte header of a well-formed message.
pub(crate) struct Header {
    /// Message type (method and class bits).
    pub(crate) method: u16,
    /// Offset one past the last attribute.
    pub(crate) end: usize,
    /// Transaction ID.
    pub(crate) txn: TxnId,
}

impl Header {
    /// Reads the header; the declared length must be a multiple of four and fit the datagram.
    pub(crate) fn parse(message: &[u8]) -> Result<Self, StunError> {
        if message.len() < HEADER_LEN || be32(&message[4..]) != MAGIC_COOKIE {
            return Err(StunError::Invalid);
        }
        let body = usize::from(be16(&message[2..]));
        if body + HEADER_LEN > message.len() || body % 4 != 0 {
            return Err(StunError::Invalid);
        }
        let mut txn = TxnId::default();
        txn.copy_from_slice(&message[8..HEADER_LEN]);
        Ok(Header {
            method: be16(message),
            end: HEADER_LEN + body,
            txn,
        })
    }
}

/// One attribute of a message.
pub(crate) struct Attribute<'a> {
    /// Attribute type.
    pub(crate) kind: u16,
    /// Offset of the attribute header in the message.
    pub(crate) at: usize,
    /// Value bytes, without padding.
    pub(crate) value: &'a [u8],
}

/// Walks the attributes between the header and `end`; yields `Invalid` once and stops when an
/// attribute overruns the message.
pub(crate) struct Attributes<'a> {
    message: &'a [u8],
    cursor: usize,
    end: usize,
}

impl<'a> Attributes<'a> {
    pub(crate) fn new(message: &'a [u8], end: usize) -> Self {
        Attributes {
            message,
            cursor: HEADER_LEN,
            end,
        }
    }
}

impl<'a> Iterator for Attributes<'a> {
    type Item = Result<Attribute<'a>, StunError>;

    fn next(&mut self) -> Option<Self::Item> {
        let at = self.cursor;
        if at + 4 > self.end {
            return None;
        }
        let kind = be16(&self.message[at..]);
        let len = usize::from(be16(&self.message[at + 2..]));
        let start = at + 4;
        // Attributes start on four-byte boundaries and the body length is a multiple of four,
        // so a value that fits always has room for its padding as well.
        let padded = (len + 3) & !3;
        if padded > self.end - start {
            self.cursor = self.end;
            return Some(Err(StunError::Invalid));
        }
        self.cursor = start + padded;
        Some(Ok(Attribute {
            kind,
            at,
            value: &self.message[start..start + len],
        }))
    }
}

/// Serializes a message front to back into a zeroed, exactly sized buffer.
pub(crate) struct MessageWriter<'a> {
    out: &'a mut [u8],
    cursor: usize,
}

impl<'a> MessageWriter<'a> {
    /// Starts a message of `method` filling all of `out`.
    pub(crate) fn begin(out: &'a mut [u8], method: u16, txn: &TxnId) -> Self {
        out.fill(0);
        out[..2].copy_from_slice(&method.to_be_bytes());
        out[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
        out[8..HEADER_LEN].copy_from_slice(txn);
        MessageWriter {
            out,
            cursor: HEADER_LEN,
        }
    }

    /// Appends an attribute header and returns its value area; the cursor moves past the
    /// padding.
    pub(crate) fn attribute(&mut self, kind: u16, len: usize) -> &mut [u8] {
        let at = self.cursor;
        self.out[at..at + 2].copy_from_slice(&kind.to_be_bytes());
        self.out[at + 2..at + 4].copy_from_slice(&(len as u16).to_be_bytes());
        self.cursor = at + 4 + ((len + 3) & !3);
        &mut self.out[at + 4..at + 4 + len]
    }

    /// Sets the header length field as if the message ended `trailer` bytes past the cursor.
    fn declare_length(&mut self, trailer: usize) {
        let body = (self.cursor - HEADER_LEN + trailer) as u16;
        self.out[2..4].copy_from_slice(&body.to_be_bytes());
    }

    /// Appends the integrity attribute of `flavour` keyed by `key`.
    pub(crate) fn seal(&mut self, flavour: Integrity, key: &[u8]) -> Result<(), StunError> {
        self.declare_length(flavour.attribute_len());
        let tag = flavour.seal(key, &self.out[..self.cursor])?;
        self.attribute(flavour.attribute(), flavour.tag_len())
            .copy_from_slice(tag.as_bytes());
        Ok(())
    }

    /// Appends FINGERPRINT and returns the message length.
    pub(crate) fn finish(mut self) -> usize {
        self.declare_length(8);
        let crc = fingerprint(&self.out[..self.cursor]);
        self.attribute(attr::FINGERPRINT, 4)
            .copy_from_slice(&crc.to_be_bytes());
        self.cursor
    }
}
