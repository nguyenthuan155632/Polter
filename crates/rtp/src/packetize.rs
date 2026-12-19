//! H.264 (RFC 6184) and H.265 (RFC 7798) payload formats: single units, parameter-set
//! aggregation and fragmentation.

use crate::stream::{be32, put_be16, OutboundStream, PacketSink};
use crate::RtpError;

/// The NAL units of an access unit, either length-prefixed (AVCC/HVCC, 4-byte lengths) or
/// separated by Annex B start codes. Empty units are skipped; a bad length ends the walk.
struct NalUnits<'a> {
    frame: &'a [u8],
    at: usize,
    length_prefixed: bool,
}

impl<'a> NalUnits<'a> {
    fn new(frame: &'a [u8], length_prefixed: bool) -> Self {
        NalUnits {
            frame,
            at: 0,
            length_prefixed,
        }
    }
}

fn is_start_code(buf: &[u8], i: usize) -> Option<usize> {
    let len = buf.len();
    if i + 4 <= len && buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 0 && buf[i + 3] == 1 {
        Some(4)
    } else if buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 1 {
        Some(3)
    } else {
        None
    }
}

impl<'a> Iterator for NalUnits<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        let buf = self.frame;
        let len = buf.len();
        if self.length_prefixed {
            if self.at + 4 > len {
                return None;
            }
            let nlen = be32(&buf[self.at..]) as usize;
            self.at += 4;
            if nlen == 0 || nlen > len - self.at {
                self.at = len;
                return None;
            }
            let nal = &buf[self.at..self.at + nlen];
            self.at += nlen;
            return Some(nal);
        }

        // Annex B: scan for 00 00 00 01 or 00 00 01 start codes.
        let mut i = self.at;
        while i + 3 <= len {
            let Some(sc_len) = is_start_code(buf, i) else {
                i += 1;
                continue;
            };
            let unit_start = i + sc_len;
            let mut j = unit_start;
            while j + 3 <= len {
                if is_start_code(buf, j).is_some() {
                    break;
                }
                j += 1;
            }
            let unit_end = if j + 3 <= len { j } else { len };
            self.at = unit_end;
            if unit_end > unit_start {
                return Some(&buf[unit_start..unit_end]);
            }
            i = unit_end;
        }
        self.at = len;
        None
    }
}

fn send_whole_unit<S: PacketSink + ?Sized>(
    sender: &mut OutboundStream,
    nal: &[u8],
    rtp_ticks: u32,
    marker: bool,
    sink: &mut S,
) -> Result<usize, RtpError> {
    let preamble_len = sender.payload_at();
    let buf = sink.reserve().ok_or(RtpError::NoBuffer)?;
    if buf.len() < preamble_len + nal.len() {
        return Err(RtpError::NoBuffer);
    }
    let seq = sender.take_seqno();
    sender.write_header(buf, marker, seq, rtp_ticks);
    buf[preamble_len..preamble_len + nal.len()].copy_from_slice(nal);
    sink.submit(preamble_len + nal.len())?;
    sender.account(nal.len(), rtp_ticks);
    Ok(1)
}

fn send_h264_parameter_sets<S: PacketSink + ?Sized>(
    sender: &mut OutboundStream,
    sps: &[u8],
    pps: &[u8],
    rtp_ticks: u32,
    sink: &mut S,
) -> Result<usize, RtpError> {
    let unit_budget = sender.usable_payload();
    let content_len = 1 + 2 + sps.len() + 2 + pps.len();
    if content_len > unit_budget {
        let n1 = send_whole_unit(sender, sps, rtp_ticks, false, sink)?;
        let n2 = send_whole_unit(sender, pps, rtp_ticks, false, sink)?;
        return Ok(n1 + n2);
    }

    let preamble_len = sender.payload_at();
    let buf = sink.reserve().ok_or(RtpError::NoBuffer)?;
    if buf.len() < preamble_len + content_len {
        return Err(RtpError::NoBuffer);
    }
    let seq = sender.take_seqno();
    sender.write_header(buf, false, seq, rtp_ticks);

    let sps_priority = sps[0] & 0x60;
    let pps_priority = pps[0] & 0x60;
    let nri = sps_priority.max(pps_priority);
    let mut p = preamble_len;
    buf[p] = nri | 24;
    p += 1;
    put_be16(&mut buf[p..], sps.len() as u16);
    p += 2;
    buf[p..p + sps.len()].copy_from_slice(sps);
    p += sps.len();
    put_be16(&mut buf[p..], pps.len() as u16);
    p += 2;
    buf[p..p + pps.len()].copy_from_slice(pps);

    sink.submit(preamble_len + content_len)?;
    sender.account(content_len, rtp_ticks);
    Ok(1)
}

fn send_h264_fragments<S: PacketSink + ?Sized>(
    sender: &mut OutboundStream,
    nal: &[u8],
    rtp_ticks: u32,
    closes_frame: bool,
    sink: &mut S,
) -> Result<usize, RtpError> {
    let unit_header = nal[0];
    let fragment_indicator = (unit_header & 0xE0) | 28; // F | NRI | Type=28 (FU-A)
    let unit_kind = unit_header & 0x1F;

    let preamble_len = sender.payload_at();
    let piece_budget = sender.usable_payload().wrapping_sub(2);
    if piece_budget == 0 {
        // A zero-byte fragment would never advance.
        return Err(RtpError::InvalidInput);
    }
    let mut offset = 1usize; // skip the 1-byte NAL header
    let mut pkts = 0usize;

    while offset < nal.len() {
        let rem = nal.len() - offset;
        let chunk = rem.min(piece_budget);
        let first_piece = offset == 1;
        let final_piece = offset + chunk == nal.len();
        let marker = closes_frame && final_piece;

        let buf = sink.reserve().ok_or(RtpError::NoBuffer)?;
        if buf.len() < preamble_len + 2 + chunk {
            return Err(RtpError::NoBuffer);
        }
        let seq = sender.take_seqno();
        sender.write_header(buf, marker, seq, rtp_ticks);

        let mut fragment_header = unit_kind;
        if first_piece {
            fragment_header |= 0x80; // S bit
        }
        if final_piece {
            fragment_header |= 0x40; // E bit
        }
        buf[preamble_len] = fragment_indicator;
        buf[preamble_len + 1] = fragment_header;
        buf[preamble_len + 2..preamble_len + 2 + chunk]
            .copy_from_slice(&nal[offset..offset + chunk]);

        let content_len = 2 + chunk;
        sink.submit(preamble_len + content_len)?;
        sender.account(content_len, rtp_ticks);
        offset += chunk;
        pkts += 1;
    }
    Ok(pkts)
}

// RFC 7798 HEVC aggregation packet (Type=48).
fn send_h265_parameter_sets<S: PacketSink + ?Sized>(
    sender: &mut OutboundStream,
    vps: &[u8],
    sps: &[u8],
    pps: &[u8],
    rtp_ticks: u32,
    sink: &mut S,
) -> Result<usize, RtpError> {
    let unit_budget = sender.usable_payload();
    let content_len = 2 + (2 + vps.len()) + (2 + sps.len()) + (2 + pps.len());
    if content_len > unit_budget || vps.len() < 2 || sps.len() < 2 || pps.len() < 2 {
        let n1 = send_whole_unit(sender, vps, rtp_ticks, false, sink)?;
        let n2 = send_whole_unit(sender, sps, rtp_ticks, false, sink)?;
        let n3 = send_whole_unit(sender, pps, rtp_ticks, false, sink)?;
        return Ok(n1 + n2 + n3);
    }

    let preamble_len = sender.payload_at();
    let buf = sink.reserve().ok_or(RtpError::NoBuffer)?;
    if buf.len() < preamble_len + content_len {
        return Err(RtpError::NoBuffer);
    }
    let seq = sender.take_seqno();
    sender.write_header(buf, false, seq, rtp_ticks);

    let forbidden_bit = (vps[0] | sps[0] | pps[0]) & 0x80;
    let t0 = vps[1] & 0x07;
    let t1 = sps[1] & 0x07;
    let t2 = pps[1] & 0x07;
    let mut lowest_tid = t0.min(t1).min(t2);
    if lowest_tid == 0 {
        lowest_tid = 1;
    }

    let mut p = preamble_len;
    buf[p] = forbidden_bit | (48 << 1); // Type=48 (AP), LayerId=0
    buf[p + 1] = lowest_tid;
    p += 2;
    for nal in [vps, sps, pps] {
        put_be16(&mut buf[p..], nal.len() as u16);
        p += 2;
        buf[p..p + nal.len()].copy_from_slice(nal);
        p += nal.len();
    }

    sink.submit(preamble_len + content_len)?;
    sender.account(content_len, rtp_ticks);
    Ok(1)
}

// RFC 7798 HEVC fragmentation unit (Type=49).
fn send_h265_fragments<S: PacketSink + ?Sized>(
    sender: &mut OutboundStream,
    nal: &[u8],
    rtp_ticks: u32,
    closes_frame: bool,
    sink: &mut S,
) -> Result<usize, RtpError> {
    if nal.len() <= 2 {
        return send_whole_unit(sender, nal, rtp_ticks, closes_frame, sink);
    }
    let fragment_nal_byte0 = (nal[0] & 0x81) | (49 << 1); // F | Type=49 | LayerId high bit
    let fragment_nal_byte1 = nal[1]; // LayerId low bits | TID
    let unit_type = (nal[0] >> 1) & 0x3F;

    let preamble_len = sender.payload_at();
    let piece_budget = sender.usable_payload().wrapping_sub(3);
    if piece_budget == 0 {
        // A zero-byte fragment would never advance.
        return Err(RtpError::InvalidInput);
    }
    let mut offset = 2usize; // skip the 2-byte HEVC NAL header
    let mut pkts = 0usize;

    while offset < nal.len() {
        let rem = nal.len() - offset;
        let chunk = rem.min(piece_budget);
        let first_piece = offset == 2;
        let final_piece = offset + chunk == nal.len();
        let marker = closes_frame && final_piece;

        let buf = sink.reserve().ok_or(RtpError::NoBuffer)?;
        if buf.len() < preamble_len + 3 + chunk {
            return Err(RtpError::NoBuffer);
        }
        let seq = sender.take_seqno();
        sender.write_header(buf, marker, seq, rtp_ticks);

        let mut fragment_header = unit_type;
        if first_piece {
            fragment_header |= 0x80; // S bit
        }
        if final_piece {
            fragment_header |= 0x40; // E bit
        }
        buf[preamble_len] = fragment_nal_byte0;
        buf[preamble_len + 1] = fragment_nal_byte1;
        buf[preamble_len + 2] = fragment_header;
        buf[preamble_len + 3..preamble_len + 3 + chunk]
            .copy_from_slice(&nal[offset..offset + chunk]);

        let content_len = 3 + chunk;
        sink.submit(preamble_len + content_len)?;
        sender.account(content_len, rtp_ticks);
        offset += chunk;
        pkts += 1;
    }
    Ok(pkts)
}

/// Packetizes one H.264 access unit (AVCC or Annex B); a keyframe with SPS and PPS is
/// preceded by a STAP-A. Returns the number of packets emitted (0 when no NAL was found).
#[allow(clippy::too_many_arguments)]
pub fn packetize_h264<S: PacketSink + ?Sized>(
    sender: &mut OutboundStream,
    frame: &[u8],
    length_prefixed: bool,
    rtp_ticks: u32,
    is_intra: bool,
    sps: &[u8],
    pps: &[u8],
    sink: &mut S,
) -> Result<usize, RtpError> {
    if frame.is_empty() {
        return Err(RtpError::InvalidInput);
    }
    let mut units = NalUnits::new(frame, length_prefixed).peekable();
    if units.peek().is_none() {
        return Ok(0);
    }

    let mut emitted = 0usize;
    if is_intra && !sps.is_empty() && !pps.is_empty() {
        emitted += send_h264_parameter_sets(sender, sps, pps, rtp_ticks, sink)?;
    }

    let unit_budget = sender.usable_payload();
    while let Some(unit) = units.next() {
        let closes_frame = units.peek().is_none();
        emitted += if unit.len() <= unit_budget {
            send_whole_unit(sender, unit, rtp_ticks, closes_frame, sink)?
        } else {
            send_h264_fragments(sender, unit, rtp_ticks, closes_frame, sink)?
        };
    }
    Ok(emitted)
}

/// Packetizes one HEVC access unit (HVCC or Annex B); a keyframe with VPS, SPS and PPS is
/// preceded by an aggregation packet. Returns the number of packets emitted.
#[allow(clippy::too_many_arguments)]
pub fn packetize_h265<S: PacketSink + ?Sized>(
    sender: &mut OutboundStream,
    frame: &[u8],
    length_prefixed: bool,
    rtp_ticks: u32,
    is_intra: bool,
    vps: &[u8],
    sps: &[u8],
    pps: &[u8],
    sink: &mut S,
) -> Result<usize, RtpError> {
    if frame.is_empty() {
        return Err(RtpError::InvalidInput);
    }
    let mut units = NalUnits::new(frame, length_prefixed).peekable();
    if units.peek().is_none() {
        return Ok(0);
    }

    let mut emitted = 0usize;
    if is_intra && !vps.is_empty() && !sps.is_empty() && !pps.is_empty() {
        emitted += send_h265_parameter_sets(sender, vps, sps, pps, rtp_ticks, sink)?;
    }

    let unit_budget = sender.usable_payload();
    while let Some(unit) = units.next() {
        let closes_frame = units.peek().is_none();
        emitted += if unit.len() <= unit_budget {
            send_whole_unit(sender, unit, rtp_ticks, closes_frame, sink)?
        } else {
            send_h265_fragments(sender, unit, rtp_ticks, closes_frame, sink)?
        };
    }
    Ok(emitted)
}
