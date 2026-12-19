//! Transport-wide congestion control feedback (RTCP PT 205, FMT 15): validation of a report
//! and its application to the estimator.

use crate::send_log::SendLog;
use crate::{bounded_rate, lower_of, Bwe, BweError, LOG_SLOTS};

fn be16_at(p: &[u8], off: usize) -> u16 {
    ((p[off] as u16) << 8) | (p[off + 1] as u16)
}

/// The fixed fields of a validated report.
struct Report {
    /// Sequence number of the first status.
    first_seqno: u16,
    /// Number of packet statuses.
    status_count: u16,
    /// 24-bit reference time, in 64 ms units.
    raw_reference: u32,
    /// Offset of the first receive delta.
    deltas_at: usize,
}

/// Checks a report and expands its status chunks into `statuses`, one symbol per packet
/// (0 lost, 1 small delta, 2 large delta, 3 received without delta).
fn parse_report(pkt: &[u8], statuses: &mut [u8; LOG_SLOTS as usize]) -> Result<Report, BweError> {
    let len = pkt.len();
    if len < 20 {
        return Err(BweError::TooShort);
    }
    let v = pkt[0] >> 6;
    let pad = (pkt[0] >> 5) & 1;
    let fmt = pkt[0] & 0x1F;
    let pt = pkt[1];
    if v != 2 || pt != 205 || fmt != 15 {
        return Err(BweError::NotTwcc);
    }

    let mut body_end = len;
    if pad != 0 {
        let padding = pkt[len - 1];
        if padding == 0 || (padding as usize) > len - 20 {
            return Err(BweError::BadPadding);
        }
        body_end = len - padding as usize;
    }

    let first_seqno = be16_at(pkt, 12);
    let status_count = be16_at(pkt, 14);
    if status_count == 0 || status_count as u32 > LOG_SLOTS {
        return Err(BweError::BadStatusCount);
    }

    // Every status chunk and the delta byte budget are checked here, so a report that is
    // accepted can be applied without further bounds failures.
    let mut decoded: u16 = 0;
    let mut off: usize = 20;
    let mut delta_bytes_due: usize = 0;

    while decoded < status_count {
        if off + 2 > body_end {
            return Err(BweError::Truncated);
        }
        let chunk = be16_at(pkt, off);
        off += 2;

        if (chunk & 0x8000) == 0 {
            // Run-length chunk.
            let sym = ((chunk >> 13) & 0x03) as u8;
            let mut run = chunk & 0x1FFF;
            if run == 0 {
                return Err(BweError::ZeroRun);
            }
            let rem = status_count - decoded;
            if run > rem {
                run = rem;
            }
            for _ in 0..run {
                statuses[decoded as usize] = sym;
                decoded += 1;
            }
            if sym == 1 {
                delta_bytes_due += run as usize;
            } else if sym == 2 {
                delta_bytes_due += run as usize * 2;
            }
        } else if (chunk & 0x4000) == 0 {
            // Status vector chunk: 14 one-bit symbols.
            let mut bit: i32 = 13;
            while bit >= 0 && decoded < status_count {
                let sym = ((chunk >> bit) & 1) as u8;
                statuses[decoded as usize] = sym;
                decoded += 1;
                if sym == 1 {
                    delta_bytes_due += 1;
                }
                bit -= 1;
            }
        } else {
            // Status vector chunk: 7 two-bit symbols.
            let mut shift: i32 = 12;
            while shift >= 0 && decoded < status_count {
                let sym = ((chunk >> shift) & 0x03) as u8;
                statuses[decoded as usize] = sym;
                decoded += 1;
                if sym == 1 {
                    delta_bytes_due += 1;
                } else if sym == 2 {
                    delta_bytes_due += 2;
                }
                shift -= 2;
            }
        }
    }

    if delta_bytes_due > body_end - off {
        return Err(BweError::Truncated);
    }

    Ok(Report {
        first_seqno,
        status_count,
        raw_reference: ((pkt[16] as u32) << 16) | ((pkt[17] as u32) << 8) | (pkt[18] as u32),
        deltas_at: off,
    })
}

/// Unwraps the 24-bit reference time of successive reports into a running microsecond base.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReferenceClock {
    /// A reference time has been seen.
    pub started: bool,
    /// Last 24-bit reference time (64 ms units).
    pub last_raw: i32,
    /// Unwrapped base in microseconds, relative to the first report.
    pub base_micros: i64,
}

impl ReferenceClock {
    /// Takes the reference time of the next report and returns the base its deltas add to.
    fn advance(&mut self, raw_reference: u32) -> i64 {
        if !self.started {
            self.started = true;
            self.last_raw = raw_reference as i32;
            self.base_micros = 0;
        } else {
            let wrapped_step = raw_reference.wrapping_sub(self.last_raw as u32) & 0xFF_FFFF;
            let signed_step = if wrapped_step & 0x80_0000 != 0 {
                (wrapped_step | 0xFF00_0000) as i32
            } else {
                wrapped_step as i32
            };
            self.base_micros = self
                .base_micros
                .wrapping_add((signed_step as i64).wrapping_mul(64000));
            self.last_raw = raw_reference as i32;
        }

        self.base_micros
    }
}

impl Bwe {
    /// Processes an RTCP transport-wide feedback packet (PT 205, FMT 15) received at
    /// `now_micros`.
    ///
    /// Returns `Ok(Some(bps))` when the encoder should be told the new target, `Ok(None)` when
    /// not, and an error (with no state change) on a malformed packet.
    pub fn on_twcc_feedback(
        &mut self,
        pkt: &[u8],
        now_micros: i64,
    ) -> Result<Option<u32>, BweError> {
        let mut statuses = [0u8; LOG_SLOTS as usize];
        let report = parse_report(pkt, &mut statuses)?;
        let mut off = report.deltas_at;

        // Decode receive deltas and feed the delay, delivery and loss estimators.
        let mut running_micros = self.clock.advance(report.raw_reference);
        let mut latest_transit_micros: i64 = 0;
        let mut transit_seen = false;
        let mut newest_send_micros: i64 = 0;
        let mut send_seen = false;
        let mut delivered_bytes: u32 = 0;
        let mut arrived: u32 = 0;
        let mut missing: u32 = 0;

        for i in 0..report.status_count {
            let st = statuses[i as usize];
            let mut arrival_micros: i64 = 0;
            if st == 1 {
                let d = pkt[off];
                off += 1;
                running_micros = running_micros.wrapping_add(d as i64 * 250);
                arrival_micros = running_micros;
            } else if st == 2 {
                let d = be16_at(pkt, off) as i16;
                off += 2;
                running_micros = running_micros.wrapping_add(d as i64 * 250);
                arrival_micros = running_micros;
            }

            let seq = report.first_seqno.wrapping_add(i);
            let idx = SendLog::slot_of(seq);
            let sent = self.log.slots[idx];
            if !sent.valid || sent.seqno != seq {
                if sent.valid
                    && self.log.any_sent
                    && self.log.within_reach(seq)
                    && !self.log.is_counted(seq)
                {
                    self.log.mark_counted(seq);
                    if st == 0 {
                        missing = missing.wrapping_add(1);
                    } else {
                        arrived = arrived.wrapping_add(1);
                    }
                }
                continue;
            }

            if st == 1 || st == 2 {
                if sent.reported != 2 {
                    self.log.slots[idx].reported = 2;
                    self.log.mark_counted(seq);
                    if !sent.is_padding {
                        delivered_bytes = delivered_bytes.wrapping_add(sent.wire_bytes as u32);
                        arrived = arrived.wrapping_add(1);
                    }
                    let transit_micros = arrival_micros.wrapping_sub(sent.sent_micros);
                    latest_transit_micros = transit_micros;
                    transit_seen = true;
                    if !send_seen || sent.sent_micros > newest_send_micros {
                        newest_send_micros = sent.sent_micros;
                        send_seen = true;
                    }
                    self.detector.add_packet(sent.sent_micros, arrival_micros);
                    self.note_cluster_report(
                        seq,
                        sent.wire_bytes,
                        sent.reported == 1,
                        Some(Some(arrival_micros)),
                    );
                }
            } else if st == 3 {
                // Received without a delta: counted as received and acknowledged.
                if sent.reported != 2 {
                    self.log.slots[idx].reported = 2;
                    self.log.mark_counted(seq);
                    if !sent.is_padding {
                        delivered_bytes = delivered_bytes.wrapping_add(sent.wire_bytes as u32);
                        arrived = arrived.wrapping_add(1);
                    }
                    self.note_cluster_report(seq, sent.wire_bytes, sent.reported == 1, Some(None));
                }
            } else if sent.reported == 0 {
                self.log.slots[idx].reported = 1;
                self.log.mark_counted(seq);
                if !sent.is_padding {
                    missing = missing.wrapping_add(1);
                }
                self.note_cluster_report(seq, sent.wire_bytes, false, None);
            }
        }

        if transit_seen {
            self.queue.track(now_micros, latest_transit_micros);
        }
        if send_seen {
            self.newest_acked_send_micros = newest_send_micros;
            self.has_acked_send = true;
        }
        self.note_delivered(now_micros, delivered_bytes);
        self.steer_delay_rate(now_micros);
        self.steer_loss_rate(now_micros, arrived, missing);
        self.settle_probe(now_micros);

        Ok(self.settle(now_micros))
    }

    /// Combines the delay- and loss-based rates into the allowed rate, squeezing it further
    /// while a standing queue has to drain, and decides whether the caller is told.
    fn settle(&mut self, now_micros: i64) -> Option<u32> {
        let mut combined = lower_of(self.delay_based_bps, self.loss_based_bps);
        let queue_stuck_high =
            self.queue.is_live(now_micros) && self.queue.high_for_a_second(now_micros);
        if !self.is_app_idle()
            && (!self.is_semi_idle_healthy() || queue_stuck_high)
            && self.cut_recently
            && now_micros.wrapping_sub(self.queue.shifted_micros) < 500_000
            && (self.queue.delay_millis > 130.0 || self.is_severe_mismatch())
        {
            let squeeze = if self.queue.delay_millis > 150.0 {
                0.35
            } else {
                0.55
            };
            let mut squeeze_basis = if self.delivered_bps > 0.0 {
                self.delivered_bps
            } else {
                combined as f64
            };
            if self.delivered_fast_bps > 0.0
                && self.delivered_fast_bps < squeeze_basis
                && self.outgoing_bps >= 2_500_000.0
                && self.delivered_fast_bps < 0.38 * self.outgoing_bps
            {
                squeeze_basis = self.delivered_fast_bps;
            }
            let mut squeezed_bps =
                bounded_rate(squeeze_basis * squeeze, self.floor_bps, self.ceiling_bps);
            let squeeze_floor = bounded_rate(
                0.55 * (self.delay_based_bps as f64),
                self.floor_bps,
                self.ceiling_bps,
            );
            if squeezed_bps < squeeze_floor {
                squeezed_bps = squeeze_floor;
            }
            if squeezed_bps < combined {
                combined = squeezed_bps;
            }
        }
        self.allowed_bps = bounded_rate(combined as f64, self.floor_bps, self.ceiling_bps);

        // Notify when the target moves by 5% or more, or every 200 ms while it differs.
        let prev = self.announced_bps;
        let diff = self.allowed_bps.abs_diff(prev);
        let significant = prev == 0 || diff.wrapping_mul(20) >= prev;
        let periodic = self.allowed_bps != prev
            && (self.announced_micros == 0
                || now_micros.wrapping_sub(self.announced_micros) >= 200_000);

        if significant || periodic {
            self.announced_bps = self.allowed_bps;
            self.announced_micros = now_micros;
            return Some(self.allowed_bps);
        }
        None
    }
}
