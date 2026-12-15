//! Media path of the I/O thread: RTCP sender reports, RTCP feedback (RR, PLI, FIR, NACK,
//! TWCC), RTX retransmission, the priority audio ring and the paced TX slab drain.

use std::sync::atomic::Ordering;

use polter_bwe::{BwUsage, RateState};
use polter_rtp::{
    rtcp_build_sr, rtcp_build_sr_clock, rtcp_parse_compound, rtp_build_rtx_packet, SLAB_SLOT_SIZE,
};

use crate::internal::{lock, Inner, Io, AUDIO_RING_MASK, AUDIO_SLOT_MAX, HISTORY_MASK};
use crate::platform::{now_ms, now_unix_us, now_us, EAGAIN, EINTR, ENOBUFS};

/// 4-byte aligned scratch buffer for in-place SRTP.
#[repr(C, align(4))]
struct Aligned<const N: usize>([u8; N]);

/// Sends a video SR (90 kHz) and an audio SR (48 kHz) when those streams have sent packets;
/// returns how many were sent.
pub(crate) fn maybe_send_rtcp_sr(inner: &Inner, io: &mut Io) -> i32 {
    if !inner.connected.load(Ordering::Acquire) {
        return 0;
    }
    let Some(remote) = io.remote_addr else {
        return 0;
    };
    let Some(srtp) = inner.load_srtp() else {
        return 0;
    };

    let mut sent_count = 0;
    let mut sr_buf = Aligned([0u8; 128]);
    let mut sr_len = 0usize;

    {
        let sender = lock(&inner.send_lock);
        if sender.packets_sent > 0 {
            sr_len = rtcp_build_sr(&sender, now_unix_us(), now_ms(), &mut sr_buf.0).unwrap_or(0);
        }
    }

    if sr_len > 0 {
        if let Ok(n) = srtp.protect_rtcp(&mut sr_buf.0, sr_len) {
            let _ = inner.sock.send_to(&sr_buf.0[..n], remote);
            lock(&inner.stats_lock).rtcp_sr_sent += 1;
            sent_count += 1;
        }
    }

    // Audio SR (48 kHz clock), independent of video.
    if io.audio_rtp_sender.packets_sent > 0 {
        let mut asr_buf = Aligned([0u8; 128]);
        let asr_len = rtcp_build_sr_clock(
            &io.audio_rtp_sender,
            48000,
            now_unix_us(),
            now_ms(),
            &mut asr_buf.0,
        )
        .unwrap_or(0);
        if asr_len > 0 {
            if let Ok(n) = srtp.protect_rtcp(&mut asr_buf.0, asr_len) {
                let _ = inner.sock.send_to(&asr_buf.0[..n], remote);
                lock(&inner.stats_lock).rtcp_sr_sent += 1;
                sent_count += 1;
            }
        }
    }

    sent_count
}

fn in_overuse(io: &Io) -> bool {
    io.bwe.bw_state == BwUsage::Overuse || io.bwe.rate_state == RateState::Decrease
}

/// Pacing rate (bps) and token-bucket depth (bytes) for the current congestion state.
fn compute_pacer_params(io: &Io) -> (f64, f64) {
    let target_bps = f64::from(if io.bwe.target_bps > 0 {
        io.bwe.target_bps
    } else {
        4_000_000
    });
    let in_overuse = in_overuse(io);
    let pacing_mult = if in_overuse {
        1.25
    } else if io.bwe.had_overuse {
        1.75
    } else {
        2.5
    };
    let pacing_floor = if in_overuse {
        1_000_000.0
    } else if io.bwe.had_overuse {
        1_500_000.0
    } else {
        2_500_000.0
    };
    let mut pacing_bps = target_bps * pacing_mult;
    if pacing_bps < pacing_floor {
        pacing_bps = pacing_floor;
    }
    let mut max_burst_bytes;
    if in_overuse {
        let mut floor_bytes = (target_bps / 8.0) * 0.060;
        floor_bytes = floor_bytes.clamp(8192.0, 24576.0);
        max_burst_bytes = (pacing_bps / 8.0) * 0.015;
        if max_burst_bytes < floor_bytes {
            max_burst_bytes = floor_bytes;
        }
    } else if !io.bwe.had_overuse {
        let clean_floor = if io.io_rtt_ms < 15.0 {
            262144.0
        } else {
            8192.0
        };
        max_burst_bytes = (pacing_bps / 8.0) * 0.040;
        if max_burst_bytes < clean_floor {
            max_burst_bytes = clean_floor;
        }
        if io.io_rtt_ms >= 15.0 && max_burst_bytes > 12288.0 {
            max_burst_bytes = 12288.0;
        }
    } else {
        let mut floor_bytes = (target_bps / 8.0) * 0.060;
        floor_bytes = floor_bytes.clamp(12288.0, 65536.0);
        max_burst_bytes = (pacing_bps / 8.0) * 0.040;
        if max_burst_bytes < floor_bytes {
            max_burst_bytes = floor_bytes;
        }
        if io.io_rtt_ms >= 15.0 && max_burst_bytes > 12288.0 {
            max_burst_bytes = 12288.0;
        }
    }
    (pacing_bps, max_burst_bytes)
}

/// Adds the tokens earned since the last refill (at most 50 ms worth, capped at the bucket
/// depth); returns (pacing bps, bucket depth).
fn refill_pacer_tokens(io: &mut Io) -> (f64, f64) {
    let (pacing_bps, max_burst_bytes) = compute_pacer_params(io);
    let now_us = now_us();
    if io.pacer_last_us == 0 {
        io.pacer_last_us = now_us;
        io.pacer_tokens_bytes = max_burst_bytes;
    }
    let mut dt_us = now_us.saturating_sub(io.pacer_last_us);
    if dt_us > 50000 {
        dt_us = 50000;
    }
    io.pacer_last_us = now_us;

    io.pacer_tokens_bytes += (pacing_bps / 8.0) * (dt_us as f64 / 1e6);
    if io.pacer_tokens_bytes > max_burst_bytes {
        io.pacer_tokens_bytes = max_burst_bytes;
    }
    (pacing_bps, max_burst_bytes)
}

/// Retransmits NACKed packets from the history as RFC 4588 RTX, within a retransmission
/// budget; asks for a keyframe when a NACKed packet is gone from the history.
fn handle_nack_retransmissions(inner: &Inner, io: &mut Io, seqs: &[u16]) {
    if io.offer.rtx_pt == 0 || !inner.connected.load(Ordering::Acquire) {
        return;
    }
    let Some(remote) = io.remote_addr else {
        return;
    };
    let Some(srtp) = inner.load_srtp() else {
        return;
    };

    let _ = refill_pacer_tokens(io);

    let congested = in_overuse(io) || io.bwe.qdelay_ms >= 40.0;
    let rtt_est = if io.io_rtt_ms > 0.0 {
        io.io_rtt_ms
    } else {
        20.0
    };
    let qd_est = if io.bwe.qdelay_ms > 0.0 {
        io.bwe.qdelay_ms
    } else {
        0.0
    };
    let mut rtx_cooldown_ms = (rtt_est + 0.25 * qd_est + 5.0) as u64;
    rtx_cooldown_ms = rtx_cooldown_ms.clamp(25, 120);
    let rtx_burst = if congested { 16384.0 } else { 49152.0 };
    let rtx_min_tokens = -rtx_burst;
    let rtx_max_pkts: u64 = if congested { 24 } else { 48 };

    let now_ms = now_ms();
    let mut rtx_pkts = 0u64;
    let mut rtx_bytes = 0u64;
    let mut missing_from_history = false;
    let mut rtx_buf = Aligned([0u8; SLAB_SLOT_SIZE]);
    let rtx_pt = io.offer.rtx_pt;

    for &orig_seq in seqs {
        if io.pacer_tokens_bytes <= rtx_min_tokens {
            break;
        }
        let entry = &mut io.rtp_history[usize::from(orig_seq) & HISTORY_MASK];
        if !entry.valid || entry.seq != orig_seq {
            missing_from_history = true;
            continue;
        }
        if now_ms < entry.send_ms || (now_ms - entry.send_ms) > 2000 {
            missing_from_history = true;
            continue;
        }
        if entry.last_rtx_ms > 0
            && now_ms >= entry.last_rtx_ms
            && (now_ms - entry.last_rtx_ms) < rtx_cooldown_ms
        {
            continue;
        }

        let has_twcc = entry.twcc_offset >= 16
            && usize::from(entry.twcc_offset) + 2 <= usize::from(entry.hdr_len);
        let cand_twcc_seq = io.twcc_seq;
        let cand_rtx_seq = io.rtx_seq;

        let pkt_len = match rtp_build_rtx_packet(
            &entry.data,
            usize::from(entry.hdr_len),
            usize::from(entry.payload_len),
            rtx_pt,
            inner.rtx_ssrc,
            cand_rtx_seq,
            entry.twcc_offset,
            if has_twcc { cand_twcc_seq } else { 0 },
            &mut rtx_buf.0[..SLAB_SLOT_SIZE - 32],
        ) {
            Ok(n) if n > 0 => n,
            _ => continue,
        };

        let pkt_len = match srtp.protect_rtp(&mut rtx_buf.0, pkt_len) {
            Ok(n) if n > 0 => n,
            _ => continue,
        };
        io.rtx_seq = cand_rtx_seq.wrapping_add(1);

        if let Ok(sent) = inner.sock.send_to(&rtx_buf.0[..pkt_len], remote) {
            if sent > 0 {
                if has_twcc {
                    io.twcc_seq = cand_twcc_seq.wrapping_add(1);
                    io.bwe
                        .on_packet_sent(cand_twcc_seq, now_us() as i64, sent as u16, true);
                }
                io.pacer_tokens_bytes -= sent as f64;
                io.rtp_history[usize::from(orig_seq) & HISTORY_MASK].last_rtx_ms = now_ms;
                rtx_pkts += 1;
                rtx_bytes += sent as u64;
                if rtx_pkts >= rtx_max_pkts {
                    break;
                }
            }
        }
    }

    if rtx_pkts > 0 {
        let mut st = lock(&inner.stats_lock);
        st.retransmitted_packets_sent += rtx_pkts;
        st.retransmitted_bytes_sent += rtx_bytes;
        st.packets_sent += rtx_pkts;
        st.bytes_sent += rtx_bytes;
    }
    if missing_from_history {
        inner.fire_request_keyframe();
    }
}

/// Unprotects and handles one SRTCP packet (`rx_buf` is the received datagram).
pub(crate) fn handle_rtcp_packet(inner: &Inner, io: &mut Io, rx_buf: &mut [u8]) {
    let Some(srtp) = inner.load_srtp() else {
        return;
    };
    let Ok(rtcp_len) = srtp.unprotect_rtcp(rx_buf) else {
        return;
    };
    let ev = rtcp_parse_compound(
        &rx_buf[..rtcp_len],
        inner.video_ssrc,
        now_unix_us(),
        Some(&mut io.fir_state),
    );
    if ev.got_rr || ev.got_pli || ev.got_fir || ev.got_nack {
        {
            let mut st = lock(&inner.stats_lock);
            if ev.got_rr {
                st.rtcp_rr_received += 1;
                if ev.rtt_ms > 0.0 {
                    st.rtt_ms = ev.rtt_ms;
                    io.io_rtt_ms = ev.rtt_ms;
                }
            }
            if ev.got_pli {
                st.pli_count += 1;
            }
            if ev.got_fir {
                st.fir_count += 1;
            }
            if ev.got_nack {
                st.nack_count += 1;
            }
        }
        if ev.got_rr && ev.rtt_ms > 0.0 {
            lock(&inner.send_lock).update_playout_delay(ev.rtt_ms);
            io.bwe.on_rtt(ev.rtt_ms, now_us() as i64);
        }
    }
    if ev.got_nack && ev.nack_seq_count > 0 {
        handle_nack_retransmissions(inner, io, ev.nacks());
    }
    if ev.got_twcc {
        if let Some(twcc) = ev.twcc_pkt.filter(|p| p.len() >= 20) {
            if let Ok(notify) = io.bwe.on_twcc_feedback(twcc, now_us() as i64) {
                {
                    let mut st = lock(&inner.stats_lock);
                    st.available_outgoing_bitrate_bps = io.bwe.target_bps;
                    st.target_bitrate_bps = io.bwe.target_bps;
                }
                if let Some(new_bps) = notify {
                    inner.fire_target_bitrate(new_bps);
                }
            }
        }
    }
    if ev.got_pli || ev.got_fir {
        inner.fire_request_keyframe();
    }
}

/// Sends every queued Opus packet as SRTP, ahead of the paced video.
pub(crate) fn drain_audio_ring(inner: &Inner, io: &mut Io) {
    let mut tail = inner.audio_tail.load(Ordering::Relaxed);
    let head = inner.audio_head.load(Ordering::Acquire);
    if tail == head {
        return;
    }

    let remote = match io.remote_addr {
        Some(r) if inner.connected.load(Ordering::Acquire) => r,
        _ => {
            inner.audio_tail.store(head, Ordering::Release);
            return;
        }
    };

    let Some(srtp) = inner.load_srtp() else {
        return;
    };

    let apt = inner.audio_pt.load(Ordering::Acquire);
    if apt == 0 {
        inner.audio_tail.store(head, Ordering::Release);
        return;
    }
    io.audio_rtp_sender.pt = apt;

    let mut pkt = Aligned([0u8; AUDIO_SLOT_MAX + 32]);
    let mut sent_pkts = 0u64;
    let mut sent_bytes = 0u64;
    let now_ms = now_ms();

    while tail != head {
        {
            let slot = lock(&inner.audio_ring[(tail & AUDIO_RING_MASK) as usize]);
            let pay_len = usize::from(slot.len);
            let rtp_ts = slot.rtp_ts;
            if pay_len > 0 && pay_len <= AUDIO_SLOT_MAX - 32 {
                let marker = io.audio_rtp_sender.packets_sent == 0;
                let seq = io.audio_rtp_sender.seq;
                io.audio_rtp_sender.seq = seq.wrapping_add(1);
                let p = &mut pkt.0;
                p[0] = 0x80; // V=2, P=0, X=0, CC=0
                p[1] = (if marker { 0x80 } else { 0x00 }) | (apt & 0x7F);
                p[2..4].copy_from_slice(&seq.to_be_bytes());
                p[4..8].copy_from_slice(&rtp_ts.to_be_bytes());
                p[8..12].copy_from_slice(&inner.audio_ssrc.to_be_bytes());
                p[12..12 + pay_len].copy_from_slice(&slot.data[..pay_len]);

                if let Ok(pkt_len) = srtp.protect_rtp(p, 12 + pay_len) {
                    if pkt_len > 0 {
                        if let Ok(sent) = inner.sock.send_to(&p[..pkt_len], remote) {
                            if sent > 0 {
                                let s = &mut io.audio_rtp_sender;
                                s.packets_sent = s.packets_sent.wrapping_add(1);
                                s.octets_sent = s.octets_sent.wrapping_add(pay_len as u32);
                                s.last_rtp_ts = rtp_ts;
                                s.last_rtp_mono_ms = now_ms;
                                sent_pkts += 1;
                                sent_bytes += sent as u64;
                            }
                        }
                    }
                }
            }
        }
        tail = tail.wrapping_add(1);
        inner.audio_tail.store(tail, Ordering::Release);
    }

    if sent_pkts > 0 {
        let mut st = lock(&inner.stats_lock);
        st.audio_packets_sent += sent_pkts;
        st.audio_bytes_sent += sent_bytes;
    }
}

fn rtp_header_ts(hdr: &[u8]) -> u32 {
    u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]])
}

/// Applies pending bitrate limits, then sends the queued video packets as SRTP under the
/// pacer. Returns 0 when drained (or not connected), 1 when the socket would block, 2 on
/// ENOBUFS, 3 when the token bucket ran dry.
pub(crate) fn drain_tx_slab(inner: &Inner, io: &mut Io) -> i32 {
    if inner.limits_dirty.swap(false, Ordering::AcqRel) {
        let min_bps = inner.desired_min_bps.load(Ordering::Acquire);
        let max_bps = inner.desired_max_bps.load(Ordering::Acquire);
        let prev_target = io.bwe.target_bps;
        io.bwe.set_limits(min_bps, max_bps);
        {
            let mut st = lock(&inner.stats_lock);
            st.available_outgoing_bitrate_bps = io.bwe.target_bps;
            st.target_bitrate_bps = io.bwe.target_bps;
        }
        if io.bwe.target_bps != prev_target {
            io.bwe.last_notified_bps = io.bwe.target_bps;
            io.bwe.last_notify_us = now_us() as i64;
            inner.fire_target_bitrate(io.bwe.target_bps);
        }
    }

    io.pacer_next_wait_us = 0;
    let slab = &inner.tx_slab;

    let remote = match io.remote_addr {
        Some(r) if inner.connected.load(Ordering::Acquire) => r,
        _ => {
            while let Some(r) = slab.peek_slot() {
                slab.release_read(r);
            }
            io.has_protected_slot = false;
            io.tx_mid_frame = false;
            return 0;
        }
    };

    let Some(srtp) = inner.load_srtp() else {
        return 0;
    };

    let (pacing_bps, max_burst_bytes) = refill_pacer_tokens(io);
    let start_us = now_us();
    let in_overuse = in_overuse(io);
    let recovered = !io.bwe.had_overuse
        || (io.bwe.last_decrease_us > 0 && (start_us as i64) > io.bwe.last_decrease_us + 1_500_000);
    let clean_lan = !in_overuse
        && io.io_rtt_ms < 15.0
        && io.bwe.qdelay_ms < 15.0
        && io.bwe.last_loss_rate < 0.02
        && recovered;

    let mut backpressure = 0;
    let mut request_keyframe = false;
    let mut sent_pkts = 0u64;
    let mut sent_bytes = 0u64;

    while let Some(mut slot) = slab.peek_slot() {
        let idx = slot.idx();
        if io.pacer_tokens_bytes < 0.0 {
            if io.tx_mid_frame
                && (slot.len() < 12 || rtp_header_ts(&slot.slot().data) != io.tx_mid_frame_ts)
            {
                io.tx_mid_frame = false;
            }
            if !io.tx_mid_frame {
                let now_ms = now_ms();
                let stale_ms = if in_overuse { 120 } else { 180 };
                if now_ms > slot.enqueue_ms() && (now_ms - slot.enqueue_ms()) > stale_ms {
                    let mut dropped = 0u64;
                    let mut cur = Some(slot);
                    while let Some(s) = cur {
                        slab.release_read(s);
                        io.has_protected_slot = false;
                        dropped += 1;
                        cur = slab.peek_slot();
                    }
                    io.tx_mid_frame = false;
                    io.pacer_tokens_bytes = max_burst_bytes;
                    slab.add_drops(dropped);
                    request_keyframe = true;
                    break;
                }
            }
            if !(clean_lan && io.tx_mid_frame) {
                let deficit_bytes = -io.pacer_tokens_bytes;
                let bytes_per_us = (pacing_bps / 8.0) / 1e6;
                let mut wait_us = if bytes_per_us > 0.0 {
                    (deficit_bytes / bytes_per_us) as u64 + 1
                } else {
                    1000
                };
                wait_us = wait_us.clamp(50, 15000);
                io.pacer_next_wait_us = wait_us;
                backpressure = 3;
                break;
            }
        }

        if !io.has_protected_slot || io.protected_slot_idx != idx {
            let s = slot.slot_mut();
            let raw_len = usize::from(s.len);
            let hdr_len = s.hdr_len;
            let twcc_off = s.twcc_offset;

            if !(12..=SLAB_SLOT_SIZE - 32).contains(&raw_len) {
                io.tx_mid_frame = false;
                slab.add_drops(1);
                slab.release_read(slot);
                continue;
            }

            // Keep the unencrypted packet for NACK / RTX.
            let seq = u16::from_be_bytes([s.data[2], s.data[3]]);
            let hist = &mut io.rtp_history[usize::from(seq) & HISTORY_MASK];
            hist.seq = seq;
            hist.hdr_len = if hdr_len >= 12 {
                u16::from(hdr_len)
            } else {
                12
            };
            hist.payload_len = if raw_len >= usize::from(hist.hdr_len) {
                (raw_len - usize::from(hist.hdr_len)) as u16
            } else {
                0
            };
            hist.twcc_offset = twcc_off;
            hist.send_ms = now_ms();
            hist.last_rtx_ms = 0;
            hist.data[..raw_len].copy_from_slice(&s.data[..raw_len]);
            hist.valid = true;

            // Stamp the wire-order TWCC sequence number before SRTP protect.
            let has_twcc = twcc_off >= 16 && usize::from(twcc_off) + 2 <= raw_len;
            let cand_twcc_seq = io.twcc_seq;
            if has_twcc {
                let o = usize::from(twcc_off);
                s.data[o..o + 2].copy_from_slice(&cand_twcc_seq.to_be_bytes());
            }

            let len_io = match srtp.protect_rtp(&mut s.data, raw_len) {
                Ok(n) if n > 0 && n <= SLAB_SLOT_SIZE => n,
                _ => {
                    io.tx_mid_frame = false;
                    slab.add_drops(1);
                    slab.release_read(slot);
                    continue;
                }
            };
            if has_twcc {
                io.twcc_seq = cand_twcc_seq.wrapping_add(1);
                io.protected_slot_has_twcc = true;
                io.protected_slot_twcc_seq = cand_twcc_seq;
            } else {
                io.protected_slot_has_twcc = false;
            }
            s.len = len_io as u16;
            io.has_protected_slot = true;
            io.protected_slot_idx = idx;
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
                    let is_nobufs = err == ENOBUFS;
                    let now_ms = now_ms();
                    if io.socket_stall_since_ms == 0 {
                        io.socket_stall_since_ms = now_ms;
                    }
                    if now_ms > io.socket_stall_since_ms
                        && (now_ms - io.socket_stall_since_ms) > 150
                    {
                        let mut dropped = 0u64;
                        let mut cur = Some(slot);
                        while let Some(s) = cur {
                            slab.release_read(s);
                            io.has_protected_slot = false;
                            dropped += 1;
                            cur = slab.peek_slot().filter(|n| {
                                now_ms > n.enqueue_ms() && (now_ms - n.enqueue_ms()) > 150
                            });
                        }
                        io.socket_stall_since_ms = 0;
                        io.tx_mid_frame = false;
                        slab.add_drops(dropped);
                        request_keyframe = true;
                        continue;
                    }
                    backpressure = if is_nobufs { 2 } else { 1 };
                    break;
                }
                io.tx_mid_frame = false;
                slab.add_drops(1);
                io.has_protected_slot = false;
                slab.release_read(slot);
                continue;
            }
        };
        io.socket_stall_since_ms = 0;

        if io.protected_slot_has_twcc {
            io.bwe.on_packet_sent(
                io.protected_slot_twcc_seq,
                now_us() as i64,
                sent as u16,
                false,
            );
        }
        // The 12-byte RTP header stays in the clear under SRTP; M=1 marks the frame end.
        let hdr = &slot.slot().data;
        if (hdr[1] & 0x80) == 0 {
            io.tx_mid_frame = true;
            io.tx_mid_frame_ts = rtp_header_ts(hdr);
        } else {
            io.tx_mid_frame = false;
        }
        io.pacer_tokens_bytes -= sent as f64;
        if io.pacer_tokens_bytes < -max_burst_bytes {
            io.pacer_tokens_bytes = -max_burst_bytes;
        }
        io.has_protected_slot = false;
        sent_pkts += 1;
        sent_bytes += sent as u64;
        slab.release_read(slot);
    }

    if sent_pkts > 0 {
        let mut st = lock(&inner.stats_lock);
        st.packets_sent += sent_pkts;
        st.bytes_sent += sent_bytes;
    }

    if request_keyframe {
        inner.fire_request_keyframe();
    }

    backpressure
}
