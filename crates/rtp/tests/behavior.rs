//! Edge cases and error paths of the packetizer, the RTCP code and the slab.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use polter_rtp::*;

struct VecSink {
    buf: Vec<u8>,
    cap: usize,
    pkts: Vec<Vec<u8>>,
    fail_acquire_at: Option<usize>,
    fail_commit_at: Option<usize>,
}

impl VecSink {
    fn new(cap: usize) -> Self {
        VecSink {
            buf: vec![0; 2000],
            cap,
            pkts: Vec::new(),
            fail_acquire_at: None,
            fail_commit_at: None,
        }
    }
}

impl PacketSink for VecSink {
    fn reserve(&mut self) -> Option<&mut [u8]> {
        if self.fail_acquire_at == Some(self.pkts.len()) {
            return None;
        }
        Some(&mut self.buf[..self.cap])
    }
    fn submit(&mut self, len: usize) -> Result<(), RtpError> {
        if self.fail_commit_at == Some(self.pkts.len()) {
            return Err(RtpError::CommitFailed);
        }
        self.pkts.push(self.buf[..len].to_vec());
        Ok(())
    }
}

#[test]
fn sender_init_and_extension_ids() {
    let mut s = OutboundStream::new(1, 0xFF, 256);
    assert_eq!(s.payload_budget, 1180);
    assert_eq!(s.seq, 1);
    assert_eq!(s.header_len(), 12);
    assert_eq!(s.transport_cc_at(), 0);
    s.set_playout_delay(15);
    s.set_twcc(0);
    assert_eq!((s.playout_ext, s.transport_cc_ext), (0, 0));
    s.set_twcc(14);
    assert_eq!(s.header_len(), 20);
    assert_eq!(s.transport_cc_at(), 17);
    s.set_playout_delay(1);
    assert_eq!(s.header_len(), 24);
    assert_eq!(s.transport_cc_at(), 21);
    s.init(2, 3, 257);
    assert_eq!(
        (s.ssrc, s.pt, s.payload_budget, s.transport_cc_ext),
        (2, 3, 257, 0)
    );
}

#[test]
fn playout_delay_bands() {
    let s = OutboundStream::new(1, 96, 1180);
    s.update_playout_delay(10.0);
    assert_eq!(s.playout_bounds.load(Ordering::Relaxed), 2);
    s.update_playout_delay(17.0); // 15..20 ms keeps the current value
    assert_eq!(s.playout_bounds.load(Ordering::Relaxed), 2);
    s.update_playout_delay(f64::NAN);
    s.update_playout_delay(-1.0);
    s.update_playout_delay(0.0);
    assert_eq!(s.playout_bounds.load(Ordering::Relaxed), 2);
    s.update_playout_delay(20.0);
    assert_eq!(s.playout_bounds.load(Ordering::Relaxed), 10);
    s.update_playout_delay(2.9);
    assert_eq!(s.playout_bounds.load(Ordering::Relaxed), 0);
}

#[test]
fn playout_delay_extension_bytes_and_payload_type_mask() {
    let mut s = OutboundStream::new(0x01020304, 0xE1, 1180);
    s.set_playout_delay(9);
    s.update_playout_delay(30.0);
    let mut sink = VecSink::new(1468);
    let frame = [0, 0, 1, 0x41, 0xAB];
    assert_eq!(
        packetize_h264(&mut s, &frame, false, 7, false, &[], &[], &mut sink),
        Ok(1)
    );
    let p = &sink.pkts[0];
    assert_eq!(
        &p[..],
        &[
            0x90,
            0x80 | 0x61,
            0,
            1,
            0,
            0,
            0,
            7,
            1,
            2,
            3,
            4,
            0xBE,
            0xDE,
            0,
            1,
            0x92,
            0x00,
            0x00,
            0x0A,
            0x41,
            0xAB
        ]
    );
    assert_eq!(
        (s.seq, s.packet_count, s.octet_count, s.last_ticks),
        (2, 1, 2, 7)
    );
}

#[test]
fn packetize_errors_and_empty_frames() {
    let mut s = OutboundStream::new(1, 96, 1180);
    let mut sink = VecSink::new(1468);
    assert_eq!(
        packetize_h264(&mut s, &[], true, 0, false, &[], &[], &mut sink),
        Err(RtpError::InvalidInput)
    );
    assert_eq!(
        packetize_h265(&mut s, &[], true, 0, false, &[], &[], &[], &mut sink),
        Err(RtpError::InvalidInput)
    );
    // No start code: no packets, and no STAP-A even on a keyframe.
    assert_eq!(
        packetize_h264(
            &mut s,
            &[1, 2, 3, 4],
            false,
            0,
            true,
            &[0x67],
            &[0x68],
            &mut sink
        ),
        Ok(0)
    );
    // Start code with nothing after it.
    assert_eq!(
        packetize_h264(&mut s, &[0, 0, 0, 1], false, 0, false, &[], &[], &mut sink),
        Ok(0)
    );
    assert!(sink.pkts.is_empty());
    assert_eq!(s.seq, 1);

    // A buffer too small fails before the sequence number moves.
    let mut small = VecSink::new(20);
    let frame = [
        0, 0, 0, 20, 0x41, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19,
    ];
    assert_eq!(
        packetize_h264(&mut s, &frame, true, 0, false, &[], &[], &mut small),
        Err(RtpError::NoBuffer)
    );
    assert_eq!(s.seq, 1);

    // A refused commit fails after the sequence number moved, without counting the packet.
    let mut refuse = VecSink::new(1468);
    refuse.fail_commit_at = Some(0);
    assert_eq!(
        packetize_h264(&mut s, &frame, true, 0, false, &[], &[], &mut refuse),
        Err(RtpError::CommitFailed)
    );
    assert_eq!((s.seq, s.packet_count), (2, 0));

    // No buffer mid-frame: earlier packets stay emitted, the call fails.
    let mut s = OutboundStream::new(1, 96, 1180);
    let mut mid = VecSink::new(1468);
    mid.fail_acquire_at = Some(1);
    let mut big = vec![0u8; 4 + 3000];
    big[2..5].copy_from_slice(&[0x0B, 0xB8, 0x65]);
    assert_eq!(
        packetize_h264(&mut s, &big, true, 0, false, &[], &[], &mut mid),
        Err(RtpError::NoBuffer)
    );
    assert_eq!(mid.pkts.len(), 1);
}

#[test]
fn sequence_number_wraps() {
    let mut s = OutboundStream::new(1, 96, 1180);
    s.seq = 0xFFFF;
    let mut sink = VecSink::new(1468);
    let frame = [0, 0, 0, 1, 0x41, 0, 0, 0, 1, 0x41];
    assert_eq!(
        packetize_h264(&mut s, &frame, true, 0, false, &[], &[], &mut sink),
        Ok(2)
    );
    assert_eq!(&sink.pkts[0][2..4], &[0xFF, 0xFF]);
    assert_eq!(&sink.pkts[1][2..4], &[0x00, 0x00]);
}

#[test]
fn hevc_ap_tid_and_short_parameter_sets() {
    let mut s = OutboundStream::new(1, 96, 1180);
    let mut sink = VecSink::new(1468);
    // All TIDs 0 -> AP TID 1; F bit from any parameter set.
    let frame = [0, 0, 0, 3, 0x02, 0x01, 0xAA];
    let r = packetize_h265(
        &mut s,
        &frame,
        true,
        0,
        true,
        &[0x40, 0x00],
        &[0xC2, 0x00, 5],
        &[0x44, 0x00],
        &mut sink,
    );
    assert_eq!(r, Ok(2));
    assert_eq!(&sink.pkts[0][12..14], &[0x80 | 0x60, 0x01]);
    // A 1-byte parameter set forces three single-NAL packets.
    let mut sink = VecSink::new(1468);
    let r = packetize_h265(
        &mut s,
        &frame,
        true,
        0,
        true,
        &[0x40],
        &[0x42, 0x01],
        &[0x44, 0x01],
        &mut sink,
    );
    assert_eq!(r, Ok(4));
    assert_eq!(sink.pkts[0].len(), 13);
}

#[test]
fn rtx_without_twcc_stamp_and_short_input() {
    let pkt: Vec<u8> = (0u8..20).collect();
    let mut out = [0u8; 64];
    // twcc_offset below 16 is not stamped.
    let n = write_repair_packet(&pkt, 12, 8, 0xFF, 0x01020304, 0x0A0B, 15, 0xFFFF, &mut out);
    assert_eq!(n, Ok(22));
    assert_eq!(
        &out[..22],
        &[0, 0x7F, 0x0A, 0x0B, 4, 5, 6, 7, 1, 2, 3, 4, 2, 3, 12, 13, 14, 15, 16, 17, 18, 19]
    );
    // An original shorter than the given lengths is refused instead of read past.
    assert_eq!(
        write_repair_packet(&pkt, 12, 9, 0, 0, 0, 0, 0, &mut out),
        Err(RtpError::InvalidInput)
    );
}

#[test]
fn sr_errors_and_no_extrapolation() {
    let mut s = OutboundStream::new(0xAABBCCDD, 96, 1180);
    s.last_ticks = 0xFFFF_FFF0;
    s.packet_count = 3;
    s.octet_count = 4;
    let mut out = [0u8; 28];
    assert_eq!(
        write_sender_report(&s, 0, 0, &mut out[..27]),
        Err(RtpError::InvalidInput)
    );
    assert_eq!(
        write_sender_report_at_rate(&s, 0, 0, 0, &mut out),
        Err(RtpError::InvalidInput)
    );
    // last_rtp_mono_ms == 0: no extrapolation.
    assert_eq!(write_sender_report(&s, 1_500_000, 99_999, &mut out), Ok(28));
    assert_eq!(&out[..8], &[0x80, 200, 0, 6, 0xAA, 0xBB, 0xCC, 0xDD]);
    assert_eq!(&out[8..12], &(2_208_988_801u32).to_be_bytes());
    assert_eq!(&out[12..16], &0x8000_0000u32.to_be_bytes());
    assert_eq!(
        &out[16..28],
        &[0xFF, 0xFF, 0xFF, 0xF0, 0, 0, 0, 3, 0, 0, 0, 4]
    );
    // Extrapolation wraps the 32-bit timestamp.
    s.last_ticks_millis = 1;
    assert_eq!(write_sender_report(&s, 0, 2, &mut out), Ok(28));
    assert_eq!(
        &out[16..20],
        &(0xFFFF_FFF0u32.wrapping_add(90)).to_be_bytes()
    );
}

#[test]
fn rtcp_parse_edges() {
    // Too short.
    let ev = read_compound(&[0x81, 201, 0, 0, 0, 0, 0], 1, 0, None);
    assert!(!ev.saw_report);
    // FIR without state fires every time.
    let fir = [
        0x84, 206, 0, 4, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 9, 5, 0, 0, 0,
    ];
    assert!(read_compound(&fir, 9, 0, None).saw_fir);
    assert!(read_compound(&fir, 9, 0, None).saw_fir);
    let mut st = FirTracker::default();
    assert!(read_compound(&fir, 9, 0, Some(&mut st)).saw_fir);
    assert_eq!(
        st,
        FirTracker {
            primed: true,
            last_command: 5
        }
    );
    assert!(!read_compound(&fir, 9, 0, Some(&mut st)).saw_fir);
    // Wrong version stops parsing.
    let mut bad = fir;
    bad[0] = 0x44;
    assert!(!read_compound(&bad, 9, 0, None).saw_fir);
    // RR whose LSR is in the future gives no RTT; RR with LSR 0 gives none either.
    let mut rr = [0u8; 32];
    rr[0] = 0x81;
    rr[1] = 201;
    rr[3] = 7;
    rr[8..12].copy_from_slice(&7u32.to_be_bytes());
    rr[24..28].copy_from_slice(&0x7E81_0000u32.to_be_bytes());
    let ev = read_compound(&rr, 7, 0, None);
    assert!(ev.saw_report);
    assert_eq!(ev.round_trip_millis, 0.0);
    // NACK for another SSRC is ignored; TWCC shorter than 20 bytes is ignored.
    let nack = [0x81, 205, 0, 3, 0, 0, 0, 1, 0, 0, 0, 2, 0, 1, 0, 0];
    assert!(!read_compound(&nack, 3, 0, None).saw_nack);
    let twcc = [0x8F, 205, 0, 3, 0, 0, 0, 1, 0, 0, 0, 2, 0, 1, 0, 0];
    assert!(!read_compound(&twcc, 3, 0, None).saw_transport_cc);
}

#[test]
fn slab_abandoned_write_and_misuse() {
    let slab = Slab::new();
    {
        let w = slab.acquire_write().expect("slot");
        assert_eq!(w.idx(), 0);
        // A second acquire while the first handle lives is refused, not deadlocked.
        assert!(slab.acquire_write().is_none());
    }
    // Dropping without commit publishes nothing; the same slot comes back.
    assert!(slab.peek_slot().is_none());
    let mut w = slab.acquire_write().expect("slot");
    assert_eq!(w.idx(), 0);
    w.data_mut()[..3].copy_from_slice(&[1, 2, 3]);
    slab.commit_write_ex(w, 3, 12, 0, 77);
    let mut r = slab.peek_slot().expect("slot");
    assert_eq!((r.idx(), r.len(), r.queued_millis()), (0, 3, 77));
    assert_eq!(r.slot().preamble_len, 12);
    // The consumer rewrites the slot in place; peeking again sees the rewrite.
    r.slot_mut().len = 2;
    drop(r);
    let r = slab.peek_read().expect("slot");
    assert_eq!(r.data(), &[1, 2]);
    slab.release_read(r);
    assert!(slab.peek_slot().is_none());
    slab.add_drops(5);
    assert_eq!(slab.drops(), 5);
    let mut slab = slab;
    slab.init();
    assert_eq!(slab.drops(), 0);
}

#[test]
fn slab_spsc_across_threads() {
    let slab = Arc::new(Slab::new());
    let prod = Arc::clone(&slab);
    const N: u32 = 100_000;
    let t = std::thread::spawn(move || {
        let mut i = 0u32;
        while i < N {
            if let Some(mut w) = prod.acquire_write() {
                w.data_mut()[..4].copy_from_slice(&i.to_le_bytes());
                prod.commit_write(w, 4, i as u64);
                i += 1;
            } else {
                std::thread::yield_now();
            }
        }
    });
    let mut expected = 0u32;
    while expected < N {
        if let Some(r) = slab.peek_read() {
            assert_eq!(
                u32::from_le_bytes(r.data()[..4].try_into().unwrap()),
                expected
            );
            assert_eq!(r.queued_millis(), expected as u64);
            slab.release_read(r);
            expected += 1;
        } else {
            std::thread::yield_now();
        }
    }
    t.join().unwrap();
    assert!(slab.peek_read().is_none());
}

#[test]
fn padding_only_packet_layout() {
    let mut out = [0u8; 300];
    let n = write_padding_packet(
        97,
        0x0102_0304,
        0x0A0B,
        0x1122_3344,
        3,
        0xBEEF,
        200,
        &mut out,
    );
    assert_eq!(n, Ok(220));
    assert_eq!(
        &out[..20],
        &[
            0xB0, 97, 0x0A, 0x0B, 0x11, 0x22, 0x33, 0x44, 1, 2, 3, 4, 0xBE, 0xDE, 0, 1, 0x31, 0xBE,
            0xEF, 0
        ]
    );
    assert_eq!(usize::from(PADDING_TRANSPORT_CC_AT), 17);
    assert!(out[20..219].iter().all(|&b| b == 0));
    assert_eq!(out[219], 200);
    // The largest padding fits the one-octet count.
    assert_eq!(
        write_padding_packet(97, 1, 1, 0, 3, 1, MAX_PADDING_LEN, &mut out),
        Ok(20 + MAX_PADDING_LEN)
    );
    assert_eq!(out[20 + MAX_PADDING_LEN - 1], 255);
    // Bad extension id, zero or oversized padding, or a short buffer are refused.
    for (ext, len, cap) in [
        (0, 10, 300),
        (15, 10, 300),
        (3, 0, 300),
        (3, 256, 300),
        (3, 10, 29),
    ] {
        assert_eq!(
            write_padding_packet(97, 1, 1, 0, ext, 1, len, &mut out[..cap]),
            Err(RtpError::InvalidInput)
        );
    }
}
