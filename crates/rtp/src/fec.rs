//! Forward error correction: ULPFEC (RFC 5109) packets carried in RED (RFC 2198), the way
//! libwebrtc sends and receives them for video.
//!
//! An FEC packet protects up to [`ULPFEC_MAX_MEDIA`] media packets of one SSRC whose
//! sequence numbers lie within 48 of the sequence number base. It holds the XOR of the
//! protected packets as the receiver sees them once the RED block header is taken off:
//! the first two header octets (P, X, CC, M, PT), the timestamp, the length after the
//! fixed 12-byte header, and every octet after the fixed header (header extensions
//! included). Only level 0 is used, so one FEC packet repairs one missing packet.

use crate::stream::{be16, put_be16, FIXED_HEADER_LEN};
use crate::RtpError;

/// Most media packets one ULPFEC packet protects (the 48-bit mask).
pub const ULPFEC_MAX_MEDIA: usize = 48;
/// Length of the ULPFEC header before the level-0 header.
pub const ULPFEC_HEADER_LEN: usize = 10;
/// ULPFEC and level-0 header length with the 16-bit mask (L=0).
pub const ULPFEC_SHORT_HEADER_LEN: usize = ULPFEC_HEADER_LEN + 4;
/// ULPFEC and level-0 header length with the 48-bit mask (L=1).
pub const ULPFEC_LONG_HEADER_LEN: usize = ULPFEC_HEADER_LEN + 8;

/// Header length of an FEC packet whose mask reaches `span` packets past the base.
pub fn ulpfec_header_len(span: usize) -> usize {
    if span > 16 {
        ULPFEC_LONG_HEADER_LEN
    } else {
        ULPFEC_SHORT_HEADER_LEN
    }
}

/// Mask of FEC packet `fec_index` out of `fec_count` over `media_count` consecutive media
/// packets, interleaved: bit `i` (packet `base + i`) is set when `i % fec_count ==
/// fec_index`. Any run of up to `fec_count` consecutive losses, and any pattern losing at
/// most one packet of each FEC packet's group, is recoverable. 0 for invalid arguments.
pub fn interleaved_mask(media_count: usize, fec_index: usize, fec_count: usize) -> u64 {
    if media_count == 0
        || media_count > ULPFEC_MAX_MEDIA
        || fec_count == 0
        || fec_count > media_count
        || fec_index >= fec_count
    {
        return 0;
    }
    let mut mask = 0u64;
    let mut i = fec_index;
    while i < media_count {
        mask |= 1u64 << i;
        i += fec_count;
    }
    mask
}

/// Copies a RED packet with a single primary block (header of `preamble_len` octets, then
/// the one-byte block header, then the block) into `out` as the plain packet it carries:
/// the same header with the block's payload type, then the block. Returns its length.
pub fn strip_red(
    red_packet: &[u8],
    preamble_len: usize,
    out: &mut [u8],
) -> Result<usize, RtpError> {
    if preamble_len < FIXED_HEADER_LEN || red_packet.len() <= preamble_len {
        return Err(RtpError::InvalidInput);
    }
    let block_header = red_packet[preamble_len];
    if (block_header & 0x80) != 0 {
        // Redundant blocks (F=1) are never sent.
        return Err(RtpError::InvalidInput);
    }
    let total = red_packet.len() - 1;
    if total > out.len() {
        return Err(RtpError::NoBuffer);
    }
    out[..preamble_len].copy_from_slice(&red_packet[..preamble_len]);
    out[1] = (red_packet[1] & 0x80) | block_header;
    out[preamble_len..total].copy_from_slice(&red_packet[preamble_len + 1..]);
    Ok(total)
}

/// Writes the ULPFEC payload (FEC header, level-0 header, protected XOR) protecting the
/// plain RTP packets `media` into `out`; returns its length. Every packet's sequence
/// number must lie in `seq_base..seq_base + 48`, with no repeats.
pub fn write_ulpfec(media: &[&[u8]], seq_base: u16, out: &mut [u8]) -> Result<usize, RtpError> {
    if media.is_empty() || media.len() > ULPFEC_MAX_MEDIA {
        return Err(RtpError::InvalidInput);
    }
    let mut mask = 0u64;
    let mut protection_len = 0usize;
    for p in media {
        if p.len() < FIXED_HEADER_LEN || p.len() - FIXED_HEADER_LEN > usize::from(u16::MAX) {
            return Err(RtpError::InvalidInput);
        }
        let offset = usize::from(be16(&p[2..]).wrapping_sub(seq_base));
        if offset >= ULPFEC_MAX_MEDIA || (mask & (1u64 << offset)) != 0 {
            return Err(RtpError::InvalidInput);
        }
        mask |= 1u64 << offset;
        protection_len = protection_len.max(p.len() - FIXED_HEADER_LEN);
    }
    let span = (64 - mask.leading_zeros()) as usize;
    let header_len = ulpfec_header_len(span);
    let total = header_len + protection_len;
    if total > out.len() {
        return Err(RtpError::NoBuffer);
    }

    out[..total].fill(0);
    let mut length_recovery = 0u16;
    for p in media {
        out[0] ^= p[0];
        out[1] ^= p[1];
        for k in 4..8 {
            out[k] ^= p[k];
        }
        length_recovery ^= (p.len() - FIXED_HEADER_LEN) as u16;
        for (d, s) in out[header_len..].iter_mut().zip(&p[FIXED_HEADER_LEN..]) {
            *d ^= *s;
        }
    }
    // E=0; L says which mask follows; P, X and CC stay as recovered.
    out[0] &= 0x3F;
    if header_len == ULPFEC_LONG_HEADER_LEN {
        out[0] |= 0x40;
    }
    put_be16(&mut out[2..], seq_base);
    put_be16(&mut out[8..], length_recovery);
    put_be16(&mut out[10..], protection_len as u16);
    // Packet `seq_base + i` is bit `i` counted from the most significant bit of the first
    // mask octet.
    let mut wire_mask = 0u64;
    for i in 0..ULPFEC_MAX_MEDIA {
        if (mask & (1u64 << i)) != 0 {
            wire_mask |= 1u64 << (63 - i);
        }
    }
    let mask_octets = header_len - ULPFEC_HEADER_LEN - 2;
    out[12..12 + mask_octets].copy_from_slice(&wire_mask.to_be_bytes()[..mask_octets]);
    Ok(total)
}
