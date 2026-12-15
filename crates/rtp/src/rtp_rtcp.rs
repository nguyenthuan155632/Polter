//! RTP packetization (H.264 / HEVC), RTX, RTCP SR building and compound RTCP parsing.

use std::sync::atomic::{AtomicU32, Ordering};

use crate::RtpError;

/// Length of the fixed RTP header.
pub const RTP_HDR_LEN: usize = 12;
/// Seconds between the NTP epoch (1900) and the Unix epoch (1970).
pub const NTP_UNIX_EPOCH_DELTA: u64 = 2_208_988_800;
/// Most NACKed sequence numbers one parse reports.
pub const MAX_NACK_SEQS: usize = 256;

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

fn ext_id_valid(id: u8) -> bool {
    (1..=14).contains(&id)
}

/// Destination of packetized RTP packets: hands out buffers and takes finished packets.
pub trait PacketSink {
    /// Returns the buffer for the next packet (its length is the capacity), or `None`.
    fn acquire_buf(&mut self) -> Option<&mut [u8]>;
    /// Commits the first `pkt_len` bytes of the last acquired buffer as one packet.
    fn commit_buf(&mut self, pkt_len: usize) -> Result<(), RtpError>;
}

/// State of one outgoing RTP stream.
#[derive(Debug, Default)]
pub struct RtpSender {
    /// Synchronization source.
    pub ssrc: u32,
    /// Sequence number of the next packet.
    pub seq: u16,
    /// Payload type.
    pub pt: u8,
    /// RFC 8285 id 1..=14 of the playout-delay extension, 0 when disabled.
    pub playout_delay_ext_id: u8,
    /// RFC 8285 id 1..=14 of the transport-wide-cc extension, 0 when disabled.
    pub twcc_ext_id: u8,
    /// Largest RTP payload including header extensions (e.g. 1180).
    pub max_payload: u16,
    /// Playout delay `(min_10ms << 12) | max_10ms`, updatable from another thread.
    pub playout_delay_packed: AtomicU32,
    /// Packets sent (RTCP SR sender's packet count).
    pub packets_sent: u32,
    /// Payload octets sent (RTCP SR sender's octet count).
    pub octets_sent: u32,
    /// RTP timestamp of the last packet sent.
    pub last_rtp_ts: u32,
    /// Monotonic milliseconds at which `last_rtp_ts` was sent, 0 when unknown.
    pub last_rtp_mono_ms: u64,
}

impl RtpSender {
    /// Creates a sender as `init` leaves it.
    pub fn new(ssrc: u32, pt: u8, max_payload: u16) -> Self {
        let mut s = RtpSender::default();
        s.init(ssrc, pt, max_payload);
        s
    }

    /// Resets every field; a `max_payload` of 256 or less becomes 1180; `seq` starts at 1.
    pub fn init(&mut self, ssrc: u32, pt: u8, max_payload: u16) {
        *self = RtpSender::default();
        self.ssrc = ssrc;
        self.pt = pt;
        self.max_payload = if max_payload > 256 { max_payload } else { 1180 };
        self.seq = 1;
    }

    /// Enables the playout-delay extension with id 1..=14; any other id disables it.
    pub fn set_playout_delay(&mut self, ext_id: u8) {
        self.playout_delay_ext_id = if ext_id_valid(ext_id) { ext_id } else { 0 };
    }

    /// Picks the playout delay from the round-trip time; 15..20 ms keeps the current value.
    pub fn update_playout_delay(&self, rtt_ms: f64) {
        // NaN and non-positive values are ignored.
        if rtt_ms.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
            return;
        }
        let (min_10ms, max_10ms): (u32, u32) = if rtt_ms < 3.0 {
            (0, 0)
        } else if rtt_ms < 15.0 {
            (0, 2)
        } else if rtt_ms >= 20.0 {
            (0, 10)
        } else {
            return;
        };
        let packed = ((min_10ms & 0xFFF) << 12) | (max_10ms & 0xFFF);
        self.playout_delay_packed.store(packed, Ordering::Relaxed);
    }

    /// Enables the transport-wide-cc extension with id 1..=14; any other id disables it.
    pub fn set_twcc(&mut self, ext_id: u8) {
        self.twcc_ext_id = if ext_id_valid(ext_id) { ext_id } else { 0 };
    }

    /// RTP header length including the header extension block.
    pub fn header_len(&self) -> usize {
        RTP_HDR_LEN + rtp_ext_len(self)
    }

    /// Byte offset of the 2-byte transport-wide sequence number, 0 when TWCC is off.
    pub fn twcc_offset(&self) -> u8 {
        if !ext_id_valid(self.twcc_ext_id) {
            return 0;
        }
        let has_pd = ext_id_valid(self.playout_delay_ext_id);
        // 12-byte RTP header + 4-byte extension header + optional 4-byte playout-delay
        // + 1-byte TWCC element header.
        (RTP_HDR_LEN + 4 + if has_pd { 4 } else { 0 } + 1) as u8
    }
}

fn rtp_ext_len(sender: &RtpSender) -> usize {
    let has_pd = ext_id_valid(sender.playout_delay_ext_id);
    let has_twcc = ext_id_valid(sender.twcc_ext_id);
    if !has_pd && !has_twcc {
        return 0;
    }
    let mut body = 0usize;
    if has_pd {
        body += 4; // 1-byte element header + 3-byte playout-delay
    }
    if has_twcc {
        body += 3; // 1-byte element header + 2-byte TWCC sequence
    }
    // Padded to a 4-byte boundary (RFC 8285).
    let padded = (body + 3) & !3usize;
    4 + padded // 0xBEDE + length, then the padded body
}

fn rtp_effective_max_payload(sender: &RtpSender) -> usize {
    let ext = rtp_ext_len(sender);
    let max = sender.max_payload as usize;
    if max > ext + 16 {
        max - ext
    } else {
        max
    }
}

fn write_rtp_header(sender: &RtpSender, dst: &mut [u8], marker: bool, seq: u16, ts: u32) -> usize {
    let has_pd = ext_id_valid(sender.playout_delay_ext_id);
    let has_twcc = ext_id_valid(sender.twcc_ext_id);
    let has_ext = has_pd || has_twcc;

    dst[0] = if has_ext { 0x90 } else { 0x80 }; // V=2, P=0, X=has_ext, CC=0
    dst[1] = (if marker { 0x80 } else { 0x00 }) | (sender.pt & 0x7F);
    wr_be16(&mut dst[2..], seq);
    wr_be32(&mut dst[4..], ts);
    wr_be32(&mut dst[8..], sender.ssrc);
    if !has_ext {
        return RTP_HDR_LEN;
    }

    let ext_total = rtp_ext_len(sender);
    let ext_words = ((ext_total - 4) / 4) as u16;
    dst[12] = 0xBE;
    dst[13] = 0xDE;
    wr_be16(&mut dst[14..], ext_words);

    let mut pos = 16usize;
    if has_pd {
        let packed = sender.playout_delay_packed.load(Ordering::Relaxed);
        let min_d = ((packed >> 12) & 0xFFF) as u16;
        let max_d = (packed & 0xFFF) as u16;
        dst[pos] = (sender.playout_delay_ext_id << 4) | 2; // L=2 -> 3 bytes
        dst[pos + 1] = ((min_d >> 4) & 0xFF) as u8;
        dst[pos + 2] = (((min_d & 0x0F) << 4) | ((max_d >> 8) & 0x0F)) as u8;
        dst[pos + 3] = (max_d & 0xFF) as u8;
        pos += 4;
    }
    if has_twcc {
        // Transport-wide-cc: 2-byte sequence, stamped when the packet goes on the wire.
        dst[pos] = (sender.twcc_ext_id << 4) | 1; // L=1 -> 2 bytes
        dst[pos + 1] = 0;
        dst[pos + 2] = 0;
        pos += 3;
    }
    while pos < RTP_HDR_LEN + ext_total {
        dst[pos] = 0; // padding to the 32-bit boundary
        pos += 1;
    }
    RTP_HDR_LEN + ext_total
}

fn next_seq(sender: &mut RtpSender) -> u16 {
    let seq = sender.seq;
    sender.seq = seq.wrapping_add(1);
    seq
}

fn account(sender: &mut RtpSender, payload_len: usize, rtp_ts: u32) {
    sender.packets_sent = sender.packets_sent.wrapping_add(1);
    sender.octets_sent = sender.octets_sent.wrapping_add(payload_len as u32);
    sender.last_rtp_ts = rtp_ts;
}

fn emit_single_nal<S: PacketSink + ?Sized>(
    sender: &mut RtpSender,
    nal: &[u8],
    rtp_ts: u32,
    marker: bool,
    sink: &mut S,
) -> Result<usize, RtpError> {
    let hdr_len = sender.header_len();
    let buf = sink.acquire_buf().ok_or(RtpError::NoBuffer)?;
    if buf.len() < hdr_len + nal.len() {
        return Err(RtpError::NoBuffer);
    }
    let seq = next_seq(sender);
    write_rtp_header(sender, buf, marker, seq, rtp_ts);
    buf[hdr_len..hdr_len + nal.len()].copy_from_slice(nal);
    sink.commit_buf(hdr_len + nal.len())?;
    account(sender, nal.len(), rtp_ts);
    Ok(1)
}

fn emit_stap_a<S: PacketSink + ?Sized>(
    sender: &mut RtpSender,
    sps: &[u8],
    pps: &[u8],
    rtp_ts: u32,
    sink: &mut S,
) -> Result<usize, RtpError> {
    let max_pay = rtp_effective_max_payload(sender);
    let payload_len = 1 + 2 + sps.len() + 2 + pps.len();
    if payload_len > max_pay {
        let n1 = emit_single_nal(sender, sps, rtp_ts, false, sink)?;
        let n2 = emit_single_nal(sender, pps, rtp_ts, false, sink)?;
        return Ok(n1 + n2);
    }

    let hdr_len = sender.header_len();
    let buf = sink.acquire_buf().ok_or(RtpError::NoBuffer)?;
    if buf.len() < hdr_len + payload_len {
        return Err(RtpError::NoBuffer);
    }
    let seq = next_seq(sender);
    write_rtp_header(sender, buf, false, seq, rtp_ts);

    let sps_nri = sps[0] & 0x60;
    let pps_nri = pps[0] & 0x60;
    let nri = sps_nri.max(pps_nri);
    let mut p = hdr_len;
    buf[p] = nri | 24;
    p += 1;
    wr_be16(&mut buf[p..], sps.len() as u16);
    p += 2;
    buf[p..p + sps.len()].copy_from_slice(sps);
    p += sps.len();
    wr_be16(&mut buf[p..], pps.len() as u16);
    p += 2;
    buf[p..p + pps.len()].copy_from_slice(pps);

    sink.commit_buf(hdr_len + payload_len)?;
    account(sender, payload_len, rtp_ts);
    Ok(1)
}

fn emit_fu_a<S: PacketSink + ?Sized>(
    sender: &mut RtpSender,
    nal: &[u8],
    rtp_ts: u32,
    is_last_nal: bool,
    sink: &mut S,
) -> Result<usize, RtpError> {
    let nal_hdr = nal[0];
    let fu_indicator = (nal_hdr & 0xE0) | 28; // F | NRI | Type=28 (FU-A)
    let nal_type = nal_hdr & 0x1F;

    let hdr_len = sender.header_len();
    let max_frag = rtp_effective_max_payload(sender).wrapping_sub(2);
    if max_frag == 0 {
        // A zero-byte fragment would never advance.
        return Err(RtpError::InvalidInput);
    }
    let mut offset = 1usize; // skip the 1-byte NAL header
    let mut pkts = 0usize;

    while offset < nal.len() {
        let rem = nal.len() - offset;
        let chunk = rem.min(max_frag);
        let is_first = offset == 1;
        let is_end = offset + chunk == nal.len();
        let marker = is_last_nal && is_end;

        let buf = sink.acquire_buf().ok_or(RtpError::NoBuffer)?;
        if buf.len() < hdr_len + 2 + chunk {
            return Err(RtpError::NoBuffer);
        }
        let seq = next_seq(sender);
        write_rtp_header(sender, buf, marker, seq, rtp_ts);

        let mut fu_hdr = nal_type;
        if is_first {
            fu_hdr |= 0x80; // S bit
        }
        if is_end {
            fu_hdr |= 0x40; // E bit
        }
        buf[hdr_len] = fu_indicator;
        buf[hdr_len + 1] = fu_hdr;
        buf[hdr_len + 2..hdr_len + 2 + chunk].copy_from_slice(&nal[offset..offset + chunk]);

        let payload_len = 2 + chunk;
        sink.commit_buf(hdr_len + payload_len)?;
        account(sender, payload_len, rtp_ts);
        offset += chunk;
        pkts += 1;
    }
    Ok(pkts)
}

// RFC 7798 HEVC aggregation packet (Type=48).
fn emit_hevc_ap<S: PacketSink + ?Sized>(
    sender: &mut RtpSender,
    vps: &[u8],
    sps: &[u8],
    pps: &[u8],
    rtp_ts: u32,
    sink: &mut S,
) -> Result<usize, RtpError> {
    let max_pay = rtp_effective_max_payload(sender);
    let payload_len = 2 + (2 + vps.len()) + (2 + sps.len()) + (2 + pps.len());
    if payload_len > max_pay || vps.len() < 2 || sps.len() < 2 || pps.len() < 2 {
        let n1 = emit_single_nal(sender, vps, rtp_ts, false, sink)?;
        let n2 = emit_single_nal(sender, sps, rtp_ts, false, sink)?;
        let n3 = emit_single_nal(sender, pps, rtp_ts, false, sink)?;
        return Ok(n1 + n2 + n3);
    }

    let hdr_len = sender.header_len();
    let buf = sink.acquire_buf().ok_or(RtpError::NoBuffer)?;
    if buf.len() < hdr_len + payload_len {
        return Err(RtpError::NoBuffer);
    }
    let seq = next_seq(sender);
    write_rtp_header(sender, buf, false, seq, rtp_ts);

    let f_bit = (vps[0] | sps[0] | pps[0]) & 0x80;
    let t0 = vps[1] & 0x07;
    let t1 = sps[1] & 0x07;
    let t2 = pps[1] & 0x07;
    let mut min_tid = t0.min(t1).min(t2);
    if min_tid == 0 {
        min_tid = 1;
    }

    let mut p = hdr_len;
    buf[p] = f_bit | (48 << 1); // Type=48 (AP), LayerId=0
    buf[p + 1] = min_tid;
    p += 2;
    for nal in [vps, sps, pps] {
        wr_be16(&mut buf[p..], nal.len() as u16);
        p += 2;
        buf[p..p + nal.len()].copy_from_slice(nal);
        p += nal.len();
    }

    sink.commit_buf(hdr_len + payload_len)?;
    account(sender, payload_len, rtp_ts);
    Ok(1)
}

// RFC 7798 HEVC fragmentation unit (Type=49).
fn emit_hevc_fu<S: PacketSink + ?Sized>(
    sender: &mut RtpSender,
    nal: &[u8],
    rtp_ts: u32,
    is_last_nal: bool,
    sink: &mut S,
) -> Result<usize, RtpError> {
    if nal.len() <= 2 {
        return emit_single_nal(sender, nal, rtp_ts, is_last_nal, sink);
    }
    let fu_payload_hdr0 = (nal[0] & 0x81) | (49 << 1); // F | Type=49 | LayerId high bit
    let fu_payload_hdr1 = nal[1]; // LayerId low bits | TID
    let fu_type = (nal[0] >> 1) & 0x3F;

    let hdr_len = sender.header_len();
    let max_frag = rtp_effective_max_payload(sender).wrapping_sub(3);
    if max_frag == 0 {
        // A zero-byte fragment would never advance.
        return Err(RtpError::InvalidInput);
    }
    let mut offset = 2usize; // skip the 2-byte HEVC NAL header
    let mut pkts = 0usize;

    while offset < nal.len() {
        let rem = nal.len() - offset;
        let chunk = rem.min(max_frag);
        let is_first = offset == 2;
        let is_end = offset + chunk == nal.len();
        let marker = is_last_nal && is_end;

        let buf = sink.acquire_buf().ok_or(RtpError::NoBuffer)?;
        if buf.len() < hdr_len + 3 + chunk {
            return Err(RtpError::NoBuffer);
        }
        let seq = next_seq(sender);
        write_rtp_header(sender, buf, marker, seq, rtp_ts);

        let mut fu_hdr = fu_type;
        if is_first {
            fu_hdr |= 0x80; // S bit
        }
        if is_end {
            fu_hdr |= 0x40; // E bit
        }
        buf[hdr_len] = fu_payload_hdr0;
        buf[hdr_len + 1] = fu_payload_hdr1;
        buf[hdr_len + 2] = fu_hdr;
        buf[hdr_len + 3..hdr_len + 3 + chunk].copy_from_slice(&nal[offset..offset + chunk]);

        let payload_len = 3 + chunk;
        sink.commit_buf(hdr_len + payload_len)?;
        account(sender, payload_len, rtp_ts);
        offset += chunk;
        pkts += 1;
    }
    Ok(pkts)
}

struct NalCursor<'a> {
    buf: &'a [u8],
    off: usize,
    is_avcc: bool,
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

fn next_nal<'a>(cur: &mut NalCursor<'a>) -> Option<&'a [u8]> {
    let buf = cur.buf;
    let len = buf.len();
    if cur.is_avcc {
        if cur.off + 4 > len {
            return None;
        }
        let nlen = rd_be32(&buf[cur.off..]) as usize;
        cur.off += 4;
        if nlen == 0 || nlen > len - cur.off {
            cur.off = len;
            return None;
        }
        let nal = &buf[cur.off..cur.off + nlen];
        cur.off += nlen;
        return Some(nal);
    }

    // Annex B: scan for 00 00 00 01 or 00 00 01 start codes.
    let mut i = cur.off;
    while i + 3 <= len {
        let Some(sc_len) = is_start_code(buf, i) else {
            i += 1;
            continue;
        };
        let nal_start = i + sc_len;
        let mut j = nal_start;
        while j + 3 <= len {
            if is_start_code(buf, j).is_some() {
                break;
            }
            j += 1;
        }
        let nal_end = if j + 3 <= len { j } else { len };
        cur.off = nal_end;
        if nal_end > nal_start {
            return Some(&buf[nal_start..nal_end]);
        }
        i = nal_end;
    }
    cur.off = len;
    None
}

/// Packetizes one H.264 access unit (AVCC or Annex B); a keyframe with SPS and PPS is
/// preceded by a STAP-A. Returns the number of packets emitted (0 when no NAL was found).
#[allow(clippy::too_many_arguments)]
pub fn h264_packetize_frame<S: PacketSink + ?Sized>(
    sender: &mut RtpSender,
    frame: &[u8],
    is_avcc: bool,
    rtp_ts: u32,
    is_keyframe: bool,
    sps: &[u8],
    pps: &[u8],
    sink: &mut S,
) -> Result<usize, RtpError> {
    if frame.is_empty() {
        return Err(RtpError::InvalidInput);
    }
    let mut cursor = NalCursor {
        buf: frame,
        off: 0,
        is_avcc,
    };
    let Some(mut cur_nal) = next_nal(&mut cursor) else {
        return Ok(0);
    };

    let mut total_pkts = 0usize;
    if is_keyframe && !sps.is_empty() && !pps.is_empty() {
        total_pkts += emit_stap_a(sender, sps, pps, rtp_ts, sink)?;
    }

    let max_pay = rtp_effective_max_payload(sender);
    loop {
        let next = next_nal(&mut cursor);
        let is_last = next.is_none();
        total_pkts += if cur_nal.len() <= max_pay {
            emit_single_nal(sender, cur_nal, rtp_ts, is_last, sink)?
        } else {
            emit_fu_a(sender, cur_nal, rtp_ts, is_last, sink)?
        };
        match next {
            Some(n) => cur_nal = n,
            None => break,
        }
    }
    Ok(total_pkts)
}

/// Packetizes one HEVC access unit (HVCC or Annex B); a keyframe with VPS, SPS and PPS is
/// preceded by an aggregation packet. Returns the number of packets emitted.
#[allow(clippy::too_many_arguments)]
pub fn h265_packetize_frame<S: PacketSink + ?Sized>(
    sender: &mut RtpSender,
    frame: &[u8],
    is_avcc: bool,
    rtp_ts: u32,
    is_keyframe: bool,
    vps: &[u8],
    sps: &[u8],
    pps: &[u8],
    sink: &mut S,
) -> Result<usize, RtpError> {
    if frame.is_empty() {
        return Err(RtpError::InvalidInput);
    }
    let mut cursor = NalCursor {
        buf: frame,
        off: 0,
        is_avcc,
    };
    let Some(mut cur_nal) = next_nal(&mut cursor) else {
        return Ok(0);
    };

    let mut total_pkts = 0usize;
    if is_keyframe && !vps.is_empty() && !sps.is_empty() && !pps.is_empty() {
        total_pkts += emit_hevc_ap(sender, vps, sps, pps, rtp_ts, sink)?;
    }

    let max_pay = rtp_effective_max_payload(sender);
    loop {
        let next = next_nal(&mut cursor);
        let is_last = next.is_none();
        total_pkts += if cur_nal.len() <= max_pay {
            emit_single_nal(sender, cur_nal, rtp_ts, is_last, sink)?
        } else {
            emit_hevc_fu(sender, cur_nal, rtp_ts, is_last, sink)?
        };
        match next {
            Some(n) => cur_nal = n,
            None => break,
        }
    }
    Ok(total_pkts)
}

/// Builds an RFC 4588 RTX packet from an unencrypted original RTP packet into `out`;
/// returns its length.
#[allow(clippy::too_many_arguments)]
pub fn rtp_build_rtx_packet(
    orig_pkt: &[u8],
    orig_hdr_len: usize,
    orig_payload_len: usize,
    rtx_pt: u8,
    rtx_ssrc: u32,
    rtx_seq: u16,
    twcc_offset: u8,
    twcc_seq: u16,
    out: &mut [u8],
) -> Result<usize, RtpError> {
    let total = orig_hdr_len
        .checked_add(2)
        .and_then(|v| v.checked_add(orig_payload_len))
        .ok_or(RtpError::InvalidInput)?;
    if orig_hdr_len < RTP_HDR_LEN || total > out.len() {
        return Err(RtpError::InvalidInput);
    }
    if orig_pkt.len() < orig_hdr_len + orig_payload_len {
        return Err(RtpError::InvalidInput);
    }
    let orig_seq = rd_be16(&orig_pkt[2..]);
    out[..orig_hdr_len].copy_from_slice(&orig_pkt[..orig_hdr_len]);
    out[1] = (orig_pkt[1] & 0x80) | (rtx_pt & 0x7F);
    wr_be16(&mut out[2..], rtx_seq);
    wr_be32(&mut out[8..], rtx_ssrc);
    let off = twcc_offset as usize;
    if off >= RTP_HDR_LEN + 4 && off + 2 <= orig_hdr_len {
        wr_be16(&mut out[off..], twcc_seq);
    }
    wr_be16(&mut out[orig_hdr_len..], orig_seq);
    out[orig_hdr_len + 2..total]
        .copy_from_slice(&orig_pkt[orig_hdr_len..orig_hdr_len + orig_payload_len]);
    Ok(total)
}

/// Builds a 28-byte RTCP sender report, extrapolating the RTP timestamp to `now_ms_mono`
/// at `clock_rate_hz` (RFC 3550 section 6.4.1).
pub fn rtcp_build_sr_clock(
    sender: &RtpSender,
    clock_rate_hz: u32,
    now_us_unix: u64,
    now_ms_mono: u64,
    out: &mut [u8],
) -> Result<usize, RtpError> {
    if out.len() < 28 || clock_rate_hz == 0 {
        return Err(RtpError::InvalidInput);
    }
    let sec = (now_us_unix / 1_000_000) + NTP_UNIX_EPOCH_DELTA;
    let usec = now_us_unix % 1_000_000;
    let ntp_msw = sec as u32;
    let ntp_lsw = ((usec << 32) / 1_000_000) as u32;
    let mut sr_rtp_ts = sender.last_rtp_ts;
    if sender.last_rtp_mono_ms > 0 && now_ms_mono > sender.last_rtp_mono_ms {
        let elapsed = now_ms_mono - sender.last_rtp_mono_ms;
        sr_rtp_ts =
            sr_rtp_ts.wrapping_add((elapsed.wrapping_mul(clock_rate_hz as u64) / 1000) as u32);
    }

    out[0] = 0x80; // V=2, P=0, RC=0
    out[1] = 200; // PT=SR
    wr_be16(&mut out[2..], 6); // length in 32-bit words minus one
    wr_be32(&mut out[4..], sender.ssrc);
    wr_be32(&mut out[8..], ntp_msw);
    wr_be32(&mut out[12..], ntp_lsw);
    wr_be32(&mut out[16..], sr_rtp_ts);
    wr_be32(&mut out[20..], sender.packets_sent);
    wr_be32(&mut out[24..], sender.octets_sent);
    Ok(28)
}

/// Builds a 28-byte RTCP sender report for a 90 kHz video stream.
pub fn rtcp_build_sr(
    sender: &RtpSender,
    now_us_unix: u64,
    now_ms_mono: u64,
    out: &mut [u8],
) -> Result<usize, RtpError> {
    rtcp_build_sr_clock(sender, 90_000, now_us_unix, now_ms_mono, out)
}

/// Last FIR sequence number seen, used to drop repeated FIR requests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RtcpFirState {
    /// Whether `last_seq` holds a value.
    pub has_seq: bool,
    /// Sequence number of the last accepted FIR.
    pub last_seq: u8,
}

/// What one compound RTCP packet asked for.
#[derive(Debug, Clone)]
pub struct RtcpEvents<'a> {
    /// A receiver report was present.
    pub got_rr: bool,
    /// A picture loss indication for the local SSRC was present.
    pub got_pli: bool,
    /// A new full intra request for the local SSRC was present.
    pub got_fir: bool,
    /// A generic NACK for the local SSRC was present.
    pub got_nack: bool,
    /// A transport-wide congestion control feedback was present.
    pub got_twcc: bool,
    /// Round-trip time from LSR / DLSR, 0 when not computed.
    pub rtt_ms: f64,
    /// NACKed sequence numbers; only the first `nack_seq_count` are valid.
    pub nack_seqs: [u16; MAX_NACK_SEQS],
    /// Number of valid entries in `nack_seqs`.
    pub nack_seq_count: usize,
    /// The last TWCC feedback packet, whole.
    pub twcc_pkt: Option<&'a [u8]>,
}

impl RtcpEvents<'_> {
    /// Events with nothing set.
    pub fn empty() -> Self {
        RtcpEvents {
            got_rr: false,
            got_pli: false,
            got_fir: false,
            got_nack: false,
            got_twcc: false,
            rtt_ms: 0.0,
            nack_seqs: [0; MAX_NACK_SEQS],
            nack_seq_count: 0,
            twcc_pkt: None,
        }
    }

    /// The valid NACKed sequence numbers.
    pub fn nacks(&self) -> &[u16] {
        &self.nack_seqs[..self.nack_seq_count]
    }
}

impl Default for RtcpEvents<'_> {
    fn default() -> Self {
        Self::empty()
    }
}

/// Parses a compound RTCP packet: RR (RTT), generic NACK, TWCC, PLI and FIR addressed
/// to `local_ssrc`. `fir_state`, when given, drops FIRs that repeat the last sequence number.
pub fn rtcp_parse_compound<'a>(
    pkt: &'a [u8],
    local_ssrc: u32,
    now_us_unix: u64,
    mut fir_state: Option<&mut RtcpFirState>,
) -> RtcpEvents<'a> {
    let mut ev = RtcpEvents::empty();
    let len = pkt.len();
    if len < 8 {
        return ev;
    }

    let mut off = 0usize;
    while off + 4 <= len {
        let v = pkt[off] >> 6;
        let fmt_rc = pkt[off] & 0x1F;
        let pt = pkt[off + 1];
        let words = rd_be16(&pkt[off + 2..]);
        let pkt_bytes = (words as usize + 1) * 4;
        if v != 2 || pkt_bytes > len - off {
            break;
        }
        let end = off + pkt_bytes;

        if pt == 201 && pkt_bytes >= 8 {
            // Receiver report.
            ev.got_rr = true;
            let mut rb_off = off + 8;
            let mut i = 0u8;
            while i < fmt_rc && rb_off + 24 <= end {
                let rb_ssrc = rd_be32(&pkt[rb_off..]);
                if rb_ssrc == local_ssrc {
                    let lsr = rd_be32(&pkt[rb_off + 16..]);
                    let dlsr = rd_be32(&pkt[rb_off + 20..]);
                    if lsr != 0 {
                        let sec = (now_us_unix / 1_000_000) + NTP_UNIX_EPOCH_DELTA;
                        let usec = now_us_unix % 1_000_000;
                        let now_ntp_mid =
                            (((sec & 0xFFFF) << 16) | (((usec << 16) / 1_000_000) & 0xFFFF)) as u32;
                        let rtt_fixed = now_ntp_mid.wrapping_sub(lsr).wrapping_sub(dlsr);
                        if rtt_fixed < 0x8000_0000 {
                            ev.rtt_ms = (rtt_fixed as f64 / 65536.0) * 1000.0;
                        }
                    }
                }
                i += 1;
                rb_off += 24;
            }
        } else if pt == 205 && pkt_bytes >= 12 {
            // Transport-layer feedback: FMT=1 generic NACK, FMT=15 TWCC.
            if fmt_rc == 1 && pkt_bytes >= 16 {
                let media_ssrc = rd_be32(&pkt[off + 8..]);
                if media_ssrc == local_ssrc {
                    ev.got_nack = true;
                    let mut fci = off + 12;
                    while fci + 4 <= end {
                        let pid = rd_be16(&pkt[fci..]);
                        let blp = rd_be16(&pkt[fci + 2..]);
                        if ev.nack_seq_count < MAX_NACK_SEQS {
                            ev.nack_seqs[ev.nack_seq_count] = pid;
                            ev.nack_seq_count += 1;
                        }
                        for bit in 0..16u16 {
                            if blp & (1u16 << bit) != 0 && ev.nack_seq_count < MAX_NACK_SEQS {
                                ev.nack_seqs[ev.nack_seq_count] =
                                    pid.wrapping_add(1).wrapping_add(bit);
                                ev.nack_seq_count += 1;
                            }
                        }
                        fci += 4;
                    }
                }
            } else if fmt_rc == 15 && pkt_bytes >= 20 {
                ev.got_twcc = true;
                ev.twcc_pkt = Some(&pkt[off..end]);
            }
        } else if pt == 206 && pkt_bytes >= 12 {
            // Payload-specific feedback: FMT=1 PLI, FMT=4 FIR.
            if fmt_rc == 1 {
                let media_ssrc = rd_be32(&pkt[off + 8..]);
                if media_ssrc == local_ssrc {
                    ev.got_pli = true;
                }
            } else if fmt_rc == 4 && pkt_bytes >= 20 {
                let mut fci = off + 12;
                while fci + 8 <= end {
                    let fci_ssrc = rd_be32(&pkt[fci..]);
                    if fci_ssrc == local_ssrc {
                        let fir_seq = pkt[fci + 4];
                        let is_new = match fir_state.as_deref() {
                            Some(st) => !st.has_seq || fir_seq != st.last_seq,
                            None => true,
                        };
                        if is_new {
                            ev.got_fir = true;
                            if let Some(st) = fir_state.as_deref_mut() {
                                st.has_seq = true;
                                st.last_seq = fir_seq;
                            }
                        }
                    }
                    fci += 8;
                }
            }
        }

        off += pkt_bytes;
    }
    ev
}
