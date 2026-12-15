//! Packetizer, RTCP and slab scenarios with fixed inputs and expected values.

use polter_rtp::*;

struct CapCtx<'a> {
    slab: &'a Slab,
    cur: Option<SlabWriter<'a>>,
    pkts: Vec<Vec<u8>>,
}

impl<'a> CapCtx<'a> {
    fn new(slab: &'a Slab) -> Self {
        CapCtx {
            slab,
            cur: None,
            pkts: Vec::new(),
        }
    }
}

impl PacketSink for CapCtx<'_> {
    fn acquire_buf(&mut self) -> Option<&mut [u8]> {
        self.cur = None;
        let w = self.slab.acquire_write();
        assert!(w.is_some());
        self.cur = w;
        let w = self.cur.as_mut()?;
        assert_eq!(w.data_mut().as_ptr() as usize % 4, 0);
        Some(&mut w.data_mut()[..SLAB_SLOT_SIZE - 32])
    }

    fn commit_buf(&mut self, len: usize) -> Result<(), RtpError> {
        let w = self.cur.take().ok_or(RtpError::CommitFailed)?;
        self.slab.commit_write(w, len as u16, 1234);
        let r = self.slab.peek_read().ok_or(RtpError::CommitFailed)?;
        assert!(r.len() == len as u16 && r.enqueue_ms() == 1234);
        assert!(self.pkts.len() < 160);
        self.pkts.push(r.data().to_vec());
        self.slab.release_read(r);
        Ok(())
    }
}

fn be32(p: &[u8]) -> u32 {
    u32::from_be_bytes([p[0], p[1], p[2], p[3]])
}

#[test]
fn slab_capacity_drops_and_wraparound() {
    assert_eq!(SLAB_SLOTS, 1024);
    let slab = Slab::new();

    // Fill all 1024 slots.
    for seq in 0..SLAB_SLOTS {
        let mut w = slab.acquire_write().expect("slot");
        assert_eq!(w.data_mut().as_ptr() as usize % 4, 0);
        w.data_mut()[..4].copy_from_slice(&seq.to_ne_bytes());
        slab.commit_write(w, 4, 1000 + seq as u64);
    }
    assert_eq!(slab.drops(), 0);

    // Acquisitions past capacity fail and count drops.
    assert!(slab.acquire_write().is_none());
    assert!(slab.acquire_write().is_none());
    assert_eq!(slab.drops(), 2);

    // Drain the first 512 slots in FIFO order.
    for expected in 0..512u32 {
        let r = slab.peek_read().expect("slot");
        assert!(r.len() == 4 && r.enqueue_ms() == 1000 + expected as u64);
        assert_eq!(
            u32::from_ne_bytes(r.data()[..4].try_into().unwrap()),
            expected
        );
        slab.release_read(r);
    }

    // Enqueue 512 more across the ring wraparound (1024..1535).
    for seq in 1024..1536u32 {
        let mut w = slab.acquire_write().expect("slot");
        assert_eq!(w.data_mut().as_ptr() as usize % 4, 0);
        w.data_mut()[..4].copy_from_slice(&seq.to_ne_bytes());
        slab.commit_write(w, 4, 1000 + seq as u64);
    }
    assert_eq!(slab.drops(), 2);
    assert!(slab.acquire_write().is_none());
    assert_eq!(slab.drops(), 3);

    // Drain the remaining 1024 (512..1535) in exact wraparound order.
    for expected in 512..1536u32 {
        let r = slab.peek_read().expect("slot");
        assert!(r.len() == 4 && r.enqueue_ms() == 1000 + expected as u64);
        assert_eq!(
            u32::from_ne_bytes(r.data()[..4].try_into().unwrap()),
            expected
        );
        slab.release_read(r);
    }
    assert!(slab.peek_read().is_none());
}

#[test]
fn packetizer_rtcp_rtx_end_to_end() {
    let mut sender = RtpSender::new(0xAABBCCDD, 104, 1180);
    let slab = Slab::new();
    let mut cap = CapCtx::new(&slab);

    // 1. Keyframe with SPS+PPS + 3000-byte IDR -> STAP-A + 3 FU-A.
    let mut sps = [0x42u8; 16];
    sps[0] = 0x47;
    let mut pps = [0x24u8; 8];
    pps[0] = 0x28;
    let mut avcc_idr = vec![0u8; 4 + 3000];
    avcc_idr[2] = (3000 >> 8) as u8;
    avcc_idr[3] = (3000 & 0xFF) as u8;
    avcc_idr[4] = 0x65;
    for i in 1..3000usize {
        avcc_idr[4 + i] = (i & 0xFF) as u8;
    }
    let pkts = h264_packetize_frame(
        &mut sender,
        &avcc_idr,
        true,
        90000,
        true,
        &sps,
        &pps,
        &mut cap,
    );
    assert_eq!(pkts, Ok(4));
    assert_eq!(cap.pkts.len(), 4);
    let p = &cap.pkts;
    assert_eq!(p[0][1] & 0x80, 0);
    assert_eq!(p[0][1] & 0x7F, 104);
    assert_eq!(p[0][12], 0x40 | 24);
    assert!(p[1][12] & 0x1F == 28 && p[1][13] & 0xE0 == 0x80 && p[1][13] & 0x1F == 5);
    assert!(p[2][1] & 0x80 == 0 && p[2][13] & 0xC0 == 0x00);
    assert!(p[3][1] & 0x80 == 0x80 && p[3][13] & 0xC0 == 0x40);

    // 2. AVCC first NAL of 300 bytes (00 00 01 2C) is not mistaken for Annex B.
    let mut avcc_300 = vec![0x55u8; 4 + 300];
    avcc_300[..5].copy_from_slice(&[0x00, 0x00, 0x01, 0x2C, 0x41]);
    cap.pkts.clear();
    let pkts = h264_packetize_frame(
        &mut sender,
        &avcc_300,
        true,
        91000,
        false,
        &[],
        &[],
        &mut cap,
    );
    assert!(pkts == Ok(1) && cap.pkts.len() == 1);
    assert_eq!(cap.pkts[0].len(), 12 + 300);
    assert_eq!(cap.pkts[0][12], 0x41);

    // 3. AVCC first NAL of 1 byte (00 00 00 01) is not mistaken for Annex B.
    let mut avcc_1 = [0u8; 4 + 1 + 4 + 10];
    avcc_1[3] = 1;
    avcc_1[4] = 0x09;
    avcc_1[8] = 10;
    avcc_1[9] = 0x41;
    avcc_1[10..19].fill(0x77);
    cap.pkts.clear();
    let pkts = h264_packetize_frame(&mut sender, &avcc_1, true, 92000, false, &[], &[], &mut cap);
    assert!(pkts == Ok(2) && cap.pkts.len() == 2);
    assert!(cap.pkts[0].len() == 13 && cap.pkts[0][12] == 0x09 && cap.pkts[0][1] & 0x80 == 0);
    assert!(cap.pkts[1].len() == 22 && cap.pkts[1][12] == 0x41 && cap.pkts[1][1] & 0x80 == 0x80);

    // 4. Adversarial AVCC: 0xFFFFFFFF length and truncated length.
    let avcc_overflow = [0xFF, 0xFF, 0xFF, 0xFF, 0x41, 0x00, 0x00, 0x00];
    cap.pkts.clear();
    let pkts = h264_packetize_frame(
        &mut sender,
        &avcc_overflow,
        true,
        92500,
        false,
        &[],
        &[],
        &mut cap,
    );
    assert!(pkts == Ok(0) && cap.pkts.is_empty());
    let avcc_trunc = [0x00, 0x00, 0x01, 0x00, 0x41, 0x00, 0x00, 0x00];
    let pkts = h264_packetize_frame(
        &mut sender,
        &avcc_trunc,
        true,
        92600,
        false,
        &[],
        &[],
        &mut cap,
    );
    assert!(pkts == Ok(0) && cap.pkts.is_empty());

    // 5. 100 NALs in one AVCC frame.
    let mut many = vec![0u8; 100 * 8];
    for i in 0..100usize {
        many[i * 8..i * 8 + 8].copy_from_slice(&[0, 0, 0, 4, 0x41, i as u8, 0xAA, 0xBB]);
    }
    cap.pkts.clear();
    let pkts = h264_packetize_frame(&mut sender, &many, true, 93000, false, &[], &[], &mut cap);
    assert!(pkts == Ok(100) && cap.pkts.len() == 100);
    for pk in &cap.pkts[..99] {
        assert_eq!(pk[1] & 0x80, 0);
    }
    assert_eq!(cap.pkts[99][1] & 0x80, 0x80);

    // 6. Annex B P-frame with the playout-delay extension (id 5).
    sender.set_playout_delay(5);
    let mut annexb_p = vec![0xAAu8; 4 + 200];
    annexb_p[..5].copy_from_slice(&[0, 0, 0, 1, 0x41]);
    cap.pkts.clear();
    let pkts = h264_packetize_frame(
        &mut sender,
        &annexb_p,
        false,
        94000,
        false,
        &[],
        &[],
        &mut cap,
    );
    assert!(pkts == Ok(1) && cap.pkts.len() == 1);
    let p0 = &cap.pkts[0];
    assert_eq!(p0[0], 0x90);
    assert_eq!(p0[1] & 0x80, 0x80);
    assert!(p0[12] == 0xBE && p0[13] == 0xDE);
    assert!(p0[14] == 0x00 && p0[15] == 0x01);
    assert_eq!(p0[16], (5 << 4) | 2);
    assert!(p0[17] == 0 && p0[18] == 0 && p0[19] == 0);
    assert_eq!(p0[20], 0x41);
    assert_eq!(p0.len(), 20 + 200);

    // 7. RTCP SR with clock extrapolation, then PLI / FIR handling.
    sender.last_rtp_mono_ms = 10000;
    let mut sr = [0u8; 64];
    let sr_len = rtcp_build_sr(&sender, 1_700_000_000_000_000, 10500, &mut sr);
    assert!(sr_len == Ok(28) && sr[1] == 200);
    assert_eq!(be32(&sr[16..]), 94000u32 + 500 * 90);

    let mut fir_state = RtcpFirState::default();
    let now = 1_700_000_000_000_000u64;

    let trunc_rtcp = [0x81, 206, 0x00, 0x02, 0x00, 0x00];
    let ev = rtcp_parse_compound(&trunc_rtcp, 0xAABBCCDD, now, Some(&mut fir_state));
    assert!(!ev.got_pli && !ev.got_fir && !ev.got_rr);

    let fb_wrong: [u8; 32] = [
        0x81, 206, 0x00, 0x02, 0x00, 0x00, 0x00, 0x01, 0x11, 0x22, 0x33, 0x44, 0x84, 206, 0x00,
        0x04, 0x00, 0x00, 0x00, 0x01, 0x11, 0x22, 0x33, 0x44, 0x11, 0x22, 0x33, 0x44, 0x01, 0x00,
        0x00, 0x00,
    ];
    let ev = rtcp_parse_compound(&fb_wrong, 0xAABBCCDD, now, Some(&mut fir_state));
    assert!(!ev.got_pli && !ev.got_fir);

    let mut fb_ok: [u8; 32] = [
        0x81, 206, 0x00, 0x02, 0x00, 0x00, 0x00, 0x01, 0xAA, 0xBB, 0xCC, 0xDD, 0x84, 206, 0x00,
        0x04, 0x00, 0x00, 0x00, 0x01, 0xAA, 0xBB, 0xCC, 0xDD, 0xAA, 0xBB, 0xCC, 0xDD, 0x01, 0x00,
        0x00, 0x00,
    ];
    let ev = rtcp_parse_compound(&fb_ok, 0xAABBCCDD, now, Some(&mut fir_state));
    assert!(ev.got_pli && ev.got_fir);

    let ev = rtcp_parse_compound(&fb_ok[12..32], 0xAABBCCDD, now, Some(&mut fir_state));
    assert!(!ev.got_fir);

    fb_ok[28] = 0x02;
    let ev = rtcp_parse_compound(&fb_ok[12..32], 0xAABBCCDD, now, Some(&mut fir_state));
    assert!(ev.got_fir);

    // 9. Playout-delay + TWCC extensions, HEVC AP + FU, NACK parsing and RTX building.
    let mut hevc_sender = RtpSender::new(0xCAFEBABE, 108, 1180);
    hevc_sender.set_playout_delay(5);
    hevc_sender.set_twcc(3);
    assert_eq!(hevc_sender.header_len(), 24);
    assert_eq!(hevc_sender.twcc_offset(), 21);

    let vps = [
        0x40, 0x01, 0x0C, 0x01, 0xFF, 0xFF, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00,
    ];
    let hsps = [0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90];
    let hpps = [0x44, 0x01, 0xC1, 0x72, 0xB4, 0x62, 0x40, 0x00];
    let mut hvcc_idr = vec![0u8; 4 + 2600];
    hvcc_idr[2] = (2600 >> 8) as u8;
    hvcc_idr[3] = (2600 & 0xFF) as u8;
    hvcc_idr[4] = 19 << 1;
    hvcc_idr[5] = 0x01;
    for i in 2..2600usize {
        hvcc_idr[4 + i] = (i & 0xFF) as u8;
    }
    cap.pkts.clear();
    let pkts = h265_packetize_frame(
        &mut hevc_sender,
        &hvcc_idr,
        true,
        180000,
        true,
        &vps,
        &hsps,
        &hpps,
        &mut cap,
    );
    assert!(pkts == Ok(4) && cap.pkts.len() == 4);
    let p = &cap.pkts;
    assert_eq!(p[0][0], 0x90);
    assert!(p[0][12] == 0xBE && p[0][13] == 0xDE);
    assert!(p[0][14] == 0x00 && p[0][15] == 0x02);
    assert_eq!(p[0][16], (5 << 4) | 2);
    assert_eq!(p[0][20], (3 << 4) | 1);
    assert_eq!(p[0][23], 0x00);
    assert_eq!((p[0][24] >> 1) & 0x3F, 48);
    assert_eq!(p[0][25] & 0x07, 1);
    assert_eq!(p[0][1] & 0x80, 0);
    for pk in &p[1..4] {
        assert!((pk[24] >> 1) & 0x3F == 49 && pk[25] & 0x07 == 1);
    }
    assert_eq!(p[1][26], 0x80 | 19);
    assert!(p[2][26] == 19 && p[2][1] & 0x80 == 0);
    assert!(p[3][26] == (0x40 | 19) && p[3][1] & 0x80 == 0x80);

    let mut reassembled = Vec::new();
    for pk in &p[1..4] {
        assert!(pk.len() > 27);
        reassembled.extend_from_slice(&pk[27..]);
    }
    assert_eq!(reassembled.len(), 2600 - 2);
    assert_eq!(&reassembled[..], &hvcc_idr[6..]);

    // RFC 4588 RTX from packet 1.
    let mut rtx_out = [0u8; 1500];
    let orig_hdr = 24usize;
    let orig_pay = p[1].len() - orig_hdr;
    let rtx_len = rtp_build_rtx_packet(
        &p[1],
        orig_hdr,
        orig_pay,
        109,
        0xDEADBEEF,
        42,
        21,
        0x1234,
        &mut rtx_out,
    );
    assert_eq!(rtx_len, Ok(orig_hdr + 2 + orig_pay));
    assert_eq!(rtx_out[1] & 0x7F, 109);
    assert!(rtx_out[2] == 0 && rtx_out[3] == 42);
    assert_eq!(&rtx_out[8..12], &[0xDE, 0xAD, 0xBE, 0xEF]);
    assert!(rtx_out[21] == 0x12 && rtx_out[22] == 0x34);
    assert!(rtx_out[24] == p[1][2] && rtx_out[25] == p[1][3]);
    assert_eq!(&rtx_out[26..26 + orig_pay], &p[1][24..]);

    // Generic NACK: PID=500, BLP=0x0005 -> 500, 501, 503.
    let nack_pkt = [
        0x81, 205, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0xCA, 0xFE, 0xBA, 0xBE, 0x01, 0xF4, 0x00,
        0x05,
    ];
    let ev = rtcp_parse_compound(&nack_pkt, 0xCAFEBABE, now, Some(&mut fir_state));
    assert!(ev.got_nack);
    assert_eq!(ev.nack_seq_count, 3);
    assert_eq!(ev.nacks(), &[500, 501, 503]);

    // 10. NACK PID wraparound and the 256-entry cap.
    let nack_wrap = [
        0x81, 205, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0xCA, 0xFE, 0xBA, 0xBE, 0xFF, 0xFF, 0x00,
        0x05,
    ];
    let ev = rtcp_parse_compound(&nack_wrap, 0xCAFEBABE, now, Some(&mut fir_state));
    assert!(ev.got_nack && ev.nack_seq_count == 3);
    assert_eq!(ev.nacks(), &[0xFFFF, 0x0000, 0x0002]);

    let mut nack_huge = [0u8; 12 + 20 * 4];
    nack_huge[0] = 0x81;
    nack_huge[1] = 205;
    let huge_words = (nack_huge.len() / 4 - 1) as u16;
    nack_huge[2..4].copy_from_slice(&huge_words.to_be_bytes());
    nack_huge[8..12].copy_from_slice(&[0xCA, 0xFE, 0xBA, 0xBE]);
    for i in 0..20usize {
        let pid = (i * 20) as u16;
        nack_huge[12 + i * 4..14 + i * 4].copy_from_slice(&pid.to_be_bytes());
        nack_huge[14 + i * 4] = 0xFF;
        nack_huge[15 + i * 4] = 0xFF;
    }
    let ev = rtcp_parse_compound(&nack_huge, 0xCAFEBABE, now, Some(&mut fir_state));
    assert!(ev.got_nack && ev.nack_seq_count == MAX_NACK_SEQS);

    // 11. RTX with too small an output or a header shorter than 12 bytes is rejected.
    assert!(rtp_build_rtx_packet(
        &p[1],
        orig_hdr,
        orig_pay,
        109,
        0xDEADBEEF,
        42,
        21,
        0x1234,
        &mut rtx_out[..orig_hdr + 2 + orig_pay - 1],
    )
    .is_err());
    assert!(rtp_build_rtx_packet(
        &p[1],
        8,
        orig_pay,
        109,
        0xDEADBEEF,
        42,
        21,
        0x1234,
        &mut rtx_out
    )
    .is_err());

    // 12. HEVC 1-byte and 2-byte NALs, and oversized parameter sets falling back from AP.
    let hevc_tiny = [0, 0, 0, 1, 0x46, 0, 0, 0, 2, 0x02, 0x01];
    cap.pkts.clear();
    let pkts = h265_packetize_frame(
        &mut hevc_sender,
        &hevc_tiny,
        true,
        181000,
        false,
        &[],
        &[],
        &[],
        &mut cap,
    );
    assert!(pkts == Ok(2) && cap.pkts.len() == 2);
    assert!(cap.pkts[0].len() == 25 && cap.pkts[0][1] & 0x80 == 0);
    assert!(cap.pkts[1].len() == 26 && cap.pkts[1][1] & 0x80 == 0x80);

    let mut big_vps = [0x40u8; 500];
    big_vps[1] = 0x01;
    let mut big_sps = [0x42u8; 500];
    big_sps[1] = 0x01;
    let mut big_pps = [0x44u8; 500];
    big_pps[1] = 0x01;
    let mut small_idr = [0x99u8; 4 + 16];
    small_idr[..6].copy_from_slice(&[0, 0, 0, 16, 19 << 1, 0x01]);
    cap.pkts.clear();
    let pkts = h265_packetize_frame(
        &mut hevc_sender,
        &small_idr,
        true,
        182000,
        true,
        &big_vps,
        &big_sps,
        &big_pps,
        &mut cap,
    );
    assert!(pkts == Ok(4) && cap.pkts.len() == 4);
    assert!(cap.pkts[0].len() == 524 && cap.pkts[0][24] == 0x40);
    assert!(cap.pkts[1].len() == 524 && cap.pkts[1][24] == 0x42);
    assert!(cap.pkts[2].len() == 524 && cap.pkts[2][24] == 0x44);
    assert!(cap.pkts[3].len() == 40 && cap.pkts[3][1] & 0x80 == 0x80);
}
