//! Retransmission packets (RFC 4588).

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
