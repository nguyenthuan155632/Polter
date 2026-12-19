//! Reference ULPFEC receiver (RFC 5109, level 0 only), written from the RFC and from the way
//! libwebrtc's receiver recovers video packets, independently of the encoder under test.
//! Media packets are the plain packets a RED receiver hands to the FEC decoder: the RTP
//! header (extensions included) with the codec payload type, then the codec payload.
#![allow(dead_code)]

use std::collections::BTreeMap;

/// Length of the fixed RTP header.
const RTP_HEADER: usize = 12;

/// What one ULPFEC packet protects, read from its headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Protection {
    /// Sequence number base.
    pub seq_base: u16,
    /// Protected sequence numbers, in mask order.
    pub seqs: Vec<u16>,
    /// FEC header plus level-0 header length.
    pub header_len: usize,
    /// Level-0 protection length.
    pub protection_len: usize,
    /// The L bit (48-bit mask).
    pub long_mask: bool,
}

/// Reads the FEC and level-0 headers of a ULPFEC payload (the RED block after its header).
pub fn read_protection(fec: &[u8]) -> Option<Protection> {
    if fec.len() < 14 || (fec[0] & 0x80) != 0 {
        return None;
    }
    let long_mask = (fec[0] & 0x40) != 0;
    let mask_len = if long_mask { 6 } else { 2 };
    let header_len = 12 + mask_len;
    if fec.len() < header_len {
        return None;
    }
    let seq_base = u16::from_be_bytes([fec[2], fec[3]]);
    let protection_len = usize::from(u16::from_be_bytes([fec[10], fec[11]]));
    if fec.len() < header_len + protection_len {
        return None;
    }
    let mut seqs = Vec::new();
    for (octet, &m) in fec[12..header_len].iter().enumerate() {
        for bit in 0..8 {
            if (m & (0x80 >> bit)) != 0 {
                seqs.push(seq_base.wrapping_add((octet * 8 + bit) as u16));
            }
        }
    }
    if seqs.is_empty() {
        return None;
    }
    Some(Protection {
        seq_base,
        seqs,
        header_len,
        protection_len,
        long_mask,
    })
}

/// A received ULPFEC packet: the SSRC of its RTP header and the ULPFEC payload.
#[derive(Debug, Clone)]
pub struct FecPacket {
    /// SSRC of the FEC packet (the protected stream's).
    pub ssrc: u32,
    /// The ULPFEC payload (FEC header, level-0 header, XOR).
    pub payload: Vec<u8>,
}

/// Rebuilds the one missing packet `fec` protects, if exactly one is missing.
pub fn recover_one(fec: &FecPacket, media: &BTreeMap<u16, Vec<u8>>) -> Option<(u16, Vec<u8>)> {
    let p = read_protection(&fec.payload)?;
    let missing: Vec<u16> = p
        .seqs
        .iter()
        .copied()
        .filter(|s| !media.contains_key(s))
        .collect();
    if missing.len() != 1 {
        return None;
    }
    let f = &fec.payload;
    let mut header = [0u8; RTP_HEADER];
    header[0] = f[0];
    header[1] = f[1];
    header[4..8].copy_from_slice(&f[4..8]);
    let mut length = u16::from_be_bytes([f[8], f[9]]);
    let mut payload = f[p.header_len..p.header_len + p.protection_len].to_vec();
    for s in &p.seqs {
        let Some(m) = media.get(s) else {
            continue;
        };
        if m.len() < RTP_HEADER || m.len() - RTP_HEADER > p.protection_len {
            return None;
        }
        header[0] ^= m[0];
        header[1] ^= m[1];
        for k in 4..8 {
            header[k] ^= m[k];
        }
        length ^= (m.len() - RTP_HEADER) as u16;
        for (d, b) in payload.iter_mut().zip(&m[RTP_HEADER..]) {
            *d ^= *b;
        }
    }
    let length = usize::from(length);
    if length > p.protection_len {
        return None;
    }
    // Version 2.
    header[0] = (header[0] | 0x80) & 0xBF;
    header[2..4].copy_from_slice(&missing[0].to_be_bytes());
    header[8..12].copy_from_slice(&fec.ssrc.to_be_bytes());
    let mut packet = header.to_vec();
    packet.extend_from_slice(&payload[..length]);
    Some((missing[0], packet))
}

/// Recovers every packet the FEC packets allow, repeating while a recovery lets another
/// FEC packet finish; returns the recovered sequence numbers (also added to `media`).
pub fn recover_all(media: &mut BTreeMap<u16, Vec<u8>>, fec: &[FecPacket]) -> Vec<u16> {
    let mut recovered = Vec::new();
    loop {
        let mut progress = false;
        for f in fec {
            if let Some((seq, packet)) = recover_one(f, media) {
                media.insert(seq, packet);
                recovered.push(seq);
                progress = true;
            }
        }
        if !progress {
            return recovered;
        }
    }
}
