//! Scenario tests for the TWCC parser and the bandwidth estimator.

mod common;

use common::{
    build_twcc_header, build_twcc_rl_small, finalize_twcc, small_delta, wr_be16, wr_be32,
};
use polter_bwe::{Bwe, BweError, LOG_MASK};

fn slot(seq: u16) -> usize {
    (seq as u32 & LOG_MASK) as usize
}

#[test]
fn twcc_malformed_and_truncated() {
    let mut bwe = Bwe::new(300_000, 25_000_000);

    assert_eq!(bwe.on_twcc_feedback(&[], 1000), Err(BweError::TooShort));
    let mut short_pkt = [0u8; 16];
    short_pkt[..4].copy_from_slice(&[0x8F, 205, 0, 3]);
    assert!(bwe.on_twcc_feedback(&short_pkt, 1000).is_err());

    // Wrong FMT.
    let mut wrong_fmt = [0u8; 24];
    wrong_fmt[0] = 0x81;
    wrong_fmt[1] = 205;
    assert!(bwe.on_twcc_feedback(&wrong_fmt, 1000).is_err());

    // Zero packet status count.
    let mut zero_cnt = [0u8; 24];
    zero_cnt[0] = 0x8F;
    zero_cnt[1] = 205;
    assert!(bwe.on_twcc_feedback(&zero_cnt, 1000).is_err());

    // Truncated deltas (chunk says 10 small deltas, only 2 bytes follow).
    let mut trunc_delta = [0u8; 24];
    trunc_delta[0] = 0x8F;
    trunc_delta[1] = 205;
    wr_be16(&mut trunc_delta[14..], 10);
    wr_be16(&mut trunc_delta[20..], (1u16 << 13) | 10);
    assert!(bwe.on_twcc_feedback(&trunc_delta, 1000).is_err());

    // Invalid padding byte larger than the payload.
    let mut bad_pad = [0u8; 24];
    bad_pad[0] = 0xAF;
    bad_pad[1] = 205;
    wr_be16(&mut bad_pad[14..], 1);
    bad_pad[23] = 200;
    assert!(bwe.on_twcc_feedback(&bad_pad, 1000).is_err());
}

#[test]
fn trendline_overuse_and_recovery() {
    let mut bwe = Bwe::new(300_000, 20_000_000);
    let start_bps = bwe.allowed_bps;
    assert!(start_bps >= 3_000_000);

    let mut seq: u16 = 1;
    let mut send_us: i64 = 1_000_000;
    let mut recv_us: i64 = 1_020_000;
    let mut fb_cnt: u8 = 0;

    // Phase 1: clean 10 Mbps delivery, no queuing delay: bitrate ramps up.
    for _ in 0..20 {
        let mut deltas = [0u8; 10];
        let base = seq;
        let ref_64ms = (recv_us / 64000) as u32;
        let mut prev_r = ref_64ms as i64 * 64000;
        for d in deltas.iter_mut() {
            bwe.on_packet_sent(seq, send_us, 1200, false);
            seq = seq.wrapping_add(1);
            *d = small_delta(recv_us, prev_r);
            prev_r += *d as i64 * 250;
            send_us += 1000;
            recv_us += 1000;
        }
        send_us += 20000;
        recv_us += 20000;

        let mut pkt = [0u8; 256];
        let plen = build_twcc_rl_small(&mut pkt, base, 10, ref_64ms, fb_cnt, &deltas);
        fb_cnt = fb_cnt.wrapping_add(1);
        assert!(bwe.on_twcc_feedback(&pkt[..plen], send_us).is_ok());
    }
    let p1_bps = bwe.allowed_bps;
    assert!(p1_bps > start_bps);

    // Phase 2: bottleneck drops to ~1.5 Mbps, queuing delay grows: overuse.
    for _ in 0..35 {
        let mut deltas = [0u8; 4];
        let base = seq;
        let ref_64ms = (recv_us / 64000) as u32;
        let mut prev_r = ref_64ms as i64 * 64000;
        for d in deltas.iter_mut() {
            bwe.on_packet_sent(seq, send_us, 1200, false);
            seq = seq.wrapping_add(1);
            *d = small_delta(recv_us, prev_r);
            prev_r += *d as i64 * 250;
            send_us += 1000;
            recv_us += 4000;
        }
        send_us += 25000;
        recv_us += 25000;

        let mut pkt = [0u8; 256];
        let plen = build_twcc_rl_small(&mut pkt, base, 4, ref_64ms, fb_cnt, &deltas);
        fb_cnt = fb_cnt.wrapping_add(1);
        assert!(bwe.on_twcc_feedback(&pkt[..plen], send_us).is_ok());
    }
    let p2_bps = bwe.allowed_bps;
    assert!((p2_bps as f64) < (p1_bps as f64) * 0.7);
    assert!(p2_bps < 2_200_000);

    // Phase 3: link recovers: bitrate ramps back up.
    for _ in 0..60 {
        let mut deltas = [0u8; 6];
        let base = seq;
        let ref_64ms = (recv_us / 64000) as u32;
        let mut prev_r = ref_64ms as i64 * 64000;
        for d in deltas.iter_mut() {
            bwe.on_packet_sent(seq, send_us, 1200, false);
            seq = seq.wrapping_add(1);
            *d = small_delta(recv_us, prev_r);
            prev_r += *d as i64 * 250;
            send_us += 1000;
            recv_us += 1000;
        }
        send_us += 30000;
        recv_us += 30000;

        let mut pkt = [0u8; 256];
        let plen = build_twcc_rl_small(&mut pkt, base, 6, ref_64ms, fb_cnt, &deltas);
        fb_cnt = fb_cnt.wrapping_add(1);
        assert!(bwe.on_twcc_feedback(&pkt[..plen], send_us).is_ok());
    }
    let p3_bps = bwe.allowed_bps;
    assert!((p3_bps as f64) > (p2_bps as f64) * 1.4);
}

#[test]
fn twcc_status_vector_and_loss() {
    let mut bwe = Bwe::new(300_000, 10_000_000);
    let init_bps = bwe.allowed_bps;

    // 28 packets, 14 lost (50%) via 1-bit status vector chunks (0xAAAA pattern).
    let seq: u16 = 100;
    let t: i64 = 5_000_000;
    for i in 0..28u16 {
        bwe.on_packet_sent(seq + i, t + i as i64 * 2000, 1200, false);
    }

    let mut pkt = [0u8; 128];
    let mut pos = 0usize;
    pkt[pos] = 0x8F;
    pos += 1;
    pkt[pos] = 205;
    pos += 1;
    pos += 2;
    wr_be32(&mut pkt[pos..], 1);
    pos += 4;
    wr_be32(&mut pkt[pos..], 2);
    pos += 4;
    wr_be16(&mut pkt[pos..], seq);
    pos += 2;
    wr_be16(&mut pkt[pos..], 28);
    pos += 2;
    pkt[pos] = 0;
    pkt[pos + 1] = 0;
    pkt[pos + 2] = 100;
    pos += 3;
    pkt[pos] = 1;
    pos += 1;

    wr_be16(&mut pkt[pos..], 0xAAAA);
    pos += 2;
    wr_be16(&mut pkt[pos..], 0xAAAA);
    pos += 2;

    for _ in 0..14 {
        pkt[pos] = 8;
        pos += 1;
    }
    while (pos & 3) != 0 {
        pkt[pos] = 0;
        pos += 1;
    }
    wr_be16(&mut pkt[2..], ((pos / 4) - 1) as u16);

    assert!(bwe.on_twcc_feedback(&pkt[..pos], t + 100_000).is_ok());
    assert!(bwe.allowed_bps < init_bps);
}

#[test]
fn twcc_2bit_vector_signed_deltas_sym3_and_late_arrival() {
    let mut bwe = Bwe::new(300_000, 25_000_000);

    let t: i64 = 2_000_000;
    for i in 0..7u16 {
        bwe.on_packet_sent(50 + i, t + i as i64 * 6000, 1200, false);
    }

    // 2-bit status vector: sym 1, 2, 2, 3, 0, 1, 3.
    let chunk2: u16 = 0xC000 | (1 << 12) | (2 << 10) | (2 << 8) | (3 << 6) | (1 << 2) | 3;

    let mut pkt = [0u8; 128];
    let mut pos = build_twcc_header(&mut pkt, 50, 7, 100, 1);
    wr_be16(&mut pkt[pos..], chunk2);
    pos += 2;
    pkt[pos] = 4;
    pos += 1;
    wr_be16(&mut pkt[pos..], 400);
    pos += 2;
    wr_be16(&mut pkt[pos..], (-40i16) as u16);
    pos += 2;
    pkt[pos] = 8;
    pos += 1;
    let pos = finalize_twcc(&mut pkt, pos);

    assert!(bwe.on_twcc_feedback(&pkt[..pos], t + 100_000).is_ok());

    assert_eq!(bwe.log.slots[slot(50)].reported, 2);
    assert_eq!(bwe.log.slots[slot(51)].reported, 2);
    assert_eq!(bwe.log.slots[slot(52)].reported, 2);
    assert_eq!(bwe.log.slots[slot(53)].reported, 2);
    assert_eq!(bwe.log.slots[slot(54)].reported, 1);
    assert_eq!(bwe.log.slots[slot(55)].reported, 2);
    assert_eq!(bwe.log.slots[slot(56)].reported, 2);

    // sym 3 is not counted as lost: 6 received, 1 lost.
    assert_eq!(bwe.loss.arrived, 6);
    assert_eq!(bwe.loss.missing, 1);
    assert_eq!(bwe.delivered.filled, 1);
    assert_eq!(bwe.delivered.samples[0].bytes, 6 * 1200);

    // Feedback 2: late arrival of seq 54.
    let mut pkt2 = [0u8; 64];
    let d1 = [12u8];
    let pos2 = build_twcc_rl_small(&mut pkt2, 54, 1, 101, 2, &d1);
    assert!(bwe.on_twcc_feedback(&pkt2[..pos2], t + 164_000).is_ok());

    assert_eq!(bwe.log.slots[slot(54)].reported, 2);
    assert_eq!(bwe.loss.arrived, 7);
    assert_eq!(bwe.delivered.filled, 2);
    assert_eq!(bwe.delivered.samples[1].bytes, 1200);
}

#[test]
fn twcc_wraparound_and_atomic_rejection() {
    let mut bwe = Bwe::new(300_000, 25_000_000);

    // 16-bit base_seq wraparound and 24-bit ref_time wraparound.
    let t: i64 = 3_000_000;
    let mut deltas = [0u8; 16];
    for (i, d) in deltas.iter_mut().enumerate() {
        let seq = 0xFFF8u16.wrapping_add(i as u16);
        bwe.on_packet_sent(seq, t + i as i64 * 2000, 1000, false);
        *d = 8;
    }

    let mut pkt1 = [0u8; 128];
    let len1 = build_twcc_rl_small(&mut pkt1, 0xFFF8, 8, 0xFF_FFFE, 1, &deltas);
    assert!(bwe.on_twcc_feedback(&pkt1[..len1], t + 50000).is_ok());
    assert!(bwe.clock.started);
    assert_eq!(bwe.clock.last_raw, 0xFF_FFFE);
    assert_eq!(bwe.clock.base_micros, 0);

    let mut pkt2 = [0u8; 128];
    let len2 = build_twcc_rl_small(&mut pkt2, 0x0000, 8, 0x00_0002, 2, &deltas[8..]);
    assert!(bwe.on_twcc_feedback(&pkt2[..len2], t + 306_000).is_ok());
    assert_eq!(bwe.clock.last_raw, 0x00_0002);
    // (0x000002 - 0xFFFFFE) & 0xFFFFFF = +4 units * 64000 us.
    assert_eq!(bwe.clock.base_micros, 256_000);

    for i in 0..16u16 {
        let seq = 0xFFF8u16.wrapping_add(i);
        assert_eq!(bwe.log.slots[slot(seq)].reported, 2);
    }

    // Snapshot the whole state; malformed packets must not mutate it.
    let snapshot = bwe.clone();

    // Case A: run-length chunk with run 0 and a different ref_time.
    let mut bad_rl = [0u8; 24];
    let mut pos = build_twcc_header(&mut bad_rl, 0x0008, 4, 0x12_3456, 3);
    wr_be16(&mut bad_rl[pos..], 1u16 << 13);
    pos += 2;
    let pos = finalize_twcc(&mut bad_rl, pos);
    assert_eq!(
        bwe.on_twcc_feedback(&bad_rl[..pos], t + 400_000),
        Err(BweError::ZeroRun)
    );
    assert_eq!(bwe, snapshot);

    // Case B: truncated 2-byte delta.
    let mut trunc_2b = [0u8; 23];
    let mut pos = build_twcc_header(&mut trunc_2b, 0x0008, 1, 0x22_2222, 4);
    wr_be16(&mut trunc_2b[pos..], 0xC000 | (2u16 << 12));
    pos += 2;
    trunc_2b[pos] = 0;
    pos += 1;
    assert_eq!(
        bwe.on_twcc_feedback(&trunc_2b[..pos], t + 450_000),
        Err(BweError::Truncated)
    );
    assert_eq!(bwe, snapshot);

    // Case C: truncated 1-byte deltas with valid packets in the sent ring.
    bwe.on_packet_sent(0x0010, t + 500_000, 1200, false);
    bwe.on_packet_sent(0x0011, t + 502_000, 1200, false);
    let snapshot = bwe.clone();
    let mut trunc_1b = [0u8; 24];
    let mut pos = build_twcc_header(&mut trunc_1b, 0x0010, 10, 0x33_3333, 5);
    wr_be16(&mut trunc_1b[pos..], (1u16 << 13) | 10);
    pos += 2;
    trunc_1b[pos] = 4;
    trunc_1b[pos + 1] = 4;
    pos += 2;
    assert_eq!(
        bwe.on_twcc_feedback(&trunc_1b[..pos], t + 520_000),
        Err(BweError::Truncated)
    );
    assert_eq!(bwe, snapshot);
}

#[test]
fn acked_bitrate_250ms_intervals() {
    let mut bwe = Bwe::new(300_000, 25_000_000);

    // Steady 2.0 Mbps: 50 x 1250 B per 250 ms feedback interval.
    let mut seq: u16 = 1;
    let mut send_us: i64 = 1_000_000;
    let mut recv_us: i64 = 1_010_000;
    let mut fb_cnt: u8 = 0;

    for _ in 0..8 {
        let mut deltas = [0u8; 50];
        let base = seq;
        let ref_64ms = (recv_us / 64000) as u32;
        let mut prev_r = ref_64ms as i64 * 64000;
        for d in deltas.iter_mut() {
            bwe.on_packet_sent(seq, send_us, 1250, false);
            seq = seq.wrapping_add(1);
            *d = small_delta(recv_us, prev_r);
            prev_r += *d as i64 * 250;
            send_us += 5000;
            recv_us += 5000;
        }

        let mut pkt = [0u8; 256];
        let plen = build_twcc_rl_small(&mut pkt, base, 50, ref_64ms, fb_cnt, &deltas);
        fb_cnt = fb_cnt.wrapping_add(1);
        assert!(bwe.on_twcc_feedback(&pkt[..plen], send_us).is_ok());
    }

    assert!(bwe.delivered_bps >= 1_700_000.0 && bwe.delivered_bps <= 2_300_000.0);
}

fn single_packet_round(
    bwe: &mut Bwe,
    seq: &mut u16,
    send_us: i64,
    recv_us: i64,
) -> (u16, u32, [u8; 1]) {
    let base = *seq;
    let ref_64ms = (recv_us / 64000) as u32;
    let ref_us = ref_64ms as i64 * 64000;
    bwe.on_packet_sent(*seq, send_us, 1200, false);
    *seq = seq.wrapping_add(1);
    let deltas = [small_delta(recv_us, ref_us)];
    (base, ref_64ms, deltas)
}

#[test]
fn idle_alr_jitter_and_had_overuse_decay() {
    let mut bwe = Bwe::new(300_000, 20_000_000);

    let mut seq: u16 = 1;
    let mut send_us: i64 = 1_000_000;
    let mut recv_us: i64 = 1_020_000;
    let mut fb_cnt: u8 = 0;

    // Phase 1: clean ~12 Mbps: ramp above 10 Mbps.
    for _ in 0..60 {
        let mut deltas = [0u8; 12];
        let base = seq;
        let ref_64ms = (recv_us / 64000) as u32;
        let mut prev_r = ref_64ms as i64 * 64000;
        for d in deltas.iter_mut() {
            bwe.on_packet_sent(seq, send_us, 1200, false);
            seq = seq.wrapping_add(1);
            *d = small_delta(recv_us, prev_r);
            prev_r += *d as i64 * 250;
            send_us += 800;
            recv_us += 800;
        }
        send_us += 40000;
        recv_us += 40000;
        let mut pkt = [0u8; 256];
        let plen = build_twcc_rl_small(&mut pkt, base, 12, ref_64ms, fb_cnt, &deltas);
        fb_cnt = fb_cnt.wrapping_add(1);
        assert!(bwe.on_twcc_feedback(&pkt[..plen], send_us).is_ok());
    }
    let peak_bps = bwe.allowed_bps;
    assert!(peak_bps >= 10_000_000);

    // Phase 2: ~100 kbps keepalive with +20 ms/burst scheduling delay ramp.
    for _ in 0..25 {
        let (base, ref_64ms, deltas) = single_packet_round(&mut bwe, &mut seq, send_us, recv_us);

        send_us += 100_000;
        recv_us += 120_000;

        let mut pkt = [0u8; 64];
        let plen = build_twcc_rl_small(&mut pkt, base, 1, ref_64ms, fb_cnt, &deltas);
        fb_cnt = fb_cnt.wrapping_add(1);
        assert!(bwe.on_twcc_feedback(&pkt[..plen], send_us).is_ok());
    }
    assert!(bwe.delivered_bps < 500_000.0);
    assert!(bwe.allowed_bps >= peak_bps);
    assert!(!bwe.cut_recently);

    // Phase 3: a simulated overuse, then 9 s of clean operation: had_overuse decays.
    bwe.cut_recently = true;
    bwe.cut_micros = send_us;
    bwe.loss.ratio = 0.0;
    send_us += 9_000_000;
    recv_us += 9_000_000;
    {
        let (base, ref_64ms, deltas) = single_packet_round(&mut bwe, &mut seq, send_us, recv_us);
        let mut pkt = [0u8; 64];
        let plen = build_twcc_rl_small(&mut pkt, base, 1, ref_64ms, fb_cnt, &deltas);
        assert!(bwe.on_twcc_feedback(&pkt[..plen], send_us).is_ok());
    }
    assert!(!bwe.cut_recently);
}

#[test]
fn severe_congestion_high_send_low_ack() {
    let mut bwe = Bwe::new(300_000, 20_000_000);
    assert_eq!(bwe.allowed_bps, 4_000_000);

    // Sender pushes 4.8 Mbps; bottleneck delivers 300 kbps with no loss.
    let mut send_seq: u16 = 1;
    let mut ack_seq: u16 = 1;
    let mut send_us: i64 = 1_000_000;
    let mut recv_us: i64 = 1_020_000;
    let mut fb_cnt: u8 = 0;

    for _ in 0..18 {
        for _ in 0..32 {
            bwe.on_packet_sent(send_seq, send_us, 1200, false);
            send_seq = send_seq.wrapping_add(1);
            send_us += 2000;
        }

        let base = ack_seq;
        let ref_64ms = (recv_us / 64000) as u32;
        let mut prev_r = ref_64ms as i64 * 64000;
        let mut deltas = [0u8; 2];
        for d in deltas.iter_mut() {
            *d = small_delta(recv_us, prev_r);
            prev_r += *d as i64 * 250;
            recv_us += 32000;
            ack_seq = ack_seq.wrapping_add(1);
        }

        let mut pkt = [0u8; 64];
        let plen = build_twcc_rl_small(&mut pkt, base, 2, ref_64ms, fb_cnt, &deltas);
        fb_cnt = fb_cnt.wrapping_add(1);
        assert!(bwe.on_twcc_feedback(&pkt[..plen], send_us).is_ok());
    }

    assert!(bwe.outgoing_bps >= 4_000_000.0);
    assert!(bwe.delivered_bps > 0.0 && bwe.delivered_bps <= 400_000.0);
    assert!(bwe.allowed_bps <= 500_000);
    assert!(bwe.cut_recently);
}

#[test]
fn reordered_twcc_after_ring_wraparound() {
    let mut bwe = Bwe::new(300_000, 25_000_000);
    let start_bps = bwe.allowed_bps;

    // Seqs 0..4999 so 0..903 are overwritten in the 4096-slot ring.
    let mut t: i64 = 1_000_000;
    for seq in 0..5000u16 {
        bwe.on_packet_sent(seq, t, 1200, false);
        t += 1000;
    }

    // Report 100..199 received first.
    let deltas = [4u8; 100];
    let mut fb_recv = [0u8; 256];
    let recv_len = build_twcc_rl_small(&mut fb_recv, 100, 100, 100, 1, &deltas);
    assert!(bwe
        .on_twcc_feedback(&fb_recv[..recv_len], t + 20000)
        .is_ok());

    // Now report 0..99 lost (run-length chunk, sym 0, run 100).
    let mut fb_lost = [0u8; 64];
    let mut pos = build_twcc_header(&mut fb_lost, 0, 100, 101, 2);
    wr_be16(&mut fb_lost[pos..], 100);
    pos += 2;
    let lost_len = finalize_twcc(&mut fb_lost, pos);

    assert!(bwe
        .on_twcc_feedback(&fb_lost[..lost_len], t + 40000)
        .is_ok());
    assert!(bwe.loss.ratio > 0.4);
    assert!(bwe.allowed_bps < start_bps);
    let backed_off_bps = bwe.allowed_bps;

    // Replaying the loss report after the cooldown must not double-count.
    assert!(bwe
        .on_twcc_feedback(&fb_lost[..lost_len], t + 600_000)
        .is_ok());
    assert_eq!(bwe.loss.missing, 0);
    assert_eq!(bwe.allowed_bps, backed_off_bps);
}

#[test]
fn owd_slow_queue_ramp_vs_route_shift() {
    // Part A: slow queue growth (+2 ms per 50 ms for 5 s) must not look like a route shift.
    {
        let mut bwe = Bwe::new(300_000, 20_000_000);
        let mut seq: u16 = 1;
        let mut send_us: i64 = 1_000_000;
        let mut recv_us: i64 = 1_020_000;
        let mut fb_cnt: u8 = 0;

        for _ in 0..=100 {
            let (base, ref_64ms, deltas) =
                single_packet_round(&mut bwe, &mut seq, send_us, recv_us);
            let mut pkt = [0u8; 64];
            let plen = build_twcc_rl_small(&mut pkt, base, 1, ref_64ms, fb_cnt, &deltas);
            fb_cnt = fb_cnt.wrapping_add(1);
            assert!(bwe.on_twcc_feedback(&pkt[..plen], send_us).is_ok());

            send_us += 50000;
            recv_us += 52000;
        }
        assert!(bwe.queue.delay_millis >= 180.0);
    }

    // Part B: a permanent +80 ms route shift held flat must reset the OWD baseline.
    {
        let mut bwe = Bwe::new(300_000, 20_000_000);
        let mut seq: u16 = 1;
        let mut send_us: i64 = 1_000_000;
        let base_owd_us: i64 = 20000;
        let mut fb_cnt: u8 = 0;

        for round in 0..19 {
            let mut owd_us = base_owd_us;
            if round >= 1 {
                owd_us = base_owd_us + 80000 + if (round & 1) != 0 { 1000 } else { -1000 };
            }
            let recv_us = send_us + owd_us;
            let (base, ref_64ms, deltas) =
                single_packet_round(&mut bwe, &mut seq, send_us, recv_us);
            let mut pkt = [0u8; 64];
            let plen = build_twcc_rl_small(&mut pkt, base, 1, ref_64ms, fb_cnt, &deltas);
            fb_cnt = fb_cnt.wrapping_add(1);
            assert!(bwe.on_twcc_feedback(&pkt[..plen], send_us).is_ok());

            send_us += 50000;
        }
        assert!(bwe.queue.delay_millis <= 5.0);
    }
}

fn ramp_bwe_to_25mbps(
    bwe: &mut Bwe,
    seq: &mut u16,
    send_us: &mut i64,
    base_owd_us: i64,
    fb_cnt: &mut u8,
) {
    // Clean ~20 Mbps delivery: ramp target_bps to 25 Mbps.
    for _ in 0..260 {
        let mut deltas = [0u8; 40];
        let base = *seq;
        let first_recv_us = *send_us + base_owd_us;
        let ref_64ms = (first_recv_us / 64000) as u32;
        let mut prev_r = ref_64ms as i64 * 64000;

        for (i, d) in deltas.iter_mut().enumerate() {
            let pkt_send_us = *send_us + i as i64 * 500;
            let pkt_recv_us = pkt_send_us + base_owd_us;
            bwe.on_packet_sent(*seq, pkt_send_us, 1250, false);
            *seq = seq.wrapping_add(1);
            *d = small_delta(pkt_recv_us, prev_r);
            prev_r += *d as i64 * 250;
        }
        *send_us += 20000;

        let mut pkt = [0u8; 256];
        let plen = build_twcc_rl_small(&mut pkt, base, 40, ref_64ms, *fb_cnt, &deltas);
        *fb_cnt = fb_cnt.wrapping_add(1);
        assert!(bwe.on_twcc_feedback(&pkt[..plen], *send_us).is_ok());
    }
    assert_eq!(bwe.allowed_bps, 25_000_000);
}

#[test]
fn semi_idle_occluded_space_app_nap() {
    let mut bwe = Bwe::new(300_000, 25_000_000);

    let mut seq: u16 = 1;
    let mut send_us: i64 = 1_000_000;
    let base_owd_us: i64 = 15000;
    let mut fb_cnt: u8 = 0;

    ramp_bwe_to_25mbps(&mut bwe, &mut seq, &mut send_us, base_owd_us, &mut fb_cnt);

    // Phase 2: semi-idle ~1.2 Mbps with periodic 200-350 ms receive-coalescing spikes.
    let spike_rounds = [20, 60, 100, 140, 180, 220];
    let spike_ms = [200, 280, 350, 250, 320, 350];
    let mut max_seen_qdelay_ms = 0.0f64;
    let mut min_seen_target_bps = bwe.allowed_bps;

    let mut round = 0;
    while round < 250 {
        let mut nap_ms = 0;
        for s in 0..spike_rounds.len() {
            if round == spike_rounds[s] {
                nap_ms = spike_ms[s];
                break;
            }
        }

        if nap_ms > 0 {
            let nap_slots = nap_ms / 50;
            let mut slot_base = [0u16; 8];
            let nap_start_us = send_us;
            for sb in slot_base.iter_mut().take(nap_slots as usize) {
                *sb = seq;
                for i in 0..6 {
                    bwe.on_packet_sent(seq, send_us + i as i64 * 1000, 1250, false);
                    seq = seq.wrapping_add(1);
                }
                send_us += 50000;
            }
            let wake_recv_us = nap_start_us + nap_ms as i64 * 1000 + base_owd_us;
            for (slot_i, &sb) in slot_base.iter().enumerate().take(nap_slots as usize) {
                let slot_recv_us = wake_recv_us + slot_i as i64 * 2000;
                let ref_64ms = (slot_recv_us / 64000) as u32;
                let mut prev_r = ref_64ms as i64 * 64000;
                let mut deltas = [0u8; 6];
                for (i, d) in deltas.iter_mut().enumerate() {
                    let pkt_recv_us = slot_recv_us + i as i64 * 250;
                    *d = small_delta(pkt_recv_us, prev_r);
                    prev_r += *d as i64 * 250;
                }
                let mut pkt = [0u8; 128];
                let plen = build_twcc_rl_small(&mut pkt, sb, 6, ref_64ms, fb_cnt, &deltas);
                fb_cnt = fb_cnt.wrapping_add(1);
                assert!(bwe
                    .on_twcc_feedback(&pkt[..plen], send_us + slot_i as i64 * 2000)
                    .is_ok());
                if bwe.queue.delay_millis > max_seen_qdelay_ms {
                    max_seen_qdelay_ms = bwe.queue.delay_millis;
                }
                if bwe.allowed_bps < min_seen_target_bps {
                    min_seen_target_bps = bwe.allowed_bps;
                }
            }
            round += nap_slots - 1;
            round += 1;
            continue;
        }

        // Normal 50 ms semi-idle round: 6 x 1250 B.
        let mut deltas = [0u8; 6];
        let base = seq;
        let first_recv_us = send_us + base_owd_us;
        let ref_64ms = (first_recv_us / 64000) as u32;
        let mut prev_r = ref_64ms as i64 * 64000;
        for (i, d) in deltas.iter_mut().enumerate() {
            let pkt_send_us = send_us + i as i64 * 1000;
            let pkt_recv_us = pkt_send_us + base_owd_us;
            bwe.on_packet_sent(seq, pkt_send_us, 1250, false);
            seq = seq.wrapping_add(1);
            *d = small_delta(pkt_recv_us, prev_r);
            prev_r += *d as i64 * 250;
        }
        send_us += 50000;

        let mut pkt = [0u8; 128];
        let plen = build_twcc_rl_small(&mut pkt, base, 6, ref_64ms, fb_cnt, &deltas);
        fb_cnt = fb_cnt.wrapping_add(1);
        assert!(bwe.on_twcc_feedback(&pkt[..plen], send_us).is_ok());
        if bwe.queue.delay_millis > max_seen_qdelay_ms {
            max_seen_qdelay_ms = bwe.queue.delay_millis;
        }
        if bwe.allowed_bps < min_seen_target_bps {
            min_seen_target_bps = bwe.allowed_bps;
        }
        round += 1;
    }

    assert!(bwe.outgoing_bps >= 800_000.0 && bwe.outgoing_bps <= 1_800_000.0);
    assert!(max_seen_qdelay_ms >= 200.0);
    assert!(min_seen_target_bps >= 15_000_000);
    assert!(bwe.allowed_bps >= 15_000_000);
}

#[test]
fn semi_idle_slow_204_to_200_bottleneck() {
    let mut bwe = Bwe::new(300_000, 25_000_000);

    let mut seq: u16 = 1;
    let mut send_us: i64 = 1_000_000;
    let base_owd_us: i64 = 15000;
    let mut fb_cnt: u8 = 0;

    ramp_bwe_to_25mbps(&mut bwe, &mut seq, &mut send_us, base_owd_us, &mut fb_cnt);

    // Phase 2: 2.04 Mbps over a 2.00 Mbps FIFO bottleneck for 15 s.
    let mut link_free_us = send_us;
    for _ in 0..375 {
        let mut deltas = [0u8; 10];
        let base = seq;
        let mut recv_us = [0i64; 10];

        for (i, r) in recv_us.iter_mut().enumerate() {
            let pkt_send_us = send_us + i as i64 * 4000;
            bwe.on_packet_sent(seq, pkt_send_us, 1020, false);
            seq = seq.wrapping_add(1);
            let tx_start = if pkt_send_us > link_free_us {
                pkt_send_us
            } else {
                link_free_us
            };
            let tx_end = tx_start + 4080;
            link_free_us = tx_end;
            *r = tx_end + base_owd_us;
        }
        send_us += 40000;

        let ref_64ms = (recv_us[0] / 64000) as u32;
        let mut prev_r = ref_64ms as i64 * 64000;
        for (d, &r) in deltas.iter_mut().zip(recv_us.iter()) {
            *d = small_delta(r, prev_r);
            prev_r += *d as i64 * 250;
        }

        let mut pkt = [0u8; 128];
        let plen = build_twcc_rl_small(&mut pkt, base, 10, ref_64ms, fb_cnt, &deltas);
        fb_cnt = fb_cnt.wrapping_add(1);
        assert!(bwe.on_twcc_feedback(&pkt[..plen], recv_us[9]).is_ok());
    }

    assert!(bwe.cut_recently);
    assert!(bwe.allowed_bps <= 4_000_000);
}

#[test]
fn initial_rtt_bwe_start() {
    // WAN (>= 20 ms) or unmeasured: stay at 4 Mbps.
    let mut bwe = Bwe::new(300_000, 25_000_000);
    assert_eq!(bwe.on_initial_rtt(0.0), None);
    assert_eq!(bwe.on_initial_rtt(20.0), None);
    assert_eq!(bwe.on_initial_rtt(45.0), None);
    assert_eq!(bwe.allowed_bps, 4_000_000);

    // Home Wi-Fi (15 <= rtt < 20 ms): 10 Mbps.
    assert_eq!(bwe.on_initial_rtt(15.0), Some(10_000_000));
    assert_eq!(bwe.allowed_bps, 10_000_000);

    // LAN (< 15 ms): 12 Mbps, idempotent on a second call.
    bwe.init(300_000, 25_000_000);
    assert_eq!(bwe.on_initial_rtt(2.5), Some(12_000_000));
    assert_eq!(bwe.allowed_bps, 12_000_000);
    assert_eq!(bwe.on_initial_rtt(1.0), None);

    // Respects a max_bps cap below 12 Mbps.
    bwe.init(300_000, 8_000_000);
    assert_eq!(bwe.on_initial_rtt(1.2), Some(8_000_000));

    // Ignored once TWCC feedback has started.
    bwe.init(300_000, 25_000_000);
    bwe.detector.samples_seen = 1;
    assert_eq!(bwe.on_initial_rtt(1.0), None);
    assert_eq!(bwe.allowed_bps, 4_000_000);
}

#[derive(Default)]
#[allow(dead_code)]
struct WanSimRes {
    phase1_end_target_bps: u32,
    phase2_peak_target_bps: u32,
    phase2_end_target_bps: u32,
    phase2_peak_q_ms: f64,
    phase2_sent_pkts: u32,
    phase2_lost_pkts: u32,
}

#[derive(Clone, Copy, Default)]
struct RxSlot {
    seq: u16,
    recv_us: i64,
    valid: bool,
}

#[derive(Clone)]
struct FbItem {
    deliver_us: i64,
    len: usize,
    buf: Vec<u8>,
}

#[allow(clippy::too_many_arguments)]
fn run_two_phase_link_sim(
    rtt_ms: f64,
    cap_bps: f64,
    queue_max_ms: f64,
    max_bps: u32,
    phase1_sec: f64,
    phase1_demand_bps: f64,
    phase2_sec: f64,
    phase2_demand_bps: f64,
) -> WanSimRes {
    let mut bwe = Bwe::new(300_000, max_bps);
    let _ = bwe.on_initial_rtt(rtt_ms);
    bwe.on_rtt(rtt_ms, 1_000_000);

    let frame_us: i64 = 16667;
    let one_way_us = (rtt_ms * 500.0) as i64;
    let qmax_us = queue_max_ms * 1000.0;
    let p1_frames = (phase1_sec * 60.0) as i32;
    let total_frames = p1_frames + (phase2_sec * 60.0) as i32;

    let mut rx_ring = vec![RxSlot::default(); 4096];
    let mut fb_q = vec![
        FbItem {
            deliver_us: 0,
            len: 0,
            buf: vec![0u8; 2048],
        };
        64
    ];

    let mut fb_head = 0usize;
    let mut fb_tail = 0usize;
    let mut now_us: i64 = 1_000_000;
    let mut queue_drain_us = now_us;
    let mut last_fb_us = now_us;
    let mut next_seq: u16 = 1;
    let mut next_fb_seq: u16 = 1;
    let mut highest_rx_seq: u16 = 0;
    let mut has_rx = false;
    let mut fb_cnt: u8 = 0;
    let mut byte_credit = 0.0f64;

    let mut out = WanSimRes::default();

    for f in 0..total_frames {
        now_us += frame_us;

        // Deliver ready TWCC feedback packets.
        while fb_head != fb_tail && fb_q[fb_head].deliver_us <= now_us {
            let item = &fb_q[fb_head];
            assert!(bwe
                .on_twcc_feedback(&item.buf[..item.len], item.deliver_us)
                .is_ok());
            fb_head = (fb_head + 1) & 63;
        }

        let in_p2 = f >= p1_frames;
        let demand = if in_p2 {
            phase2_demand_bps
        } else {
            phase1_demand_bps
        };
        let send_bps = if demand < bwe.allowed_bps as f64 {
            demand
        } else {
            bwe.allowed_bps as f64
        };
        byte_credit += send_bps * ((frame_us as f64) / 1e6) / 8.0;
        let mut frame_bytes = byte_credit as u32;
        byte_credit -= frame_bytes as f64;

        let npkts = frame_bytes.div_ceil(1200);
        for k in 0..npkts {
            let sz: u16 = if frame_bytes > 1200 {
                1200
            } else {
                frame_bytes as u16
            };
            frame_bytes -= sz as u32;
            let send_us = now_us
                + if npkts > 1 {
                    k as i64 * 4000 / npkts as i64
                } else {
                    0
                };
            let seq = next_seq;
            next_seq = next_seq.wrapping_add(1);
            bwe.on_packet_sent(seq, send_us, sz, false);
            if in_p2 {
                out.phase2_sent_pkts += 1;
            }

            if queue_drain_us < send_us {
                queue_drain_us = send_us;
            }
            let q_wait_us = queue_drain_us - send_us;
            let mut ser_us = (((sz as f64) * 8.0 * 1e6) / cap_bps) as i64;
            if ser_us < 1 {
                ser_us = 1;
            }
            if ((q_wait_us + ser_us) as f64) > qmax_us {
                rx_ring[(seq & 4095) as usize].valid = false;
                if in_p2 {
                    out.phase2_lost_pkts += 1;
                }
                continue;
            }
            queue_drain_us += ser_us;
            let q_ms = ((queue_drain_us - send_us) as f64) / 1000.0;
            if in_p2 && q_ms > out.phase2_peak_q_ms {
                out.phase2_peak_q_ms = q_ms;
            }

            let recv_us = queue_drain_us + one_way_us;
            let sl = &mut rx_ring[(seq & 4095) as usize];
            sl.seq = seq;
            sl.recv_us = recv_us;
            sl.valid = true;
            if !has_rx || (seq.wrapping_sub(highest_rx_seq) as i16) > 0 {
                has_rx = true;
                highest_rx_seq = seq;
            }
        }

        if f == p1_frames - 1 {
            out.phase1_end_target_bps = bwe.allowed_bps;
        }
        if in_p2 && bwe.allowed_bps > out.phase2_peak_target_bps {
            out.phase2_peak_target_bps = bwe.allowed_bps;
        }

        // Emit TWCC feedback every 50 ms for packets arrived by now_us.
        if has_rx && (now_us - last_fb_us) >= 50000 {
            let mut end_seq = next_fb_seq;
            let mut count: u16 = 0;
            let mut span = highest_rx_seq.wrapping_sub(next_fb_seq).wrapping_add(1);
            if span > 256 {
                span = 256;
            }
            let mut first_recv_us: i64 = 0;
            let mut found_any = false;
            for i in 0..span {
                let s = next_fb_seq.wrapping_add(i);
                let sl = &rx_ring[(s & 4095) as usize];
                if sl.valid && sl.seq == s && sl.recv_us <= now_us {
                    if !found_any {
                        first_recv_us = sl.recv_us;
                        found_any = true;
                    }
                    count = i + 1;
                    end_seq = s.wrapping_add(1);
                }
            }
            if found_any && count > 0 {
                let next_tail = (fb_tail + 1) & 63;
                if next_tail != fb_head {
                    let buf = &mut fb_q[fb_tail].buf;
                    let mut pos = 0usize;
                    let ref_64ms = (first_recv_us / 64000) as u32;
                    buf[pos] = 0x8F;
                    pos += 1;
                    buf[pos] = 205;
                    pos += 1;
                    pos += 2;
                    wr_be32(&mut buf[pos..], 0x1111_1111);
                    pos += 4;
                    wr_be32(&mut buf[pos..], 0x2222_2222);
                    pos += 4;
                    wr_be16(&mut buf[pos..], next_fb_seq);
                    pos += 2;
                    wr_be16(&mut buf[pos..], count);
                    pos += 2;
                    buf[pos] = ((ref_64ms >> 16) & 0xFF) as u8;
                    pos += 1;
                    buf[pos] = ((ref_64ms >> 8) & 0xFF) as u8;
                    pos += 1;
                    buf[pos] = (ref_64ms & 0xFF) as u8;
                    pos += 1;
                    buf[pos] = fb_cnt;
                    pos += 1;
                    fb_cnt = fb_cnt.wrapping_add(1);

                    let mut syms = [0u8; 256];
                    let mut deltas = [0i16; 256];
                    let mut prev_r = ref_64ms as i64 * 64000;
                    for i in 0..count as usize {
                        let s = next_fb_seq.wrapping_add(i as u16);
                        let sl = &rx_ring[(s & 4095) as usize];
                        if !sl.valid || sl.seq != s || sl.recv_us > now_us {
                            syms[i] = 0;
                            deltas[i] = 0;
                        } else {
                            let mut d = (sl.recv_us - prev_r) / 250;
                            if (0..=255).contains(&d) {
                                syms[i] = 1;
                                deltas[i] = d as i16;
                                prev_r += d * 250;
                            } else {
                                d = d.clamp(-32768, 32767);
                                syms[i] = 2;
                                deltas[i] = d as i16;
                                prev_r += d * 250;
                            }
                        }
                    }
                    let mut i: u16 = 0;
                    while i < count {
                        let mut chunk: u16 = 0xC000;
                        let mut j: u16 = 0;
                        while j < 7 && (i + j) < count {
                            chunk |= ((syms[(i + j) as usize] & 3) as u16) << (12 - 2 * j);
                            j += 1;
                        }
                        wr_be16(&mut buf[pos..], chunk);
                        pos += 2;
                        i += 7;
                    }
                    for i in 0..count as usize {
                        if syms[i] == 1 {
                            buf[pos] = deltas[i] as u8;
                            pos += 1;
                        } else if syms[i] == 2 {
                            wr_be16(&mut buf[pos..], deltas[i] as u16);
                            pos += 2;
                        }
                    }
                    while (pos & 3) != 0 {
                        buf[pos] = 0;
                        pos += 1;
                    }
                    wr_be16(&mut buf[2..], ((pos / 4) - 1) as u16);
                    fb_q[fb_tail].len = pos;
                    fb_q[fb_tail].deliver_us = now_us + one_way_us;
                    fb_tail = next_tail;
                }
                next_fb_seq = end_seq;
                last_fb_us = now_us;
            }
        }
    }

    out.phase2_end_target_bps = bwe.allowed_bps;
    out
}

#[test]
fn wan_app_limited_burst_and_lan_ramp() {
    let mut rtt_bwe = Bwe::new(300_000, 60_000_000);
    rtt_bwe.on_rtt(0.0, 1_000_000);
    rtt_bwe.on_rtt(-5.0, 1_000_000);
    rtt_bwe.on_rtt(f64::NAN, 1_000_000);
    assert!(rtt_bwe.path.latest_millis == 0.0 && rtt_bwe.path.lowest_millis == 0.0);
    rtt_bwe.on_rtt(5.0, 1_000_000);
    assert!(rtt_bwe.path.latest_millis == 5.0 && rtt_bwe.path.lowest_millis == 5.0);
    rtt_bwe.on_rtt(210.0, 3_000_000);
    assert!(rtt_bwe.path.latest_millis == 210.0 && rtt_bwe.path.lowest_millis == 5.0);
    rtt_bwe.on_rtt(120.0, 6_000_000);
    assert!(rtt_bwe.path.lowest_millis == 5.0);
    rtt_bwe.on_rtt(120.0, 11_000_000);
    assert!(rtt_bwe.path.latest_millis == 120.0 && rtt_bwe.path.lowest_millis == 120.0);
    rtt_bwe.on_rtt(6.0, 12_000_000);
    assert!(rtt_bwe.path.latest_millis == 6.0 && rtt_bwe.path.lowest_millis == 6.0);

    // LAN (5 ms) to WAN (120 ms) transition ages out the stale LAN min_rtt.
    {
        let mut tr = Bwe::new(300_000, 60_000_000);
        let _ = tr.on_initial_rtt(5.0);
        assert!(tr.path.lowest_millis == 5.0);
        let mut t_us: i64 = 1_000_000;
        let mut seq: u16 = 1;
        for sec in 0..14 {
            tr.on_rtt(120.0, t_us);
            for f in 0..20 {
                let send_us = t_us + f as i64 * 50000;
                let s0 = seq;
                let mut deltas = [0u8; 8];
                for (p, d) in deltas.iter_mut().enumerate() {
                    tr.on_packet_sent(seq, send_us + p as i64 * 400, 1200, false);
                    seq = seq.wrapping_add(1);
                    *d = if p == 0 { 0 } else { 2 };
                }
                let mut fb = [0u8; 128];
                let ref_64ms = ((send_us + 60000) / 64000) as u32;
                let flen =
                    build_twcc_rl_small(&mut fb, s0, 8, ref_64ms, (sec * 20 + f) as u8, &deltas);
                let _ = tr.on_twcc_feedback(&fb[..flen], send_us + 120_000);
            }
            t_us += 1_000_000;
        }
        assert!(tr.path.lowest_millis >= 100.0);
        assert!(tr.allowed_bps <= 24_000_000);
    }

    // 107 ms WAN (22 Mbps bottleneck, 150 ms buffer): app-limited 12 Mbps, then 60 Mbps burst.
    let wan = run_two_phase_link_sim(107.0, 22e6, 150.0, 60_000_000, 10.0, 12e6, 5.0, 60e6);

    // High-capacity 107 ms WAN (50 Mbps): ramps when video demands it.
    let wan_hi = run_two_phase_link_sim(107.0, 50e6, 150.0, 60_000_000, 5.0, 12e6, 5.0, 45e6);

    // LAN (5 ms RTT, 100 Mbps): fast ramp preserved.
    let lan = run_two_phase_link_sim(5.0, 100e6, 150.0, 60_000_000, 4.0, 12e6, 3.0, 60e6);

    assert!(wan.phase1_end_target_bps <= 27_000_000);
    assert!(wan.phase2_lost_pkts <= 25);
    assert!(wan.phase2_peak_q_ms < 150.0);
    assert!(wan_hi.phase2_end_target_bps >= 35_000_000);
    assert!(lan.phase1_end_target_bps >= 45_000_000);
    assert!(lan.phase2_end_target_bps >= 50_000_000);
}
