//! Retransmission packets (RFC 4588) and padding-only packets on the retransmission stream.

use crate::stream::{be16, put_be16, put_be32, FIXED_HEADER_LEN};
use crate::RtpError;

/// Builds an RFC 4588 RTX packet from an unencrypted original RTP packet into `out`;
/// returns its length.
#[allow(clippy::too_many_arguments)]
pub fn write_repair_packet(
    source_packet: &[u8],
    source_preamble_len: usize,
    source_payload_len: usize,
    repair_payload_type: u8,
    repair_source_id: u32,
    repair_seqno: u16,
    transport_cc_at: u8,
    transport_seqno: u16,
    out: &mut [u8],
) -> Result<usize, RtpError> {
    let total = source_preamble_len
        .checked_add(2)
        .and_then(|v| v.checked_add(source_payload_len))
        .ok_or(RtpError::InvalidInput)?;
    if source_preamble_len < FIXED_HEADER_LEN || total > out.len() {
        return Err(RtpError::InvalidInput);
    }
    if source_packet.len() < source_preamble_len + source_payload_len {
        return Err(RtpError::InvalidInput);
    }
    let source_seqno = be16(&source_packet[2..]);
    out[..source_preamble_len].copy_from_slice(&source_packet[..source_preamble_len]);
    out[1] = (source_packet[1] & 0x80) | (repair_payload_type & 0x7F);
    put_be16(&mut out[2..], repair_seqno);
    put_be32(&mut out[8..], repair_source_id);
    let off = transport_cc_at as usize;
    if off >= FIXED_HEADER_LEN + 4 && off + 2 <= source_preamble_len {
        put_be16(&mut out[off..], transport_seqno);
    }
    put_be16(&mut out[source_preamble_len..], source_seqno);
    out[source_preamble_len + 2..total].copy_from_slice(
        &source_packet[source_preamble_len..source_preamble_len + source_payload_len],
    );
    Ok(total)
}

/// Largest padding a padding-only packet carries (the RFC 3550 count is one octet).
pub const MAX_PADDING_LEN: usize = 255;

/// Byte offset of the transport-wide sequence number in a padding-only packet.
pub const PADDING_TRANSPORT_CC_AT: u8 = 17;

/// Builds a padding-only RTP packet on the retransmission stream (RFC 3550 padding, no
/// payload, so no original sequence number) carrying the transport-wide-cc extension with
/// id `transport_cc_ext` (1..=14) into `out`; returns its length. `padding_len` is 1..=255.
#[allow(clippy::too_many_arguments)]
pub fn write_padding_packet(
    repair_payload_type: u8,
    repair_source_id: u32,
    repair_seqno: u16,
    timestamp: u32,
    transport_cc_ext: u8,
    transport_seqno: u16,
    padding_len: usize,
    out: &mut [u8],
) -> Result<usize, RtpError> {
    if !(1..=14).contains(&transport_cc_ext) || padding_len == 0 || padding_len > MAX_PADDING_LEN {
        return Err(RtpError::InvalidInput);
    }
    let preamble_len = FIXED_HEADER_LEN + 8;
    let total = preamble_len + padding_len;
    if total > out.len() {
        return Err(RtpError::InvalidInput);
    }
    out[0] = 0x80 | 0x20 | 0x10; // V=2, P=1, X=1, CC=0
    out[1] = repair_payload_type & 0x7F;
    put_be16(&mut out[2..], repair_seqno);
    put_be32(&mut out[4..], timestamp);
    put_be32(&mut out[8..], repair_source_id);
    out[12] = 0xBE;
    out[13] = 0xDE;
    put_be16(&mut out[14..], 1);
    out[16] = (transport_cc_ext << 4) | 1;
    put_be16(
        &mut out[PADDING_TRANSPORT_CC_AT as usize..],
        transport_seqno,
    );
    out[19] = 0;
    out[preamble_len..total].fill(0);
    out[total - 1] = padding_len as u8;
    Ok(total)
}
