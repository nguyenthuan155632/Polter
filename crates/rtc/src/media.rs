//! Media path of the I/O thread: RTCP sender reports, RTCP feedback (RR, PLI, FIR, NACK,
//! TWCC), RTX retransmission, the priority audio ring, the paced TX slab drain and bandwidth
//! probe padding.

use std::sync::atomic::Ordering;

use polter_bwe::{BwUsage, RatePhase};
use polter_rtp::{
    read_compound, strip_red, write_padding_packet, write_repair_packet, write_sender_report,
    write_sender_report_at_rate, write_ulpfec, SlabSlot, MAX_PADDING_LEN, SLAB_SLOT_SIZE,
    ULPFEC_MAX_MEDIA,
};

use crate::fec::Protection;
use crate::internal::{
    lock, FecIo, HistorySlot, Inner, Io, SealedSlot, AUDIO_RING_MASK, AUDIO_SLOT_MAX, FEC_PLAN_LEN,
    HISTORY_MASK,
};
use crate::platform::{now_micros, now_millis, unix_micros, EAGAIN, EINTR, ENOBUFS};

/// 4-byte aligned scratch buffer for in-place SRTP.
#[repr(C, align(4))]
struct Aligned<const N: usize>([u8; N]);

/// Sends a video SR (90 kHz) and an audio SR (48 kHz) when those streams have sent packets;
/// returns how many were sent.
pub(crate) fn maybe_send_rtcp_sr(inner: &Inner, io: &mut Io) -> i32 {
    if !inner.connected.load(Ordering::Acquire) {
        return 0;
    }
    let Some(remote) = io.peer else {
        return 0;
    };
    let Some(srtp) = inner.load_srtp() else {
        return 0;
    };

    let mut reports = 0;
    let mut video_report = Aligned([0u8; 128]);
    let mut video_report_len = 0usize;

    {
        let sender = lock(&inner.video_out);
        if sender.packet_count > 0 {
            video_report_len =
                write_sender_report(&sender, unix_micros(), now_millis(), &mut video_report.0)
                    .unwrap_or(0);
        }
    }

    if video_report_len > 0 {
        if let Ok(n) = srtp.protect_rtcp(&mut video_report.0, video_report_len) {
            let _ = inner.sock.send_to(&video_report.0[..n], remote);
            lock(&inner.counters).sr_count += 1;
            reports += 1;
        }
    }

    // Audio SR (48 kHz clock), independent of video.
    if io.audio_out.packet_count > 0 {
        let mut audio_report = Aligned([0u8; 128]);
        let audio_report_len = write_sender_report_at_rate(
            &io.audio_out,
            48000,
            unix_micros(),
            now_millis(),
            &mut audio_report.0,
        )
        .unwrap_or(0);
        if audio_report_len > 0 {
            if let Ok(n) = srtp.protect_rtcp(&mut audio_report.0, audio_report_len) {
                let _ = inner.sock.send_to(&audio_report.0[..n], remote);
                lock(&inner.counters).sr_count += 1;
                reports += 1;
            }
        }
    }

    reports
}

fn congested_now(io: &Io) -> bool {
    io.bwe.detector.verdict == BwUsage::Overuse || io.bwe.phase == RatePhase::Decrease
}

/// Pacing rate (bps) and token-bucket depth (bytes) for the current congestion state.
fn pacer_shape(io: &Io) -> (f64, f64) {
    let goal_bps = f64::from(if io.bwe.allowed_bps > 0 {
        io.bwe.allowed_bps
    } else {
        4_000_000
    });
    let congested_now = congested_now(io);
    let pace_gain = if congested_now {
        1.25
    } else if io.bwe.cut_recently {
        1.75
    } else {
        2.5
    };
    let pace_floor = if congested_now {
        1_000_000.0
    } else if io.bwe.cut_recently {
        1_500_000.0
    } else {
        2_500_000.0
    };
    let mut pace_bps = goal_bps * pace_gain;
    if pace_bps < pace_floor {
        pace_bps = pace_floor;
    }
    let mut depth;
    if congested_now {
        let mut depth_floor = (goal_bps / 8.0) * 0.060;
        depth_floor = depth_floor.clamp(8192.0, 24576.0);
        depth = (pace_bps / 8.0) * 0.015;
        if depth < depth_floor {
            depth = depth_floor;
        }
    } else if !io.bwe.cut_recently {
        let lan_floor = if io.path_rtt_millis < 15.0 {
            262144.0
        } else {
            8192.0
        };
        depth = (pace_bps / 8.0) * 0.040;
        if depth < lan_floor {
            depth = lan_floor;
        }
        if io.path_rtt_millis >= 15.0 && depth > 12288.0 {
            depth = 12288.0;
        }
    } else {
        let mut depth_floor = (goal_bps / 8.0) * 0.060;
        depth_floor = depth_floor.clamp(12288.0, 65536.0);
        depth = (pace_bps / 8.0) * 0.040;
        if depth < depth_floor {
            depth = depth_floor;
        }
        if io.path_rtt_millis >= 15.0 && depth > 12288.0 {
            depth = 12288.0;
        }
    }
    (pace_bps, depth)
}

/// Adds the tokens earned since the last refill (at most 50 ms worth, capped at the bucket
/// depth); returns (pacing bps, bucket depth).
fn refill_pacer(io: &mut Io) -> (f64, f64) {
    let (pace_bps, depth) = pacer_shape(io);
    io.pacer.refill(now_micros(), pace_bps, depth);
    (pace_bps, depth)
}

/// Retransmits NACKed packets from the history as RFC 4588 RTX, within a retransmission
/// budget; asks for a keyframe when a NACKed packet is gone from the history.
fn resend_nacked(inner: &Inner, io: &mut Io, seqs: &[u16]) {
    if io.repair_type() == 0 || !inner.connected.load(Ordering::Acquire) {
        return;
    }
    let Some(remote) = io.peer else {
        return;
    };
    let Some(srtp) = inner.load_srtp() else {
        return;
    };

    let _ = refill_pacer(io);

    let congested = congested_now(io) || io.bwe.queue.delay_millis >= 40.0;
    let rtt_guess = if io.path_rtt_millis > 0.0 {
        io.path_rtt_millis
    } else {
        20.0
    };
    let queue_guess = if io.bwe.queue.delay_millis > 0.0 {
        io.bwe.queue.delay_millis
    } else {
        0.0
    };
    let mut repair_gap_millis = (rtt_guess + 0.25 * queue_guess + 5.0) as u64;
    repair_gap_millis = repair_gap_millis.clamp(25, 120);
    let repair_depth = if congested { 16384.0 } else { 49152.0 };
    let repair_floor = -repair_depth;
    let repair_cap: u64 = if congested { 24 } else { 48 };

    let now = now_millis();
    let mut repaired = 0u64;
    let mut repaired_bytes = 0u64;
    let mut missing_from_history = false;
    let mut repair_buf = Aligned([0u8; SLAB_SLOT_SIZE]);
    let repair_type = io.repair_type();

    for &orig_seq in seqs {
        if io.pacer.tokens <= repair_floor {
            break;
        }
        let entry = &mut io.history[usize::from(orig_seq) & HISTORY_MASK];
        if !entry.valid || entry.seq != orig_seq {
            missing_from_history = true;
            continue;
        }
        if now < entry.send_millis || (now - entry.send_millis) > 2000 {
            missing_from_history = true;
            continue;
        }
        if entry.repaired_millis > 0
            && now >= entry.repaired_millis
            && (now - entry.repaired_millis) < repair_gap_millis
        {
            continue;
        }

        let stamps_transport_cc = entry.transport_cc_at >= 16
            && usize::from(entry.transport_cc_at) + 2 <= usize::from(entry.preamble_len);
        let transport_next = io.transport_seqno;
        let repair_next = io.repair_seqno;

        let wire_len = match write_repair_packet(
            &entry.data,
            usize::from(entry.preamble_len),
            usize::from(entry.content_len),
            repair_type,
            inner.repair_source_id,
            repair_next,
            entry.transport_cc_at,
            if stamps_transport_cc {
                transport_next
            } else {
                0
            },
            &mut repair_buf.0[..SLAB_SLOT_SIZE - 32],
        ) {
            Ok(n) if n > 0 => n,
            _ => continue,
        };

        let wire_len = match srtp.protect_rtp(&mut repair_buf.0, wire_len) {
            Ok(n) if n > 0 => n,
            _ => continue,
        };
        io.repair_seqno = repair_next.wrapping_add(1);

        if let Ok(sent) = inner.sock.send_to(&repair_buf.0[..wire_len], remote) {
            if sent > 0 {
                if stamps_transport_cc {
                    io.transport_seqno = transport_next.wrapping_add(1);
                    io.bwe
                        .on_packet_sent(transport_next, now_micros() as i64, sent as u16, true);
                }
                io.pacer.tokens -= sent as f64;
                io.history[usize::from(orig_seq) & HISTORY_MASK].repaired_millis = now;
                repaired += 1;
                repaired_bytes += sent as u64;
                if repaired >= repair_cap {
                    break;
                }
            }
        }
    }

    if repaired > 0 {
        let mut st = lock(&inner.counters);
        st.repair_count += repaired;
        st.repair_bytes += repaired_bytes;
        st.packet_count += repaired;
        st.wire_bytes += repaired_bytes;
    }
    if missing_from_history {
        inner.fire_request_keyframe();
    }
}

/// Unprotects and handles one SRTCP packet (`inbox` is the received datagram).
pub(crate) fn handle_rtcp_packet(inner: &Inner, io: &mut Io, inbox: &mut [u8]) {
    let Some(srtp) = inner.load_srtp() else {
        return;
    };
    let Ok(rtcp_len) = srtp.unprotect_rtcp(inbox) else {
        return;
    };
    let ev = read_compound(
        &inbox[..rtcp_len],
        inner.video_source_id,
        unix_micros(),
        Some(&mut io.fir_tracker),
    );
    if ev.saw_report || ev.saw_pli || ev.saw_fir || ev.saw_nack {
        {
            let mut st = lock(&inner.counters);
            if ev.saw_report {
                st.rr_count += 1;
                if ev.round_trip_millis > 0.0 {
                    st.round_trip_millis = ev.round_trip_millis;
                    io.path_rtt_millis = ev.round_trip_millis;
                }
            }
            if ev.saw_pli {
                st.pli_seen += 1;
            }
            if ev.saw_fir {
                st.fir_seen += 1;
            }
            if ev.saw_nack {
                st.nack_seen += 1;
            }
        }
        if ev.saw_report && ev.round_trip_millis > 0.0 {
            lock(&inner.video_out).update_playout_delay(ev.round_trip_millis);
            io.bwe.on_rtt(ev.round_trip_millis, now_micros() as i64);
        }
    }
    if ev.saw_nack && ev.nacked_len > 0 {
        resend_nacked(inner, io, ev.nacks());
    }
    if ev.saw_transport_cc {
        if let Some(twcc) = ev.transport_cc.filter(|p| p.len() >= 20) {
            if let Ok(notify) = io.bwe.on_twcc_feedback(twcc, now_micros() as i64) {
                {
                    let mut st = lock(&inner.counters);
                    st.estimate_bps = io.bwe.allowed_bps;
                    st.encoder_bps = io.bwe.allowed_bps;
                }
                let fec_changed = steer_fec(inner, io);
                if let Some(new_bps) = notify {
                    inner.fire_target_bitrate(new_bps);
                } else if fec_changed {
                    // The encoder target leaves room for the new FEC share.
                    inner.fire_target_bitrate(io.bwe.allowed_bps);
                }
            }
        }
    }
    if ev.saw_pli || ev.saw_fir {
        inner.fire_request_keyframe();
    }
}

/// Sends every queued Opus packet as SRTP, ahead of the paced video.
pub(crate) fn drain_audio_ring(inner: &Inner, io: &mut Io) {
    let mut tail = inner.opus_tail.load(Ordering::Relaxed);
    let head = inner.opus_head.load(Ordering::Acquire);
    if tail == head {
        return;
    }

    let remote = match io.peer {
        Some(r) if inner.connected.load(Ordering::Acquire) => r,
        _ => {
            inner.opus_tail.store(head, Ordering::Release);
            return;
        }
    };

    let Some(srtp) = inner.load_srtp() else {
        return;
    };

    let apt = inner.audio_payload_type.load(Ordering::Acquire);
    if apt == 0 {
        inner.opus_tail.store(head, Ordering::Release);
        return;
    }
    io.audio_out.pt = apt;

    let mut pkt = Aligned([0u8; AUDIO_SLOT_MAX + 32]);
    let mut delivered = 0u64;
    let mut delivered_bytes = 0u64;
    let now = now_millis();

    while tail != head {
        {
            let slot = lock(&inner.opus_ring[(tail & AUDIO_RING_MASK) as usize]);
            let opus_size = usize::from(slot.len);
            let rtp_ticks = slot.rtp_ticks;
            if opus_size > 0 && opus_size <= AUDIO_SLOT_MAX - 32 {
                let marker = io.audio_out.packet_count == 0;
                let seq = io.audio_out.seq;
                io.audio_out.seq = seq.wrapping_add(1);
                let p = &mut pkt.0;
                p[0] = 0x80; // V=2, P=0, X=0, CC=0
                p[1] = (if marker { 0x80 } else { 0x00 }) | (apt & 0x7F);
                p[2..4].copy_from_slice(&seq.to_be_bytes());
                p[4..8].copy_from_slice(&rtp_ticks.to_be_bytes());
                p[8..12].copy_from_slice(&inner.audio_source_id.to_be_bytes());
                p[12..12 + opus_size].copy_from_slice(&slot.data[..opus_size]);

                if let Ok(wire_len) = srtp.protect_rtp(p, 12 + opus_size) {
                    if wire_len > 0 {
                        if let Ok(sent) = inner.sock.send_to(&p[..wire_len], remote) {
                            if sent > 0 {
                                let s = &mut io.audio_out;
                                s.packet_count = s.packet_count.wrapping_add(1);
                                s.octet_count = s.octet_count.wrapping_add(opus_size as u32);
                                s.last_ticks = rtp_ticks;
                                s.last_ticks_millis = now;
                                delivered += 1;
                                delivered_bytes += sent as u64;
                            }
                        }
                    }
                }
            }
        }
        tail = tail.wrapping_add(1);
        inner.opus_tail.store(tail, Ordering::Release);
    }

    if delivered > 0 {
        let mut st = lock(&inner.counters);
        st.opus_count += delivered;
        st.opus_bytes += delivered_bytes;
    }
}

fn frame_ticks_of(hdr: &[u8]) -> u32 {
    u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]])
}

/// Applies pending bitrate limits, then sends the queued video packets as SRTP under the
/// pacer. Returns 0 when drained (or not connected), 1 when the socket would block, 2 on
/// ENOBUFS, 3 when the token bucket ran dry.
pub(crate) fn drain_tx_slab(inner: &Inner, io: &mut Io) -> i32 {
    if inner.limits_changed.swap(false, Ordering::AcqRel) {
        let min_bps = inner.lowest_bps.load(Ordering::Acquire);
        let max_bps = inner.highest_bps.load(Ordering::Acquire);
        let earlier_bps = io.bwe.allowed_bps;
        io.bwe.set_limits(min_bps, max_bps);
        {
            let mut st = lock(&inner.counters);
            st.estimate_bps = io.bwe.allowed_bps;
            st.encoder_bps = io.bwe.allowed_bps;
        }
        if io.bwe.allowed_bps != earlier_bps {
            io.bwe.announced_bps = io.bwe.allowed_bps;
            io.bwe.announced_micros = now_micros() as i64;
            inner.fire_target_bitrate(io.bwe.allowed_bps);
        }
    }

    io.pacer.wait_micros = 0;
    let slab = &inner.outbox;

    let remote = match io.peer {
        Some(r) if inner.connected.load(Ordering::Acquire) => r,
        _ => {
            while let Some(r) = slab.peek_slot() {
                slab.release_read(r);
            }
            io.sealed = None;
            io.in_frame = false;
            return 0;
        }
    };

    let Some(srtp) = inner.load_srtp() else {
        return 0;
    };

    let (pace_bps, depth) = refill_pacer(io);
    let start_us = now_micros();
    let congested_now = congested_now(io);
    let recovered = !io.bwe.cut_recently
        || (io.bwe.cut_micros > 0 && (start_us as i64) > io.bwe.cut_micros + 1_500_000);
    let quiet_lan = !congested_now
        && io.path_rtt_millis < 15.0
        && io.bwe.queue.delay_millis < 15.0
        && io.bwe.loss.ratio < 0.02
        && recovered;

    let mut backpressure = 0;
    let mut want_intra = false;
    let mut delivered = 0u64;
    let mut delivered_bytes = 0u64;
    let mut fec_sent = 0u64;
    let mut fec_sent_bytes = 0u64;

    while let Some(mut slot) = slab.peek_slot() {
        let idx = slot.idx();
        if io.pacer.tokens < 0.0 {
            if io.in_frame
                && (slot.len() < 12 || frame_ticks_of(&slot.slot().data) != io.frame_ticks)
            {
                io.in_frame = false;
            }
            if !io.in_frame {
                let now = now_millis();
                let stale_after = if congested_now { 120 } else { 180 };
                if now > slot.queued_millis() && (now - slot.queued_millis()) > stale_after {
                    let mut dropped = 0u64;
                    let mut cur = Some(slot);
                    while let Some(s) = cur {
                        slab.release_read(s);
                        io.sealed = None;
                        dropped += 1;
                        cur = slab.peek_slot();
                    }
                    io.in_frame = false;
                    io.pacer.tokens = depth;
                    slab.add_drops(dropped);
                    want_intra = true;
                    break;
                }
            }
            if !(quiet_lan && io.in_frame) {
                let shortfall = -io.pacer.tokens;
                let bytes_per_micro = (pace_bps / 8.0) / 1e6;
                let mut wait = if bytes_per_micro > 0.0 {
                    (shortfall / bytes_per_micro) as u64 + 1
                } else {
                    1000
                };
                wait = wait.clamp(50, 15000);
                io.pacer.wait_micros = wait;
                backpressure = 3;
                break;
            }
        }

        if !matches!(io.sealed, Some(s) if s.index == idx) {
            let s = slot.slot_mut();
            let clear_len = usize::from(s.len);
            let preamble_len = s.preamble_len;
            let cc_at = s.transport_cc_at;

            if !(12..=SLAB_SLOT_SIZE - 32).contains(&clear_len) {
                io.in_frame = false;
                slab.add_drops(1);
                slab.release_read(slot);
                continue;
            }

            // A slot reserved for an FEC packet gets its ULPFEC payload now, from the
            // protected packets as they went out.
            let mut is_fec = false;
            let mut clear_len = clear_len;
            if let Some(fec) = io.fec.as_mut() {
                if is_fec_slot(s, fec) {
                    match fill_fec_slot(s, fec, &io.history) {
                        Some(n) => {
                            clear_len = n;
                            is_fec = true;
                        }
                        None => {
                            slab.add_drops(1);
                            slab.release_read(slot);
                            continue;
                        }
                    }
                }
            }

            // Keep the unencrypted packet for NACK / RTX.
            let seq = u16::from_be_bytes([s.data[2], s.data[3]]);
            let hist = &mut io.history[usize::from(seq) & HISTORY_MASK];
            hist.seq = seq;
            hist.preamble_len = if preamble_len >= 12 {
                u16::from(preamble_len)
            } else {
                12
            };
            hist.content_len = if clear_len >= usize::from(hist.preamble_len) {
                (clear_len - usize::from(hist.preamble_len)) as u16
            } else {
                0
            };
            hist.transport_cc_at = cc_at;
            hist.send_millis = now_millis();
            hist.repaired_millis = 0;
            hist.data[..clear_len].copy_from_slice(&s.data[..clear_len]);
            hist.valid = true;

            // Stamp the wire-order TWCC sequence number before SRTP protect.
            let stamps_transport_cc = cc_at >= 16 && usize::from(cc_at) + 2 <= clear_len;
            let transport_next = io.transport_seqno;
            if stamps_transport_cc {
                let o = usize::from(cc_at);
                s.data[o..o + 2].copy_from_slice(&transport_next.to_be_bytes());
                if io.fec.is_some() {
                    // FEC protects the packet as sent, stamp included.
                    io.history[usize::from(seq) & HISTORY_MASK].data[o..o + 2]
                        .copy_from_slice(&transport_next.to_be_bytes());
                }
            }

            let sealed_len = match srtp.protect_rtp(&mut s.data, clear_len) {
                Ok(n) if n > 0 && n <= SLAB_SLOT_SIZE => n,
                _ => {
                    io.in_frame = false;
                    slab.add_drops(1);
                    slab.release_read(slot);
                    continue;
                }
            };
            if stamps_transport_cc {
                io.transport_seqno = transport_next.wrapping_add(1);
            }
            s.len = sealed_len as u16;
            io.sealed = Some(SealedSlot {
                index: idx,
                transport_seqno: stamps_transport_cc.then_some(transport_next),
                is_fec,
            });
        }

        let send_res = {
            let s = slot.slot();
            inner.sock.send_to(&s.data[..usize::from(s.len)], remote)
        };
        let sent = match send_res {
            Ok(n) => n,
            Err(e) => {
                let err = e.raw_os_error().unwrap_or(0);
                if err == EINTR {
                    continue;
                }
                if err == EAGAIN || err == ENOBUFS {
                    let out_of_buffers = err == ENOBUFS;
                    let now = now_millis();
                    if io.stalled_since_millis == 0 {
                        io.stalled_since_millis = now;
                    }
                    if now > io.stalled_since_millis && (now - io.stalled_since_millis) > 150 {
                        let mut dropped = 0u64;
                        let mut cur = Some(slot);
                        while let Some(s) = cur {
                            slab.release_read(s);
                            io.sealed = None;
                            dropped += 1;
                            cur = slab.peek_slot().filter(|n| {
                                now > n.queued_millis() && (now - n.queued_millis()) > 150
                            });
                        }
                        io.stalled_since_millis = 0;
                        io.in_frame = false;
                        slab.add_drops(dropped);
                        want_intra = true;
                        continue;
                    }
                    backpressure = if out_of_buffers { 2 } else { 1 };
                    break;
                }
                io.in_frame = false;
                slab.add_drops(1);
                io.sealed = None;
                slab.release_read(slot);
                continue;
            }
        };
        io.stalled_since_millis = 0;

        if let Some(seqno) = io.sealed.and_then(|s| s.transport_seqno) {
            io.bwe
                .on_packet_sent(seqno, now_micros() as i64, sent as u16, false);
        }
        if let Some(fec) = io.fec.as_mut() {
            let is_fec = io.sealed.is_some_and(|s| s.is_fec);
            fec.meter.on_sent(sent, is_fec);
            if is_fec {
                fec_sent += 1;
                fec_sent_bytes += sent as u64;
            }
        }
        // The 12-byte RTP header stays in the clear under SRTP; M=1 marks the frame end.
        let hdr = &slot.slot().data;
        io.last_media_seq = u16::from_be_bytes([hdr[2], hdr[3]]);
        io.sent_media = true;
        if (hdr[1] & 0x80) == 0 {
            io.in_frame = true;
            io.frame_ticks = frame_ticks_of(hdr);
        } else {
            io.in_frame = false;
        }
        io.pacer.tokens -= sent as f64;
        if io.pacer.tokens < -depth {
            io.pacer.tokens = -depth;
        }
        io.sealed = None;
        delivered += 1;
        delivered_bytes += sent as u64;
        slab.release_read(slot);
    }

    if delivered > 0 {
        let mut st = lock(&inner.counters);
        st.packet_count += delivered;
        st.wire_bytes += delivered_bytes;
        st.fec_count += fec_sent;
        st.fec_bytes += fec_sent_bytes;
    }

    if want_intra {
        inner.fire_request_keyframe();
    }

    // Probe padding only goes out once the queued media is gone.
    if backpressure == 0 && send_probe_padding(inner, io, &srtp, remote) {
        io.pacer.wait_micros = PROBE_TICK_MICROS;
        backpressure = 3;
    }

    backpressure
}

/// How often the I/O loop comes back while a probe cluster is sending.
const PROBE_TICK_MICROS: u64 = 1000;
/// Most padding packets sent in one pass of the I/O loop.
const PROBE_PACKETS_PER_PASS: u32 = 48;
/// Recent video packets probe padding may repeat.
const PADDING_SOURCE_SPAN: u16 = 16;
/// A video packet older than this is not repeated as padding.
const PADDING_SOURCE_MAX_AGE_MILLIS: u64 = 1000;

/// Sends the padding the estimator's prober asks for: RFC 4588 retransmissions of recent
/// video packets (which the viewer drops as duplicates) or, before any video went out,
/// padding-only packets on the retransmission stream. Each carries a transport-wide sequence
/// number and is entered in the estimator's send log. Returns true while a cluster is
/// sending, so the caller comes back within a millisecond.
fn send_probe_padding(
    inner: &Inner,
    io: &mut Io,
    srtp: &polter_srtp::Srtp,
    remote: std::net::SocketAddr,
) -> bool {
    let repair_type = io.repair_type();
    if repair_type == 0 {
        return false;
    }
    let mut padded = 0u64;
    let mut padded_bytes = 0u64;
    let mut buf = Aligned([0u8; SLAB_SLOT_SIZE]);
    let now = now_millis();
    while padded < u64::from(PROBE_PACKETS_PER_PASS) {
        let due = io.bwe.padding_due(now_micros() as i64);
        if due == 0 {
            break;
        }
        let transport_next = io.transport_seqno;
        let repair_next = io.repair_seqno;
        let mut wire_len = 0usize;

        if io.sent_media {
            for step in 0..PADDING_SOURCE_SPAN {
                let offset = io.padding_cursor.wrapping_add(step) % PADDING_SOURCE_SPAN;
                let seq = io.last_media_seq.wrapping_sub(offset);
                let entry = &io.history[usize::from(seq) & HISTORY_MASK];
                if !entry.valid
                    || entry.seq != seq
                    || now < entry.send_millis
                    || now - entry.send_millis > PADDING_SOURCE_MAX_AGE_MILLIS
                    || entry.transport_cc_at < 16
                    || usize::from(entry.transport_cc_at) + 2 > usize::from(entry.preamble_len)
                {
                    continue;
                }
                if let Ok(n) = write_repair_packet(
                    &entry.data,
                    usize::from(entry.preamble_len),
                    usize::from(entry.content_len),
                    repair_type,
                    inner.repair_source_id,
                    repair_next,
                    entry.transport_cc_at,
                    transport_next,
                    &mut buf.0[..SLAB_SLOT_SIZE - 32],
                ) {
                    io.padding_cursor = offset.wrapping_add(1);
                    wire_len = n;
                    break;
                }
            }
        }
        if wire_len == 0 {
            let padding_len = (due as usize).clamp(1, MAX_PADDING_LEN);
            match write_padding_packet(
                repair_type,
                inner.repair_source_id,
                repair_next,
                io.frame_ticks,
                io.offer.transport_cc_ext,
                transport_next,
                padding_len,
                &mut buf.0[..SLAB_SLOT_SIZE - 32],
            ) {
                Ok(n) => wire_len = n,
                Err(_) => break,
            }
        }

        let Ok(sealed_len) = srtp.protect_rtp(&mut buf.0, wire_len) else {
            break;
        };
        if sealed_len == 0 {
            break;
        }
        // A protected sequence number is never reused, sent or not.
        io.repair_seqno = repair_next.wrapping_add(1);
        match inner.sock.send_to(&buf.0[..sealed_len], remote) {
            Ok(sent) if sent > 0 => {
                io.transport_seqno = transport_next.wrapping_add(1);
                io.bwe
                    .on_padding_sent(transport_next, now_micros() as i64, sent as u16);
                padded += 1;
                padded_bytes += sent as u64;
            }
            // The socket pushes back: the cluster gets what it got.
            _ => break,
        }
    }
    if padded > 0 {
        let mut st = lock(&inner.counters);
        st.packet_count += padded;
        st.wire_bytes += padded_bytes;
    }
    io.bwe.is_probing()
}

/// Chooses the FEC protection from the estimator's latest loss figures and refreshes the
/// FEC share of the video bytes; returns true when the share moved enough that the encoder
/// target should follow.
fn steer_fec(inner: &Inner, io: &mut Io) -> bool {
    let Some(fec) = io.fec.as_mut() else {
        return false;
    };
    let now = now_micros() as i64;
    let protection = fec.controller.update(
        io.bwe.loss.ratio,
        io.path_rtt_millis,
        io.bwe.allowed_bps,
        io.bwe.floor_bps,
        now,
    );
    inner.fec_rates.store(protection.pack(), Ordering::Release);
    let share = fec.meter.refresh(now, protection == Protection::OFF);
    inner
        .fec_share_ppm
        .store((share.clamp(0.0, 1.0) * 1e6) as u32, Ordering::Release);
    let moved = (share - fec.announced_share).abs() >= 0.02
        || (share == 0.0) != (fec.announced_share == 0.0);
    if moved {
        fec.announced_share = share;
    }
    moved
}

/// True when the slot is a reserved FEC slot: RED payload type, ULPFEC block header.
fn is_fec_slot(s: &SlabSlot, fec: &FecIo) -> bool {
    let at = usize::from(s.preamble_len);
    usize::from(s.len) == at + 1 + FEC_PLAN_LEN
        && (s.data[1] & 0x7F) == fec.red_pt
        && s.data[at] == fec.ulpfec_pt
}

/// Writes the ULPFEC payload into a reserved FEC slot from the plan it carries and the
/// protected packets in the history; returns the packet length, or `None` when none of
/// them is there any more (or the packet would not fit).
fn fill_fec_slot(s: &mut SlabSlot, fec: &mut FecIo, history: &[HistorySlot]) -> Option<usize> {
    let at = usize::from(s.preamble_len) + 1;
    let seq_base = u16::from_be_bytes([s.data[at], s.data[at + 1]]);
    let media_count = usize::from(s.data[at + 2]).min(ULPFEC_MAX_MEDIA);
    let index = usize::from(s.data[at + 3]);
    let fec_count = usize::from(s.data[at + 4]);
    let mask = polter_rtp::interleaved_mask(media_count, index, fec_count);
    let mut lens = [0usize; ULPFEC_MAX_MEDIA];
    let mut found = 0usize;
    for i in 0..media_count {
        if (mask & (1u64 << i)) == 0 {
            continue;
        }
        let seq = seq_base.wrapping_add(i as u16);
        let h = &history[usize::from(seq) & HISTORY_MASK];
        // A packet the slab dropped never went out: leave it unprotected.
        if !h.valid || h.seq != seq {
            continue;
        }
        let len = usize::from(h.preamble_len) + usize::from(h.content_len);
        let Ok(n) = strip_red(
            &h.data[..len],
            usize::from(h.preamble_len),
            &mut fec.scratch[found],
        ) else {
            continue;
        };
        lens[found] = n;
        found += 1;
    }
    if found == 0 {
        return None;
    }
    let mut media: [&[u8]; ULPFEC_MAX_MEDIA] = [&[]; ULPFEC_MAX_MEDIA];
    for (k, m) in media.iter_mut().enumerate().take(found) {
        *m = &fec.scratch[k][..lens[k]];
    }
    let n = write_ulpfec(
        &media[..found],
        seq_base,
        &mut s.data[at..SLAB_SLOT_SIZE - 32],
    )
    .ok()?;
    Some(at + n)
}
