//! STUN message handling: request and response scenarios, byte-exact vectors and edge paths.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

use polter_stun::*;

fn wr16(p: &mut [u8], v: u16) {
    p[..2].copy_from_slice(&v.to_be_bytes());
}

fn wr32(p: &mut [u8], v: u32) {
    p[..4].copy_from_slice(&v.to_be_bytes());
}

fn rd16(p: &[u8]) -> u16 {
    u16::from_be_bytes([p[0], p[1]])
}

fn rd32(p: &[u8]) -> u32 {
    u32::from_be_bytes([p[0], p[1], p[2], p[3]])
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn append_mi_sha1(buf: &mut [u8], pos: &mut usize, pwd: &str) {
    let p = *pos;
    wr16(&mut buf[2..], (p - 20 + 24) as u16);
    let mi = mac_sha1(pwd.as_bytes(), &buf[..p]).unwrap();
    wr16(&mut buf[p..], 0x0008);
    wr16(&mut buf[p + 2..], 20);
    buf[p + 4..p + 24].copy_from_slice(&mi);
    *pos = p + 24;
}

fn append_mi_sha256(buf: &mut [u8], pos: &mut usize, pwd: &str) {
    let p = *pos;
    wr16(&mut buf[2..], (p - 20 + 36) as u16);
    let mi = mac_sha256(pwd.as_bytes(), &buf[..p]).unwrap();
    wr16(&mut buf[p..], 0x001C);
    wr16(&mut buf[p + 2..], 32);
    buf[p + 4..p + 36].copy_from_slice(&mi);
    *pos = p + 36;
}

fn append_fingerprint(buf: &mut [u8], pos: &mut usize) {
    let p = *pos;
    wr16(&mut buf[2..], (p - 20 + 8) as u16);
    let fp = crc32(&buf[..p]) ^ 0x5354_554E;
    wr16(&mut buf[p..], 0x8028);
    wr16(&mut buf[p + 2..], 4);
    wr32(&mut buf[p + 4..], fp);
    *pos = p + 8;
}

fn build_binding_response(
    tx_id: &[u8; 12],
    pwd: &str,
    include_mi: bool,
    include_mi256: bool,
    include_fp: bool,
    out: &mut [u8; 160],
) -> usize {
    out.fill(0);
    wr16(&mut out[0..], 0x0101);
    wr32(&mut out[4..], 0x2112_A442);
    out[8..20].copy_from_slice(tx_id);
    let mut pos = 20;
    if include_mi {
        append_mi_sha1(out, &mut pos, pwd);
    }
    if include_mi256 {
        append_mi_sha256(out, &mut pos, pwd);
    }
    if include_fp {
        append_fingerprint(out, &mut pos);
    } else {
        wr16(&mut out[2..], (pos - 20) as u16);
    }
    pos
}

fn build_binding_error_response(
    tx_id: &[u8; 12],
    pwd: &str,
    err_code: u16,
    include_mi: bool,
    include_fp: bool,
    out: &mut [u8; 160],
) -> usize {
    out.fill(0);
    wr16(&mut out[0..], 0x0111);
    wr32(&mut out[4..], 0x2112_A442);
    out[8..20].copy_from_slice(tx_id);
    let mut pos = 20;
    if err_code > 0 {
        wr16(&mut out[pos..], 0x0009);
        wr16(&mut out[pos + 2..], 4);
        out[pos + 6] = (err_code / 100) as u8;
        out[pos + 7] = (err_code % 100) as u8;
        pos += 8;
    }
    if include_mi {
        append_mi_sha1(out, &mut pos, pwd);
    }
    if include_fp {
        append_fingerprint(out, &mut pos);
    } else {
        wr16(&mut out[2..], (pos - 20) as u16);
    }
    pos
}

fn build_sha256_only_request(
    local_ufrag: &str,
    peer_ufrag: &str,
    local_pwd: &str,
    tx_id: &[u8; 12],
    out: &mut [u8; 256],
) -> usize {
    out.fill(0);
    wr16(&mut out[0..], 0x0001);
    wr32(&mut out[4..], 0x2112_A442);
    out[8..20].copy_from_slice(tx_id);
    let uname = format!("{local_ufrag}:{peer_ufrag}");
    let uname_padded = (uname.len() + 3) & !3;
    let mut pos = 20;
    wr16(&mut out[pos..], 0x0006);
    wr16(&mut out[pos + 2..], uname.len() as u16);
    out[pos + 4..pos + 4 + uname.len()].copy_from_slice(uname.as_bytes());
    pos += 4 + uname_padded;
    append_mi_sha256(out, &mut pos, local_pwd);
    append_fingerprint(out, &mut pos);
    pos
}

const LOCAL_UFRAG: &str = "locufrag";
const LOCAL_PWD: &str = "localpassword123456789012";
const PEER_UFRAG: &str = "peerufrg";
const REMOTE_PWD: &str = "remotepassword1234567890";
const TX_ID: [u8; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
const EXPECTED_TX_ID: [u8; 12] = [11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22];

fn from() -> SocketAddr {
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 1), 51234))
}

fn wrong_from() -> SocketAddr {
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 1), 59999))
}

fn from6() -> SocketAddr {
    let ip: Ipv6Addr = "fd7a:115c:a1e0::1234:5678".parse().unwrap();
    SocketAddr::V6(SocketAddrV6::new(ip, 54321, 0, 0))
}

fn expected_tx() -> [PendingCheck; 1] {
    [PendingCheck {
        txn: EXPECTED_TX_ID,
        target: Some(from()),
        sent_micros: 0,
    }]
}

fn valid_req() -> ([u8; 256], usize) {
    let mut req = [0u8; 256];
    let n = write_binding_request(
        LOCAL_UFRAG,
        PEER_UFRAG,
        LOCAL_PWD,
        0x0102_0304_0506_0708,
        &TX_ID,
        &mut req,
    )
    .unwrap();
    (req, n)
}

/// Calls `process_message` as the local side, with the test credentials.
fn handle_local(pkt: &[u8], from: &SocketAddr, resp: &mut [u8]) -> Result<Inbound, StunError> {
    process_message(
        pkt,
        Some(from),
        LOCAL_UFRAG,
        LOCAL_PWD,
        PEER_UFRAG,
        REMOTE_PWD,
        &expected_tx(),
        resp,
    )
}

// 1. RFC 7983 + RFC 5761 demux
#[test]
fn demux() {
    assert_eq!(
        DatagramKind::of(&[0x00, 0x01, 0x00, 0x00]),
        DatagramKind::Stun
    );
    assert_eq!(
        DatagramKind::of(&[0x16, 0xFE, 0xFD, 0x00]),
        DatagramKind::Dtls
    );
    assert_eq!(
        DatagramKind::of(&[0x80, 0x60, 0x00, 0x01]),
        DatagramKind::Rtp
    );
    assert_eq!(
        DatagramKind::of(&[0x80, 0x48, 0x00, 0x01]),
        DatagramKind::Rtp
    );
    assert_eq!(
        DatagramKind::of(&[0x80, 0xC8, 0x00, 0x06]),
        DatagramKind::Rtcp
    );
    assert_eq!(
        DatagramKind::of(&[0x80, 0xC0, 0x00, 0x01]),
        DatagramKind::Rtcp
    );
    assert_eq!(
        DatagramKind::of(&[0x80, 0xDF, 0x00, 0x01]),
        DatagramKind::Rtcp
    );
    assert_eq!(
        DatagramKind::of(&[0x80, 0xE8, 0x00, 0x01]),
        DatagramKind::Rtp
    );
}

// 2. Valid Binding Request from peer -> local
#[test]
fn valid_binding_request() {
    let (req, req_len) = valid_req();
    assert!(req_len > 20);
    assert_eq!(DatagramKind::of(&req[..req_len]), DatagramKind::Stun);

    let mut resp = [0u8; 128];
    let out = handle_local(&req[..req_len], &from(), &mut resp).unwrap();
    assert_eq!(out.reply_len(), 64);
    assert!(out.is_request() && !out.is_success());
    assert_eq!(out.answered_check(), None);
    assert_eq!(out.failure_code(), 0);
    assert_eq!(&resp[..2], &[0x01, 0x01]);
    assert_eq!(&resp[8..20], &TX_ID);

    assert_eq!(rd16(&resp[26..]) ^ 0x2112, 51234);
    assert_eq!(rd32(&resp[28..]) ^ 0x2112_A442, 0x7F00_0001);

    let expected_fp = crc32(&resp[..56]) ^ 0x5354_554E;
    assert_eq!(rd32(&resp[60..]), expected_fp);
}

// 3. Truncated < 20 B and bad msg_len
#[test]
fn truncated_and_bad_len() {
    let (req, _) = valid_req();
    let mut resp = [0u8; 128];
    assert!(handle_local(&req[..19], &from(), &mut resp).is_err());

    let mut bad_len = [0u8; 24];
    bad_len.copy_from_slice(&req[..24]);
    wr16(&mut bad_len[2..], 100);
    assert!(handle_local(&bad_len, &from(), &mut resp).is_err());
    wr16(&mut bad_len[2..], 2);
    assert!(handle_local(&bad_len, &from(), &mut resp).is_err());
}

// 4. Bare Binding Request without USERNAME and MESSAGE-INTEGRITY
#[test]
fn bare_request_rejected() {
    let mut bare = [0u8; 20];
    wr16(&mut bare[0..], 0x0001);
    wr32(&mut bare[4..], 0x2112_A442);
    let mut resp = [0u8; 128];
    assert!(handle_local(&bare, &from(), &mut resp).is_err());
}

// 5. USERNAME but no MESSAGE-INTEGRITY
#[test]
fn username_without_mi_rejected() {
    let mut no_mi = [0u8; 44];
    wr16(&mut no_mi[0..], 0x0001);
    wr16(&mut no_mi[2..], 24);
    wr32(&mut no_mi[4..], 0x2112_A442);
    wr16(&mut no_mi[20..], 0x0006);
    wr16(&mut no_mi[22..], 17);
    no_mi[24..41].copy_from_slice(b"locufrag:peerufrg");
    let mut resp = [0u8; 128];
    assert!(handle_local(&no_mi, &from(), &mut resp).is_err());
}

// 6. MESSAGE-INTEGRITY with attr_len != 20
#[test]
fn mi_bad_length_rejected() {
    let mut p = [0u8; 64];
    wr16(&mut p[0..], 0x0001);
    wr16(&mut p[2..], 44);
    wr32(&mut p[4..], 0x2112_A442);
    wr16(&mut p[20..], 0x0006);
    wr16(&mut p[22..], 17);
    p[24..41].copy_from_slice(b"locufrag:peerufrg");
    wr16(&mut p[44..], 0x0008);
    wr16(&mut p[46..], 16);
    let mut resp = [0u8; 128];
    assert!(handle_local(&p, &from(), &mut resp).is_err());
}

// 7. Wrong remote ufrag in USERNAME
#[test]
fn wrong_username_rejected() {
    let mut req = [0u8; 256];
    let n = write_binding_request(
        LOCAL_UFRAG,
        "wrongufr",
        LOCAL_PWD,
        0x0102_0304_0506_0708,
        &TX_ID,
        &mut req,
    )
    .unwrap();
    assert!(n > 20);
    let mut resp = [0u8; 128];
    assert_eq!(
        handle_local(&req[..n], &from(), &mut resp),
        Err(StunError::Username)
    );
}

// 8. USE-CANDIDATE after MESSAGE-INTEGRITY is ignored
#[test]
fn use_candidate_after_mi_ignored() {
    let (req, req_len) = valid_req();
    let without_fp = req_len - 8;
    let mut p = [0u8; 256];
    p[..without_fp].copy_from_slice(&req[..without_fp]);
    wr16(&mut p[without_fp..], 0x0025);
    wr16(&mut p[without_fp + 2..], 0);
    wr16(&mut p[2..], (without_fp - 20 + 4) as u16);
    let mut resp = [0u8; 128];
    let out = handle_local(&p[..without_fp + 4], &from(), &mut resp).unwrap();
    assert_eq!(out.reply_len(), 64);
    assert!(out.is_request() && !out.nominated());
}

// 9. Tampered FINGERPRINT
#[test]
fn tampered_fingerprint_rejected() {
    let (mut req, n) = valid_req();
    req[n - 1] ^= 0x01;
    let mut resp = [0u8; 128];
    assert_eq!(
        handle_local(&req[..n], &from(), &mut resp),
        Err(StunError::Fingerprint)
    );
}

// 10. Tampered MESSAGE-INTEGRITY
#[test]
fn tampered_mi_rejected() {
    let (mut req, n) = valid_req();
    req[n - 12] ^= 0xFF;
    let mut resp = [0u8; 128];
    assert_eq!(
        handle_local(&req[..n], &from(), &mut resp),
        Err(StunError::Integrity)
    );
}

// 11. Authenticated Binding Response accepted; forged / wrong-source rejected
#[test]
fn binding_response_auth() {
    let txs = expected_tx();
    let mut resp = [0u8; 128];
    let mut b = [0u8; 160];
    let n = build_binding_response(&txs[0].txn, REMOTE_PWD, true, false, true, &mut b);
    let out = handle_local(&b[..n], &from(), &mut resp).unwrap();
    assert!(out.is_success() && !out.is_request());
    assert_eq!(out.answered_check(), Some(0));
    assert_eq!(out.failure_code(), 0);
    assert_eq!(out.reply_len(), 0);

    assert_eq!(
        handle_local(&b[..n], &wrong_from(), &mut resp),
        Err(StunError::Unauthenticated)
    );

    let n = build_binding_response(&[99; 12], REMOTE_PWD, true, false, true, &mut b);
    assert_eq!(
        handle_local(&b[..n], &from(), &mut resp),
        Err(StunError::Unauthenticated)
    );

    let n = build_binding_response(&txs[0].txn, REMOTE_PWD, false, false, true, &mut b);
    assert!(handle_local(&b[..n], &from(), &mut resp).is_err());

    let n = build_binding_response(
        &txs[0].txn,
        "wrongpassword12345678901",
        true,
        false,
        true,
        &mut b,
    );
    assert_eq!(
        handle_local(&b[..n], &from(), &mut resp),
        Err(StunError::Integrity)
    );
}

// 12a. Dual MI + MI-SHA256 Binding Request, tampered MI-SHA256, tampered FP
#[test]
fn dual_mi_request() {
    let (req, req_len) = valid_req();
    let without_fp = req_len - 8;
    let mut r = [0u8; 256];
    r[..without_fp].copy_from_slice(&req[..without_fp]);
    let mut pos = without_fp;
    append_mi_sha256(&mut r, &mut pos, LOCAL_PWD);
    append_fingerprint(&mut r, &mut pos);
    let mut resp = [0u8; 128];
    let out = handle_local(&r[..pos], &from(), &mut resp).unwrap();
    assert_eq!(out.reply_len(), 76);
    assert!(out.is_request() && !out.nominated());
    assert_eq!(out.failure_code(), 0);

    let mut bad = r;
    bad[without_fp + 4] ^= 0x80;
    let mut fp_pos = pos - 8;
    append_fingerprint(&mut bad, &mut fp_pos);
    assert_eq!(
        handle_local(&bad[..pos], &from(), &mut resp),
        Err(StunError::Integrity)
    );

    r[pos - 1] ^= 0x01;
    assert_eq!(
        handle_local(&r[..pos], &from(), &mut resp),
        Err(StunError::Fingerprint)
    );
}

// 12b. SHA-256-only Binding Request answered with SHA-256 integrity, verified by the peer
#[test]
fn sha256_only_request() {
    let mut r = [0u8; 256];
    let n = build_sha256_only_request(LOCAL_UFRAG, PEER_UFRAG, LOCAL_PWD, &TX_ID, &mut r);
    let mut resp = [0u8; 128];
    let out = handle_local(&r[..n], &from(), &mut resp).unwrap();
    assert_eq!(out.reply_len(), 76);
    assert!(out.is_request() && !out.nominated());

    let peer_tx = [PendingCheck {
        txn: TX_ID,
        target: Some(from()),
        sent_micros: 0,
    }];
    let peer = process_message(
        &resp[..out.reply_len()],
        Some(&from()),
        PEER_UFRAG,
        REMOTE_PWD,
        LOCAL_UFRAG,
        LOCAL_PWD,
        &peer_tx,
        &mut [],
    )
    .unwrap();
    assert!(peer.is_success());
    assert_eq!(peer.answered_check(), Some(0));
    assert_eq!(peer.failure_code(), 0);

    r[n - 12] ^= 0x01;
    let mut fp_pos = n - 8;
    append_fingerprint(&mut r, &mut fp_pos);
    assert_eq!(
        handle_local(&r[..n], &from(), &mut resp),
        Err(StunError::Integrity)
    );
}

// 12c. Binding Response with valid vs tampered MI-SHA256
#[test]
fn response_mi_sha256() {
    let txs = expected_tx();
    let mut b = [0u8; 160];
    let n = build_binding_response(&txs[0].txn, REMOTE_PWD, true, true, true, &mut b);
    let mut resp = [0u8; 128];
    let out = handle_local(&b[..n], &from(), &mut resp).unwrap();
    assert!(out.is_success());
    assert_eq!(out.answered_check(), Some(0));

    b[n - 12] ^= 0x40;
    let mut fp_pos = n - 8;
    append_fingerprint(&mut b, &mut fp_pos);
    assert_eq!(
        handle_local(&b[..n], &from(), &mut resp),
        Err(StunError::Integrity)
    );
}

// 13. RFC 7675 §5.2 authenticated 403 Binding Error Response
#[test]
fn error_response_403() {
    let txs = expected_tx();
    let mut e = [0u8; 160];
    let mut resp = [0u8; 128];
    let n = build_binding_error_response(&txs[0].txn, REMOTE_PWD, 403, true, true, &mut e);
    let out = handle_local(&e[..n], &from(), &mut resp).unwrap();
    assert!(!out.is_request() && !out.is_success());
    assert_eq!(out.answered_check(), Some(0));
    assert_eq!(out.failure_code(), 403);

    assert!(handle_local(&e[..n], &wrong_from(), &mut resp).is_err());

    let n = build_binding_error_response(&txs[0].txn, REMOTE_PWD, 403, false, true, &mut e);
    assert!(handle_local(&e[..n], &from(), &mut resp).is_err());

    let n = build_binding_error_response(
        &txs[0].txn,
        "wrongpassword12345678901",
        403,
        true,
        true,
        &mut e,
    );
    assert!(handle_local(&e[..n], &from(), &mut resp).is_err());
}

// 14. RFC 8839 §5.4: 256-char ICE credentials
#[test]
fn long_credentials() {
    let lu = "L".repeat(256);
    let ru = "R".repeat(256);
    let lp = "P".repeat(256);
    let rp = "Q".repeat(256);
    let mut long_req = [0u8; 640];
    let n =
        write_binding_request(&lu, &ru, &lp, 0x1122_3344_5566_7788, &TX_ID, &mut long_req).unwrap();
    assert!(n > 512);
    let mut resp = [0u8; 128];
    let out = process_message(
        &long_req[..n],
        Some(&from()),
        &lu,
        &lp,
        &ru,
        &rp,
        &expected_tx(),
        &mut resp,
    )
    .unwrap();
    assert_eq!(out.reply_len(), 64);
    assert!(out.is_request());
}

// 15. Native IPv6 XOR-MAPPED-ADDRESS
#[test]
fn ipv6_xor_mapped_address() {
    let (req, req_len) = valid_req();
    let mut resp6 = [0u8; 128];
    let out = handle_local(&req[..req_len], &from6(), &mut resp6).unwrap();
    assert_eq!(out.reply_len(), 76);
    assert!(out.is_request() && !out.is_success());
    assert_eq!(out.failure_code(), 0);
    assert_eq!(&resp6[20..26], &[0x00, 0x20, 0x00, 20, 0x00, 0x02]);
    assert_eq!(rd16(&resp6[26..]) ^ 0x2112, 54321);
    let mut mask = [0u8; 16];
    mask[..4].copy_from_slice(&[0x21, 0x12, 0xA4, 0x42]);
    mask[4..].copy_from_slice(&TX_ID);
    let decoded: Vec<u8> = (0..16).map(|i| resp6[28 + i] ^ mask[i]).collect();
    let SocketAddr::V6(f6) = from6() else {
        unreachable!()
    };
    assert_eq!(decoded, f6.ip().octets());
    assert_eq!(rd32(&resp6[72..]), crc32(&resp6[..68]) ^ 0x5354_554E);

    let n = write_binding_success(&TX_ID, &from6(), LOCAL_PWD, true, &mut resp6).unwrap();
    assert_eq!(n, 88);
    let peer_tx6 = [PendingCheck {
        txn: TX_ID,
        target: Some(from6()),
        sent_micros: 0,
    }];
    let peer = process_message(
        &resp6[..n],
        Some(&from6()),
        PEER_UFRAG,
        REMOTE_PWD,
        LOCAL_UFRAG,
        LOCAL_PWD,
        &peer_tx6,
        &mut [],
    )
    .unwrap();
    assert!(peer.is_success());
    assert_eq!(peer.answered_check(), Some(0));
    assert_eq!(peer.failure_code(), 0);
}

// 16. IPv4-mapped IPv6 normalizes to family 0x01; same_endpoint treats both forms as equal
#[test]
fn v4_mapped() {
    let mapped_ip: Ipv6Addr = "::ffff:100.64.1.2".parse().unwrap();
    let from_v4mapped = SocketAddr::V6(SocketAddrV6::new(mapped_ip, 41234, 0, 0));
    let mut r = [0u8; 128];
    let n = write_binding_success(&TX_ID, &from_v4mapped, LOCAL_PWD, false, &mut r).unwrap();
    assert_eq!(n, 64);
    assert_eq!(&r[20..26], &[0x00, 0x20, 0x00, 8, 0x00, 0x01]);
    assert_eq!(rd16(&r[26..]) ^ 0x2112, 41234);
    assert_eq!(rd32(&r[28..]) ^ 0x2112_A442, 0x6440_0102);

    let from_v4_plain = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(100, 64, 1, 2), 41234));
    assert!(same_endpoint(&from_v4_plain, &from_v4mapped));
    assert!(!same_endpoint(&from_v4_plain, &from6()));
}

// Byte-exact vectors: the full encoded messages for fixed inputs.
#[test]
fn golden_bytes() {
    let (req, n) = valid_req();
    assert_eq!(
        hex(&req[..n]),
        "0001004c2112a4420102030405060708090a0b0c000600116c6f6375667261673a7065657275667267000000002400046e0001ff80290008010203040506070800080014444669b3cd3e566a121ba625599911f5828414c1802800048c74cafc"
    );

    let mut b = [0u8; 700];
    let n = write_binding_request("abc", "de", "", u64::MAX, &TX_ID, &mut b).unwrap();
    assert_eq!(
        hex(&b[..n]),
        "000100402112a4420102030405060708090a0b0c000600066162633a64650000002400046e0001ff80290008ffffffffffffffff0008001439d3c63cbd0b07ff02a3b10dc62fe9e212b022e6802800049a7a3cfb"
    );

    let cases: [(SocketAddr, bool, &str); 4] = [
        (from(), false, "0101002c2112a4420102030405060708090a0b0c002000080001e9305e12a4430008001494ebcc52cd98ab1677bc48ecba2f518c591117b9802800041aa523a6"),
        (from(), true, "010100382112a4420102030405060708090a0b0c002000080001e9305e12a443001c0020d2b436f8161759588e6a6959b2cd3243f228f06290ed4da9e8ae2e6f987a5a818028000426ec709a"),
        (from6(), false, "010100382112a4420102030405060708090a0b0c002000140002f523dc68b51ea0e20304050607081b3e5d740008001415e257f777bf141d4889b8c61c2d750521d814d680280004be2efa9d"),
        (from6(), true, "010100442112a4420102030405060708090a0b0c002000140002f523dc68b51ea0e20304050607081b3e5d74001c0020e414191b8ab13de39c5220bc945ba9c1503672870e420f0e8beda1ee5b785d2d80280004ba70bb93"),
    ];
    for (addr, sha256, want) in cases {
        let n = write_binding_success(&TX_ID, &addr, LOCAL_PWD, sha256, &mut b).unwrap();
        assert_eq!(hex(&b[..n]), want);
    }

    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
}

// Edge paths.

#[test]
fn demux_edges() {
    assert_eq!(DatagramKind::of(&[]), DatagramKind::Unknown);
    assert_eq!(DatagramKind::of(&[0x00]), DatagramKind::Unknown);
    assert_eq!(DatagramKind::of(&[3, 0]), DatagramKind::Stun);
    assert_eq!(DatagramKind::of(&[4, 0]), DatagramKind::Unknown);
    assert_eq!(DatagramKind::of(&[19, 0]), DatagramKind::Unknown);
    assert_eq!(DatagramKind::of(&[20, 0]), DatagramKind::Dtls);
    assert_eq!(DatagramKind::of(&[63, 0]), DatagramKind::Dtls);
    assert_eq!(DatagramKind::of(&[64, 0]), DatagramKind::Unknown);
    assert_eq!(DatagramKind::of(&[127, 0xC8]), DatagramKind::Unknown);
    assert_eq!(DatagramKind::of(&[191, 0xBF]), DatagramKind::Rtp);
    assert_eq!(DatagramKind::of(&[191, 0xE0]), DatagramKind::Rtp);
    assert_eq!(DatagramKind::of(&[192, 0xC8]), DatagramKind::Unknown);
    assert_eq!(DatagramKind::Rtcp as u8, 4);
}

#[test]
fn error_codes_are_stable() {
    assert_eq!(StunError::Invalid.code(), -1);
    assert_eq!(StunError::Username.code(), -2);
    assert_eq!(StunError::Integrity.code(), -3);
    assert_eq!(StunError::Fingerprint.code(), -4);
    assert_eq!(StunError::Unauthenticated.code(), -5);
}

#[test]
fn bad_cookie_and_other_types() {
    let (mut req, n) = valid_req();
    let mut resp = [0u8; 128];
    // Unknown message type with a valid cookie is accepted and ignored.
    let mut ind = req;
    wr16(&mut ind[0..], 0x0011);
    let out = handle_local(&ind[..n], &from(), &mut resp).unwrap();
    assert_eq!(out, Inbound::Ignored);
    req[4] ^= 1;
    assert_eq!(
        handle_local(&req[..n], &from(), &mut resp),
        Err(StunError::Invalid)
    );
}

#[test]
fn request_without_from_or_buffer_builds_nothing() {
    let (req, n) = valid_req();
    let out = process_message(
        &req[..n],
        None,
        LOCAL_UFRAG,
        LOCAL_PWD,
        PEER_UFRAG,
        REMOTE_PWD,
        &[],
        &mut [0u8; 128],
    )
    .unwrap();
    assert!(out.is_request());
    assert_eq!(out.reply_len(), 0);
    let out = handle_local(&req[..n], &from(), &mut []).unwrap();
    assert!(out.is_request());
    assert_eq!(out.reply_len(), 0);
    // Response buffer too small: request still accepted, no response.
    let out = handle_local(&req[..n], &from(), &mut [0u8; 63]).unwrap();
    assert!(out.is_request());
    assert_eq!(out.reply_len(), 0);
}

#[test]
fn request_missing_credentials() {
    let (req, n) = valid_req();
    let mut resp = [0u8; 128];
    for (lu, lp, ru) in [
        ("", LOCAL_PWD, PEER_UFRAG),
        (LOCAL_UFRAG, "", PEER_UFRAG),
        (LOCAL_UFRAG, LOCAL_PWD, ""),
    ] {
        let r = process_message(
            &req[..n],
            Some(&from()),
            lu,
            lp,
            ru,
            REMOTE_PWD,
            &[],
            &mut resp,
        );
        assert_eq!(r, Err(StunError::Invalid));
    }
}

#[test]
fn response_preconditions() {
    let txs = expected_tx();
    let mut b = [0u8; 160];
    let n = build_binding_response(&txs[0].txn, REMOTE_PWD, true, false, true, &mut b);
    let mut resp = [0u8; 128];
    let call = |from: Option<&SocketAddr>, pwd: &str, txs: &[PendingCheck], resp: &mut [u8]| {
        process_message(
            &b[..n],
            from,
            LOCAL_UFRAG,
            LOCAL_PWD,
            PEER_UFRAG,
            pwd,
            txs,
            resp,
        )
    };
    assert_eq!(
        call(None, REMOTE_PWD, &txs, &mut resp),
        Err(StunError::Unauthenticated)
    );
    assert_eq!(
        call(Some(&from()), "", &txs, &mut resp),
        Err(StunError::Unauthenticated)
    );
    assert_eq!(
        call(Some(&from()), REMOTE_PWD, &[], &mut resp),
        Err(StunError::Unauthenticated)
    );
    // Zero transaction IDs and entries without a destination never match.
    let zero = [PendingCheck {
        txn: [0; 12],
        target: Some(from()),
        sent_micros: 0,
    }];
    assert_eq!(
        call(Some(&from()), REMOTE_PWD, &zero, &mut resp),
        Err(StunError::Unauthenticated)
    );
    let no_dest = [PendingCheck {
        txn: EXPECTED_TX_ID,
        target: None,
        sent_micros: 0,
    }];
    assert_eq!(
        call(Some(&from()), REMOTE_PWD, &no_dest, &mut resp),
        Err(StunError::Unauthenticated)
    );
    // The first matching entry wins.
    let two = [no_dest[0], txs[0], txs[0]];
    let out = call(Some(&from()), REMOTE_PWD, &two, &mut resp).unwrap();
    assert_eq!(out.answered_check(), Some(1));
}

#[test]
fn error_response_code_rules() {
    let txs = expected_tx();
    let mut e = [0u8; 160];
    let mut resp = [0u8; 128];
    // No ERROR-CODE at all: authenticated but rejected.
    let n = build_binding_error_response(&txs[0].txn, REMOTE_PWD, 0, true, true, &mut e);
    assert_eq!(
        handle_local(&e[..n], &from(), &mut resp),
        Err(StunError::Invalid)
    );
    // Class out of 3..=6.
    let n = build_binding_error_response(&txs[0].txn, REMOTE_PWD, 200, true, true, &mut e);
    assert_eq!(
        handle_local(&e[..n], &from(), &mut resp),
        Err(StunError::Invalid)
    );
    let n = build_binding_error_response(&txs[0].txn, REMOTE_PWD, 699, true, true, &mut e);
    assert_eq!(
        handle_local(&e[..n], &from(), &mut resp)
            .unwrap()
            .failure_code(),
        699
    );
    let n = build_binding_error_response(&txs[0].txn, REMOTE_PWD, 300, true, true, &mut e);
    assert_eq!(
        handle_local(&e[..n], &from(), &mut resp)
            .unwrap()
            .failure_code(),
        300
    );
}

#[test]
fn fingerprint_rules() {
    let (req, req_len) = valid_req();
    let mut resp = [0u8; 128];
    // Attribute after FINGERPRINT.
    let mut p = [0u8; 256];
    p[..req_len].copy_from_slice(&req[..req_len]);
    wr16(&mut p[req_len..], 0x0025);
    wr16(&mut p[2..], (req_len - 20 + 4) as u16);
    assert_eq!(
        handle_local(&p[..req_len + 4], &from(), &mut resp),
        Err(StunError::Fingerprint)
    );
    // FINGERPRINT before integrity.
    let mut q = [0u8; 64];
    wr16(&mut q[0..], 0x0001);
    wr32(&mut q[4..], 0x2112_A442);
    let mut pos = 20;
    append_fingerprint(&mut q, &mut pos);
    assert_eq!(
        handle_local(&q[..pos], &from(), &mut resp),
        Err(StunError::Fingerprint)
    );
}

#[test]
fn sha1_mi_after_sha256_rejected() {
    let mut r = [0u8; 256];
    let n = build_sha256_only_request(LOCAL_UFRAG, PEER_UFRAG, LOCAL_PWD, &TX_ID, &mut r);
    let mut pos = n - 8;
    append_mi_sha1(&mut r, &mut pos, LOCAL_PWD);
    append_fingerprint(&mut r, &mut pos);
    assert_eq!(
        handle_local(&r[..pos], &from(), &mut [0u8; 128]),
        Err(StunError::Integrity)
    );
}

#[test]
fn trailing_bytes_ignored() {
    let (req, n) = valid_req();
    let mut p = [0u8; 256];
    p[..n].copy_from_slice(&req[..n]);
    let out = handle_local(&p[..n + 3], &from(), &mut [0u8; 128]).unwrap();
    assert_eq!(out.reply_len(), 64);
}

#[test]
fn build_limits() {
    let mut b = [0u8; 2000];
    let u519 = "a".repeat(518);
    assert!(write_binding_request(&u519, "", "x", 0, &TX_ID, &mut b).is_ok());
    let u520 = "a".repeat(519);
    assert_eq!(
        write_binding_request(&u520, "", "x", 0, &TX_ID, &mut b),
        Err(StunError::Invalid)
    );
    let (_, need) = valid_req();
    assert_eq!(
        write_binding_request(
            LOCAL_UFRAG,
            PEER_UFRAG,
            LOCAL_PWD,
            0,
            &TX_ID,
            &mut b[..need - 1]
        ),
        Err(StunError::Invalid)
    );
    assert_eq!(
        write_binding_success(&TX_ID, &from(), "", false, &mut b),
        Err(StunError::Invalid)
    );
    assert_eq!(
        write_binding_success(&TX_ID, &from(), LOCAL_PWD, false, &mut b[..63]),
        Err(StunError::Invalid)
    );
    // Strings are read up to their first NUL.
    assert_eq!(
        write_binding_success(&TX_ID, &from(), "\0abc", false, &mut b),
        Err(StunError::Invalid)
    );
}

#[test]
fn integrity_scratch_limit() {
    // A USERNAME that pushes MESSAGE-INTEGRITY past offset 1500 is rejected.
    let lu = "L".repeat(256);
    let mut p = vec![0u8; 2000];
    wr16(&mut p[0..], 0x0001);
    wr32(&mut p[4..], 0x2112_A442);
    let mut pos = 20;
    // Unknown attribute filling space before USERNAME.
    wr16(&mut p[pos..], 0x7FFF);
    wr16(&mut p[pos + 2..], 1480);
    pos += 4 + 1480;
    let uname = format!("{lu}:{PEER_UFRAG}");
    wr16(&mut p[pos..], 0x0006);
    wr16(&mut p[pos + 2..], uname.len() as u16);
    p[pos + 4..pos + 4 + uname.len()].copy_from_slice(uname.as_bytes());
    pos += 4 + ((uname.len() + 3) & !3);
    append_mi_sha1(&mut p, &mut pos, LOCAL_PWD);
    let r = process_message(
        &p[..pos],
        Some(&from()),
        &lu,
        LOCAL_PWD,
        PEER_UFRAG,
        REMOTE_PWD,
        &[],
        &mut [0u8; 128],
    );
    assert_eq!(r, Err(StunError::Integrity));
}

#[test]
fn sockaddr_eq_rules() {
    let a6: Ipv6Addr = "fe80::1".parse().unwrap();
    let s1 = SocketAddr::V6(SocketAddrV6::new(a6, 1, 0, 1));
    let s2 = SocketAddr::V6(SocketAddrV6::new(a6, 1, 0, 2));
    let s3 = SocketAddr::V6(SocketAddrV6::new(a6, 1, 7, 1));
    assert!(!same_endpoint(&s1, &s2));
    // flowinfo is not compared.
    assert!(same_endpoint(&s1, &s3));
    assert!(!same_endpoint(&from(), &wrong_from()));
    // Mapped forms compare by IPv4 only, ignoring scope.
    let m: Ipv6Addr = "::ffff:127.0.0.1".parse().unwrap();
    let m1 = SocketAddr::V6(SocketAddrV6::new(m, 51234, 0, 3));
    assert!(same_endpoint(&m1, &from()));
}
