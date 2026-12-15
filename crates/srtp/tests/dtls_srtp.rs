//! SRTP/SRTCP tests: RFC 3711 known-answer vector, edge cases, round trips.

use aes::cipher::{KeyIvInit, StreamCipher};
use polter_srtp::{hmac_sha1, srtp_global_init, Srtp, SrtpKeys, SRTP_AES128_CM_HMAC_SHA1_80};

fn test_aes128_ctr(key: &[u8; 16], iv: &[u8; 16], data: &mut [u8]) {
    let mut c = ctr::Ctr128BE::<aes::Aes128>::new(key.into(), iv.into());
    c.apply_keystream(data);
}

#[allow(clippy::too_many_arguments)]
fn build_rtp_packet(
    buf: &mut [u8],
    ssrc: u32,
    seq: u16,
    ts: u32,
    csrc_count: u8,
    with_ext: bool,
    payload: &[u8],
) -> usize {
    buf[0] = 0x80 | if with_ext { 0x10 } else { 0x00 } | (csrc_count & 0x0F);
    buf[1] = 0xE8; // M=1, PT=104
    buf[2..4].copy_from_slice(&seq.to_be_bytes());
    buf[4..8].copy_from_slice(&ts.to_be_bytes());
    buf[8..12].copy_from_slice(&ssrc.to_be_bytes());
    let mut pos = 12;
    for i in 0..csrc_count {
        buf[pos..pos + 4].copy_from_slice(&[0xAA, 0xBB, 0xCC, i]);
        pos += 4;
    }
    if with_ext {
        // RFC 8285 one-byte header extension: profile 0xBEDE, length = 2 words
        buf[pos..pos + 12].copy_from_slice(&[
            0xBE, 0xDE, 0x00, 0x02, 0x12, 0x00, 0x05, 0x21, 0x00, 0x01, 0x00, 0x00,
        ]);
        pos += 12;
    }
    buf[pos..pos + payload.len()].copy_from_slice(payload);
    pos + payload.len()
}

/// Key pair where `a` protects and `b` unprotects (a.local == b.remote and vice versa).
fn key_pair() -> (SrtpKeys, SrtpKeys) {
    let mut a = SrtpKeys {
        profile: SRTP_AES128_CM_HMAC_SHA1_80,
        local_key_len: 30,
        remote_key_len: 30,
        ..SrtpKeys::default()
    };
    for i in 0..30 {
        a.local_key[i] = (0x11u8).wrapping_mul(i as u8).wrapping_add(3);
        a.remote_key[i] = (0x2Du8).wrapping_mul(i as u8) ^ 0x5A;
    }
    let mut b = a.clone();
    b.local_key = a.remote_key;
    b.remote_key = a.local_key;
    (a, b)
}

#[test]
fn global_init() {
    assert!(srtp_global_init().is_ok());
}

#[test]
fn create_rejects_short_keys() {
    let (mut a, _) = key_pair();
    a.local_key_len = 29;
    assert!(Srtp::create(&a).is_err());
    let (mut a, _) = key_pair();
    a.remote_key_len = 29;
    assert!(Srtp::create(&a).is_err());
}

/// RFC 3711 Appendix B.3 key derivation and exact ciphertext/auth tag output.
#[test]
fn rfc3711_known_answer_vector() {
    let master_key_salt: [u8; 30] = [
        0xE1, 0xF9, 0x7A, 0x0D, 0x3E, 0x01, 0x8B, 0xE0, 0xD6, 0x4F, 0xA3, 0x2C, 0x06, 0xDE, 0x41,
        0x39, 0x0E, 0xC6, 0x75, 0xAD, 0x49, 0x8A, 0xFE, 0xEB, 0xB6, 0x96, 0x0B, 0x3A, 0xAB, 0xE6,
    ];
    let exp_k_e: [u8; 16] = [
        0xC6, 0x1E, 0x7A, 0x93, 0x74, 0x4F, 0x39, 0xEE, 0x10, 0x73, 0x4A, 0xFE, 0x3F, 0xF7, 0xA0,
        0x87,
    ];
    let exp_k_a: [u8; 20] = [
        0xCE, 0xBE, 0x32, 0x1F, 0x6F, 0xF7, 0x71, 0x6B, 0x6F, 0xD4, 0xAB, 0x49, 0xAF, 0x25, 0x6A,
        0x15, 0x6D, 0x38, 0xBA, 0xA4,
    ];
    let exp_k_s: [u8; 14] = [
        0x30, 0xCB, 0xBC, 0x08, 0x86, 0x3D, 0x8C, 0x85, 0xD4, 0x9D, 0xB3, 0x4A, 0x9A, 0xE1,
    ];

    let mut keys = SrtpKeys::default();
    keys.local_key[..30].copy_from_slice(&master_key_salt);
    keys.local_key_len = 30;
    keys.remote_key[..30].copy_from_slice(&master_key_salt);
    keys.remote_key_len = 30;

    let tx = Srtp::create(&keys).unwrap();
    let rx = Srtp::create(&keys).unwrap();

    let plain_payload = [0xABu8; 16];
    let mut pkt = [0u8; 128];
    let pkt_len = build_rtp_packet(
        &mut pkt,
        0xCAFEBABE,
        0x1234,
        0xDECADE00,
        0,
        false,
        &plain_payload,
    );
    assert_eq!(pkt_len, 28);

    let mut expected = [0u8; 128];
    expected[..pkt_len].copy_from_slice(&pkt[..pkt_len]);

    // Independent RFC 3711 §4.1.1 encryption with the Appendix B.3 k_e and k_s.
    let mut iv = [0u8; 16];
    iv[..14].copy_from_slice(&exp_k_s);
    iv[4] ^= 0xCA;
    iv[5] ^= 0xFE;
    iv[6] ^= 0xBA;
    iv[7] ^= 0xBE;
    iv[12] ^= 0x12;
    iv[13] ^= 0x34;
    test_aes128_ctr(&exp_k_e, &iv, &mut expected[12..28]);

    // Independent RFC 3711 §4.2.1 HMAC-SHA1-80 with the Appendix B.3 k_a.
    let mut auth_in = [0u8; 132];
    auth_in[..pkt_len].copy_from_slice(&expected[..pkt_len]);
    let digest = hmac_sha1(&exp_k_a, &auth_in[..pkt_len + 4]).unwrap();
    expected[pkt_len..pkt_len + 10].copy_from_slice(&digest[..10]);

    let pkt_len = tx.protect_rtp(&mut pkt, pkt_len).unwrap();
    assert_eq!(pkt_len, 38);
    assert_eq!(&pkt[..38], &expected[..38]);

    let pkt_len = rx.unprotect_rtp(&mut pkt[..pkt_len]).unwrap();
    assert_eq!(pkt_len, 28);
    assert_eq!(&pkt[12..28], &plain_payload);
}

/// Happy-path RTP/RTCP round trip with tamper and replay rejection.
#[test]
fn rtp_rtcp_round_trip() {
    let (server_keys, client_keys) = key_pair();
    let s_tx = Srtp::create(&server_keys).unwrap();
    let c_rx = Srtp::create(&client_keys).unwrap();

    let payload = b"Hello SRTP payload!";
    let mut rtp = [0u8; 256];
    rtp[0] = 0x80;
    rtp[1] = 0xE8;
    rtp[2] = 0x00;
    rtp[3] = 0x01;
    rtp[8..12].copy_from_slice(&[0x12, 0x34, 0x56, 0x78]);
    rtp[12..12 + payload.len()].copy_from_slice(payload);
    let rtp_len = 12 + payload.len();

    let rtp_len = s_tx.protect_rtp(&mut rtp, rtp_len).unwrap();
    assert_eq!(rtp_len, 12 + payload.len() + 10);
    assert_ne!(&rtp[12..12 + payload.len()], payload);

    let mut rtp_saved = rtp;

    let mut rtp_tampered = rtp;
    rtp_tampered[rtp_len - 1] ^= 0xFF;
    assert!(c_rx.unprotect_rtp(&mut rtp_tampered[..rtp_len]).is_err());

    let n = c_rx.unprotect_rtp(&mut rtp[..rtp_len]).unwrap();
    assert_eq!(n, 12 + payload.len());
    assert_eq!(&rtp[12..n], payload);

    assert!(c_rx.unprotect_rtp(&mut rtp_saved[..rtp_len]).is_err());

    let mut rtcp = [0u8; 128];
    rtcp[0] = 0x80;
    rtcp[1] = 200;
    rtcp[3] = 6;
    rtcp[4..8].copy_from_slice(&[0x12, 0x34, 0x56, 0x78]);
    let rtcp_len = s_tx.protect_rtcp(&mut rtcp, 28).unwrap();
    let mut rtcp_tampered = rtcp;
    rtcp_tampered[rtcp_len - 1] ^= 0x80;
    assert!(c_rx.unprotect_rtcp(&mut rtcp_tampered[..rtcp_len]).is_err());
    let n = c_rx.unprotect_rtcp(&mut rtcp[..rtcp_len]).unwrap();
    assert!(n == 28 && rtcp[1] == 200);
}

/// RFC 3711 SRTP/SRTCP edge cases.
#[test]
fn srtp_rfc3711_edge_cases() {
    let (tx_keys, rx_keys) = key_pair();
    let tx = Srtp::create(&tx_keys).unwrap();
    let rx = Srtp::create(&rx_keys).unwrap();

    // 1. RTP with CSRC (2 entries) + header extension (12 bytes) -> 32-byte header.
    {
        let payload = b"CSRC + RFC 8285 extension payload!\0";
        let mut pkt = [0u8; 256];
        let len = build_rtp_packet(&mut pkt, 0x11223344, 42, 90000, 2, true, payload);
        assert_eq!(len, 32 + payload.len());
        let orig = pkt;

        let len = tx.protect_rtp(&mut pkt, len).unwrap();
        assert_eq!(len, 32 + payload.len() + 10);
        assert_eq!(&pkt[..32], &orig[..32]);
        assert_ne!(&pkt[32..32 + payload.len()], payload);

        let len = rx.unprotect_rtp(&mut pkt[..len]).unwrap();
        assert_eq!(len, 32 + payload.len());
        assert_eq!(&pkt[..len], &orig[..len]);
    }

    // 2. Header-only RTP packet.
    {
        let mut pkt = [0u8; 64];
        let len = build_rtp_packet(&mut pkt, 0x11223344, 43, 93000, 0, false, &[]);
        assert_eq!(len, 12);
        let orig = pkt;
        let len = tx.protect_rtp(&mut pkt, len).unwrap();
        assert_eq!(len, 22);
        let len = rx.unprotect_rtp(&mut pkt[..len]).unwrap();
        assert!(len == 12 && pkt[..12] == orig[..12]);
    }

    // 3. Malformed RTP headers are rejected.
    {
        let mut bad = [0u8; 64];
        let len = 24;
        bad[0] = 0x40; // version != 2
        assert!(tx.protect_rtp(&mut bad, len).is_err());
        bad[0] = 0x8F; // CC=15 -> 72-byte header > 24
        assert!(tx.protect_rtp(&mut bad, len).is_err());
        bad[0] = 0x90; // X=1, extension of 32 words
        bad[14] = 0x00;
        bad[15] = 0x20;
        assert!(tx.protect_rtp(&mut bad, len).is_err());
    }

    // 4. Sequence number wraparound (65533..1) and ROC increment.
    {
        let ssrc = 0x22334455;
        let p_late = b"delayed-pre-wrap\0";
        let mut late_orig = [0u8; 128];
        let late_orig_len = build_rtp_packet(&mut late_orig, ssrc, 65533, 1000, 0, false, p_late);
        let mut late_pkt = late_orig;
        let late_len = tx.protect_rtp(&mut late_pkt, late_orig_len).unwrap();

        let seqs = [65534u16, 65535, 0, 1];
        let mut seq0_protected = [0u8; 128];
        let mut seq0_protected_len = 0;
        for (i, &seq) in seqs.iter().enumerate() {
            let pl = [0x30 + i as u8; 16];
            let mut pkt = [0u8; 128];
            let len = build_rtp_packet(&mut pkt, ssrc, seq, 2000 + i as u32 * 3000, 0, false, &pl);
            let orig = pkt;
            let len = tx.protect_rtp(&mut pkt, len).unwrap();
            if seq == 0 {
                seq0_protected = pkt;
                seq0_protected_len = len;
            }
            let len = rx.unprotect_rtp(&mut pkt[..len]).unwrap();
            assert_eq!(len, 12 + pl.len());
            assert_eq!(&pkt[..len], &orig[..len]);
        }

        // Delayed pre-wrap packet (ROC=0) while the receiver is at (ROC=1, s_l=1).
        let n = rx.unprotect_rtp(&mut late_pkt[..late_len]).unwrap();
        assert!(n == late_orig_len && late_pkt[..n] == late_orig[..n]);

        // ROC=1 packet seq=0 is rejected by a fresh receiver expecting ROC=0.
        let fresh_rx = Srtp::create(&rx_keys).unwrap();
        assert!(fresh_rx
            .unprotect_rtp(&mut seq0_protected[..seq0_protected_len])
            .is_err());
    }

    // 5. Out-of-order within the 64-packet window, replay and too-old rejection.
    {
        let ssrc = 0x33445566;
        let mut pkts = [[0u8; 64]; 65];
        let mut origs = [[0u8; 64]; 65];
        let mut lens = [0usize; 65];
        let mut orig_lens = [0usize; 65];

        for i in 0..65 {
            let pl = [i as u8; 8];
            orig_lens[i] = build_rtp_packet(
                &mut origs[i],
                ssrc,
                (99 + i) as u16,
                5000 + i as u32,
                0,
                false,
                &pl,
            );
            pkts[i] = origs[i];
            lens[i] = tx.protect_rtp(&mut pkts[i], orig_lens[i]).unwrap();
        }

        let mut dup163 = pkts[64];
        let dup163_len = lens[64];
        let n = rx.unprotect_rtp(&mut pkts[64][..lens[64]]).unwrap();
        assert!(n == orig_lens[64] && pkts[64][..n] == origs[64][..n]);

        assert!(rx.unprotect_rtp(&mut dup163[..dup163_len]).is_err());

        // seq=99 (delta = -64) is outside the window.
        assert!(rx.unprotect_rtp(&mut pkts[0][..lens[0]]).is_err());

        // seq=100 (delta = -63) is the oldest valid slot.
        let mut dup100 = pkts[1];
        let dup100_len = lens[1];
        let n = rx.unprotect_rtp(&mut pkts[1][..lens[1]]).unwrap();
        assert!(n == orig_lens[1] && pkts[1][..n] == origs[1][..n]);

        assert!(rx.unprotect_rtp(&mut dup100[..dup100_len]).is_err());

        for idx in [31usize, 63, 2] {
            let n = rx.unprotect_rtp(&mut pkts[idx][..lens[idx]]).unwrap();
            assert!(n == orig_lens[idx] && pkts[idx][..n] == origs[idx][..n]);
        }
    }

    // 6. Tampered header / ciphertext / tag fail without corrupting replay state.
    {
        let ssrc = 0x44556677;
        let pl = b"tamper-integrity-check\0";
        let mut orig = [0u8; 128];
        let orig_len = build_rtp_packet(&mut orig, ssrc, 200, 12345, 0, false, pl);
        let mut prot = orig;
        let prot_len = tx.protect_rtp(&mut prot, orig_len).unwrap();

        let mut copy = prot;
        copy[5] ^= 0x01;
        assert!(rx.unprotect_rtp(&mut copy[..prot_len]).is_err());

        let mut copy = prot;
        copy[12] ^= 0x80;
        assert!(rx.unprotect_rtp(&mut copy[..prot_len]).is_err());

        let mut copy = prot;
        copy[prot_len - 1] ^= 0x01;
        assert!(rx.unprotect_rtp(&mut copy[..prot_len]).is_err());

        let n = rx.unprotect_rtp(&mut prot[..prot_len]).unwrap();
        assert!(n == orig_len && prot[..orig_len] == orig[..orig_len]);
    }

    // 7. SRTCP round trip, tamper rejection, out-of-order and replay rejection.
    {
        let ssrc: u32 = 0x55667788;
        let mut pkts = [[0u8; 128]; 66];
        let mut origs = [[0u8; 128]; 66];
        let mut lens = [0usize; 66];

        for i in 0..66 {
            origs[i][0] = 0x80;
            origs[i][1] = 200;
            origs[i][3] = 6;
            origs[i][4..8].copy_from_slice(&ssrc.to_be_bytes());
            for (b, byte) in origs[i].iter_mut().enumerate().take(28).skip(8) {
                *byte = (i + b) as u8;
            }
            pkts[i] = origs[i];
            lens[i] = tx.protect_rtcp(&mut pkts[i], 28).unwrap();
            assert_eq!(lens[i], 28 + 4 + 10);
            assert_eq!(&pkts[i][..8], &origs[i][..8]);
            assert_ne!(&pkts[i][8..28], &origs[i][8..28]);
            assert_ne!(pkts[i][28] & 0x80, 0);
        }

        for (pos, bit) in [
            (1usize, 0x01u8),
            (10, 0x40),
            (31, 0x01),
            (lens[0] - 1, 0x80),
        ] {
            let mut bad = pkts[0];
            bad[pos] ^= bit;
            assert!(rx.unprotect_rtcp(&mut bad[..lens[0]]).is_err());
        }

        let mut dup65 = pkts[65];
        let dup65_len = lens[65];
        let n = rx.unprotect_rtcp(&mut pkts[65][..lens[65]]).unwrap();
        assert!(n == 28 && pkts[65][..28] == origs[65][..28]);

        assert!(rx.unprotect_rtcp(&mut dup65[..dup65_len]).is_err());

        // Packet 1 (delta = -64) is outside the window.
        assert!(rx.unprotect_rtcp(&mut pkts[1][..lens[1]]).is_err());

        // Packet 2 (delta = -63) is the oldest valid slot.
        let mut dup2 = pkts[2];
        let dup2_len = lens[2];
        let n = rx.unprotect_rtcp(&mut pkts[2][..lens[2]]).unwrap();
        assert!(n == 28 && pkts[2][..28] == origs[2][..28]);

        assert!(rx.unprotect_rtcp(&mut dup2[..dup2_len]).is_err());

        // TX duplicate (ssrc, seq) is rejected to prevent AES-CTR nonce reuse.
        let mut dup_tx = [0u8; 64];
        dup_tx[0] = 0x80;
        dup_tx[1] = 0x60;
        dup_tx[3] = 0x2A;
        dup_tx[8..12].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        dup_tx[12..17].copy_from_slice(b"first");
        assert!(tx.protect_rtp(&mut dup_tx, 17).is_ok());
        dup_tx[0] = 0x80;
        dup_tx[1] = 0x60;
        dup_tx[2] = 0x00;
        dup_tx[3] = 0x2A;
        dup_tx[8..12].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        dup_tx[12..18].copy_from_slice(b"second");
        assert!(tx.protect_rtp(&mut dup_tx, 18).is_err());

        // Unencrypted authenticated SRTCP (E = 0), RFC 3711 §3.4.
        let mut k_a_rtcp = [0u8; 20];
        let mut iv = [0u8; 16];
        iv[..14].copy_from_slice(&tx_keys.local_key[16..30]);
        iv[7] ^= 0x04; // SRTCP auth key label
        let mut mk = [0u8; 16];
        mk.copy_from_slice(&tx_keys.local_key[..16]);
        test_aes128_ctr(&mk, &iv, &mut k_a_rtcp);

        let mut plain_rtcp = [0u8; 64];
        plain_rtcp[0] = 0x80;
        plain_rtcp[1] = 201;
        plain_rtcp[3] = 3;
        plain_rtcp[4..8].copy_from_slice(&[0x33, 0x44, 0x55, 0x66]);
        plain_rtcp[8..24].copy_from_slice(b"PLAIN_RTCP_BODY!");
        plain_rtcp[24..28].copy_from_slice(&[0, 0, 0, 1]); // E=0, index=1
        let hmac_full = hmac_sha1(&k_a_rtcp, &plain_rtcp[..28]).unwrap();
        plain_rtcp[28..38].copy_from_slice(&hmac_full[..10]);
        let n = rx.unprotect_rtcp(&mut plain_rtcp[..38]).unwrap();
        assert_eq!(n, 24);
        assert_eq!(&plain_rtcp[8..24], b"PLAIN_RTCP_BODY!");
    }
}

#[test]
fn length_and_capacity_checks() {
    let (a, b) = key_pair();
    let tx = Srtp::create(&a).unwrap();
    let rx = Srtp::create(&b).unwrap();
    let mut pkt = [0u8; 40];
    pkt[0] = 0x80;
    assert!(tx.protect_rtp(&mut pkt, 11).is_err());
    assert!(tx.protect_rtp(&mut pkt[..21], 12).is_err());
    assert_eq!(tx.protect_rtp(&mut pkt[..22], 12), Ok(22));
    assert!(rx.unprotect_rtp(&mut pkt[..21]).is_err());
    assert!(tx.protect_rtcp(&mut pkt, 7).is_err());
    assert!(tx.protect_rtcp(&mut pkt[..21], 8).is_err());
    assert!(rx.unprotect_rtcp(&mut pkt[..21]).is_err());
}

#[test]
fn ssrc_table_limit() {
    let (a, b) = key_pair();
    let tx = Srtp::create(&a).unwrap();
    let rx = Srtp::create(&b).unwrap();
    let mut saved = Vec::new();
    for ssrc in 0..17u32 {
        let mut pkt = [0u8; 64];
        let len = build_rtp_packet(&mut pkt, ssrc, 1, 0, 0, false, b"x");
        let r = tx.protect_rtp(&mut pkt, len);
        if ssrc < 16 {
            saved.push((pkt, r.unwrap()));
        } else {
            assert!(r.is_err());
        }
    }
    for (pkt, len) in saved.iter_mut() {
        assert!(rx.unprotect_rtp(&mut pkt[..*len]).is_ok());
    }
    // A 17th SSRC is rejected by the receiver too.
    let tx2 = Srtp::create(&a).unwrap();
    let mut pkt = [0u8; 64];
    let len = build_rtp_packet(&mut pkt, 99, 1, 0, 0, false, b"x");
    let len = tx2.protect_rtp(&mut pkt, len).unwrap();
    assert!(rx.unprotect_rtp(&mut pkt[..len]).is_err());
}

#[test]
fn replay_window_jump_resets_mask() {
    let (a, b) = key_pair();
    let tx = Srtp::create(&a).unwrap();
    let rx = Srtp::create(&b).unwrap();
    let mut prot = Vec::new();
    for seq in [10u16, 11, 200] {
        let mut pkt = [0u8; 64];
        let len = build_rtp_packet(&mut pkt, 5, seq, 0, 0, false, b"abc");
        let len = tx.protect_rtp(&mut pkt, len).unwrap();
        prot.push((pkt, len));
    }
    let (mut p10, l10) = prot[0];
    let (mut p200, l200) = prot[2];
    assert!(rx.unprotect_rtp(&mut p10[..l10]).is_ok());
    assert!(rx.unprotect_rtp(&mut p200[..l200]).is_ok());
    // seq 11 is now 189 behind the top: too old.
    let (mut p11, l11) = prot[1];
    assert!(rx.unprotect_rtp(&mut p11[..l11]).is_err());
}
