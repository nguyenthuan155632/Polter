//! RTCP: sender reports and the compound feedback reader.

use crate::stream::{
    be16, be32, put_be16, put_be32, OutboundStream, MAX_NACK_SEQS, NTP_EPOCH_OFFSET,
};
use crate::RtpError;

/// Builds a 28-byte RTCP sender report, extrapolating the RTP timestamp to `mono_millis`
/// at `ticks_per_second` (RFC 3550 section 6.4.1).
pub fn write_sender_report_at_rate(
    sender: &OutboundStream,
    ticks_per_second: u32,
    unix_micros: u64,
    mono_millis: u64,
    out: &mut [u8],
) -> Result<usize, RtpError> {
    if out.len() < 28 || ticks_per_second == 0 {
        return Err(RtpError::InvalidInput);
    }
    let sec = (unix_micros / 1_000_000) + NTP_EPOCH_OFFSET;
    let usec = unix_micros % 1_000_000;
    let ntp_seconds = sec as u32;
    let ntp_fraction = ((usec << 32) / 1_000_000) as u32;
    let mut report_ticks = sender.last_ticks;
    if sender.last_ticks_millis > 0 && mono_millis > sender.last_ticks_millis {
        let elapsed = mono_millis - sender.last_ticks_millis;
        report_ticks = report_ticks
            .wrapping_add((elapsed.wrapping_mul(ticks_per_second as u64) / 1000) as u32);
    }

    out[0] = 0x80; // V=2, P=0, RC=0
    out[1] = 200; // PT=SR
    put_be16(&mut out[2..], 6); // length in 32-bit words minus one
    put_be32(&mut out[4..], sender.ssrc);
    put_be32(&mut out[8..], ntp_seconds);
    put_be32(&mut out[12..], ntp_fraction);
    put_be32(&mut out[16..], report_ticks);
    put_be32(&mut out[20..], sender.packet_count);
    put_be32(&mut out[24..], sender.octet_count);
    Ok(28)
}

/// Builds a 28-byte RTCP sender report for a 90 kHz video stream.
pub fn write_sender_report(
    sender: &OutboundStream,
    unix_micros: u64,
    mono_millis: u64,
    out: &mut [u8],
) -> Result<usize, RtpError> {
    write_sender_report_at_rate(sender, 90_000, unix_micros, mono_millis, out)
}

/// Last FIR sequence number seen, used to drop repeated FIR requests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FirTracker {
    /// Whether `last_command` holds a value.
    pub primed: bool,
    /// Sequence number of the last accepted FIR.
    pub last_command: u8,
}

/// What one compound RTCP packet asked for.
#[derive(Debug, Clone)]
pub struct RtcpDigest<'a> {
    /// A receiver report was present.
    pub saw_report: bool,
    /// A picture loss indication for the local SSRC was present.
    pub saw_pli: bool,
    /// A new full intra request for the local SSRC was present.
    pub saw_fir: bool,
    /// A generic NACK for the local SSRC was present.
    pub saw_nack: bool,
    /// A transport-wide congestion control feedback was present.
    pub saw_transport_cc: bool,
    /// Round-trip time from LSR / DLSR, 0 when not computed.
    pub round_trip_millis: f64,
    /// NACKed sequence numbers; only the first `nacked_len` are valid.
    pub nacked: [u16; MAX_NACK_SEQS],
    /// Number of valid entries in `nacked`.
    pub nacked_len: usize,
    /// The last TWCC feedback packet, whole.
    pub transport_cc: Option<&'a [u8]>,
}

impl RtcpDigest<'_> {
    /// Events with nothing set.
    pub fn empty() -> Self {
        RtcpDigest {
            saw_report: false,
            saw_pli: false,
            saw_fir: false,
            saw_nack: false,
            saw_transport_cc: false,
            round_trip_millis: 0.0,
            nacked: [0; MAX_NACK_SEQS],
            nacked_len: 0,
            transport_cc: None,
        }
    }

    /// The valid NACKed sequence numbers.
    pub fn nacks(&self) -> &[u16] {
        &self.nacked[..self.nacked_len]
    }
}

impl Default for RtcpDigest<'_> {
    fn default() -> Self {
        Self::empty()
    }
}

/// Parses a compound RTCP packet: RR (RTT), generic NACK, TWCC, PLI and FIR addressed
/// to `near_source_id`. `fir_state`, when given, drops FIRs that repeat the last sequence number.
pub fn read_compound<'a>(
    pkt: &'a [u8],
    near_source_id: u32,
    unix_micros: u64,
    mut fir_state: Option<&mut FirTracker>,
) -> RtcpDigest<'a> {
    let mut ev = RtcpDigest::empty();
    let len = pkt.len();
    if len < 8 {
        return ev;
    }

    let mut off = 0usize;
    while off + 4 <= len {
        let v = pkt[off] >> 6;
        let subtype = pkt[off] & 0x1F;
        let pt = pkt[off + 1];
        let words = be16(&pkt[off + 2..]);
        let datagram_bytes = (words as usize + 1) * 4;
        if v != 2 || datagram_bytes > len - off {
            break;
        }
        let end = off + datagram_bytes;

        if pt == 201 && datagram_bytes >= 8 {
            // Receiver report.
            ev.saw_report = true;
            let mut block_at = off + 8;
            let mut i = 0u8;
            while i < subtype && block_at + 24 <= end {
                let reported_source_id = be32(&pkt[block_at..]);
                if reported_source_id == near_source_id {
                    let lsr = be32(&pkt[block_at + 16..]);
                    let dlsr = be32(&pkt[block_at + 20..]);
                    if lsr != 0 {
                        let sec = (unix_micros / 1_000_000) + NTP_EPOCH_OFFSET;
                        let usec = unix_micros % 1_000_000;
                        let ntp_middle =
                            (((sec & 0xFFFF) << 16) | (((usec << 16) / 1_000_000) & 0xFFFF)) as u32;
                        let round_trip_q16 = ntp_middle.wrapping_sub(lsr).wrapping_sub(dlsr);
                        if round_trip_q16 < 0x8000_0000 {
                            ev.round_trip_millis = (round_trip_q16 as f64 / 65536.0) * 1000.0;
                        }
                    }
                }
                i += 1;
                block_at += 24;
            }
        } else if pt == 205 && datagram_bytes >= 12 {
            // Transport-layer feedback: FMT=1 generic NACK, FMT=15 TWCC.
            if subtype == 1 && datagram_bytes >= 16 {
                let subject_source_id = be32(&pkt[off + 8..]);
                if subject_source_id == near_source_id {
                    ev.saw_nack = true;
                    let mut fci = off + 12;
                    while fci + 4 <= end {
                        let pid = be16(&pkt[fci..]);
                        let blp = be16(&pkt[fci + 2..]);
                        if ev.nacked_len < MAX_NACK_SEQS {
                            ev.nacked[ev.nacked_len] = pid;
                            ev.nacked_len += 1;
                        }
                        for bit in 0..16u16 {
                            if blp & (1u16 << bit) != 0 && ev.nacked_len < MAX_NACK_SEQS {
                                ev.nacked[ev.nacked_len] = pid.wrapping_add(1).wrapping_add(bit);
                                ev.nacked_len += 1;
                            }
                        }
                        fci += 4;
                    }
                }
            } else if subtype == 15 && datagram_bytes >= 20 {
                ev.saw_transport_cc = true;
                ev.transport_cc = Some(&pkt[off..end]);
            }
        } else if pt == 206 && datagram_bytes >= 12 {
            // Payload-specific feedback: FMT=1 PLI, FMT=4 FIR.
            if subtype == 1 {
                let subject_source_id = be32(&pkt[off + 8..]);
                if subject_source_id == near_source_id {
                    ev.saw_pli = true;
                }
            } else if subtype == 4 && datagram_bytes >= 20 {
                let mut fci = off + 12;
                while fci + 8 <= end {
                    let target_source_id = be32(&pkt[fci..]);
                    if target_source_id == near_source_id {
                        let command_seqno = pkt[fci + 4];
                        let is_new = match fir_state.as_deref() {
                            Some(st) => !st.primed || command_seqno != st.last_command,
                            None => true,
                        };
                        if is_new {
                            ev.saw_fir = true;
                            if let Some(st) = fir_state.as_deref_mut() {
                                st.primed = true;
                                st.last_command = command_seqno;
                            }
                        }
                    }
                    fci += 8;
                }
            }
        }

        off += datagram_bytes;
    }
    ev
}
