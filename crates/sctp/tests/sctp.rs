//! Association tests: handshake, DCEP, fragmentation, loss recovery, PR-SCTP and edge cases.

use std::collections::VecDeque;

use polter_sctp::{crc32c, Sctp, SctpCallbacks, SctpConfig, SctpError, SCTP_MAX_MSG_SIZE};

const WIRE_CAP: usize = 1024;

#[derive(Default)]
struct Io {
    wire: VecDeque<Vec<u8>>,
    drop_every_n: i32,
    tx_counter: i32,
    dropped_count: i32,
    want_write_count: i32,

    dc_open_count: i32,
    dc_label: Vec<u8>,
    dc_stream_id: u16,

    msg_count: i32,
    last_msg: Vec<u8>,
    expected_80k: Option<Vec<u8>>,
    saw_80k: bool,
    saw_80k_match: bool,
    saw_sentinel: bool,
    sentinel_after_80k: bool,
    ordered_log: Vec<Vec<u8>>,
}

impl SctpCallbacks for Io {
    fn send(&mut self, packet: &[u8]) -> i32 {
        if self.want_write_count > 0 {
            self.want_write_count -= 1;
            return 0; // simulated DTLS WANT_WRITE
        }
        self.tx_counter += 1;
        if self.drop_every_n > 0 && self.tx_counter % self.drop_every_n == 0 {
            self.dropped_count += 1;
            return packet.len() as i32; // simulated network drop
        }
        if self.wire.len() >= WIRE_CAP || packet.len() > 1500 {
            return -1;
        }
        self.wire.push_back(packet.to_vec());
        packet.len() as i32
    }

    fn on_channel_open(&mut self, stream_id: u16, label: &[u8]) {
        self.dc_open_count += 1;
        self.dc_stream_id = stream_id;
        self.dc_label = label[..label.len().min(63)].to_vec();
    }

    fn on_channel_message(&mut self, _stream_id: u16, _ppid: u32, data: &[u8]) {
        self.msg_count += 1;
        self.last_msg = data.to_vec();
        if self.ordered_log.len() < 16 && data.len() < 16 {
            self.ordered_log.push(data.to_vec());
        }
        if data.len() == 81920 {
            self.saw_80k = true;
            if self.expected_80k.as_deref() == Some(data) {
                self.saw_80k_match = true;
            }
        } else if data == b"ORDER_SENTINEL" {
            self.saw_sentinel = true;
            if self.saw_80k {
                self.sentinel_after_80k = true;
            }
        }
    }
}

struct Ep {
    sctp: Sctp,
    io: Io,
}

fn ep(is_client: bool, seed: u64) -> Ep {
    let cfg = SctpConfig {
        near_port: 5000,
        far_port: 5000,
        is_initiator: is_client,
    };
    let mut state = seed | 1;
    let mut rng = |out: &mut [u8]| {
        for b in out.iter_mut() {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *b = state as u8;
        }
        true
    };
    let sctp = Sctp::create(&cfg, &mut rng).expect("create");
    Ep {
        sctp,
        io: Io::default(),
    }
}

/// Moves queued packets both ways; time advances 25 ms on steps without traffic.
fn pump(a: &mut Ep, b: &mut Ep, now_ms: &mut u64, steps: i32) {
    for _ in 0..steps {
        let mut progressed = false;
        while let Some(p) = a.io.wire.pop_front() {
            assert_eq!(b.sctp.feed_packet(&p, *now_ms, &mut b.io), Ok(()));
            progressed = true;
        }
        while let Some(p) = b.io.wire.pop_front() {
            assert_eq!(a.sctp.feed_packet(&p, *now_ms, &mut a.io), Ok(()));
            progressed = true;
        }
        if !progressed {
            *now_ms += 25;
        }
        a.sctp.tick(*now_ms, &mut a.io);
        b.sctp.tick(*now_ms, &mut b.io);
    }
}

fn put_be16(p: &mut [u8], v: u16) {
    p[..2].copy_from_slice(&v.to_be_bytes());
}

fn put_be32(p: &mut [u8], v: u32) {
    p[..4].copy_from_slice(&v.to_be_bytes());
}

fn get_be16(p: &[u8]) -> u16 {
    u16::from_be_bytes([p[0], p[1]])
}

fn get_be32(p: &[u8]) -> u32 {
    u32::from_be_bytes([p[0], p[1], p[2], p[3]])
}

fn set_crc(pkt: &mut [u8]) {
    let crc = crc32c(pkt);
    pkt[8..12].copy_from_slice(&crc.to_le_bytes());
}

fn build_raw_sctp_pkt(vtag: u32, chunk: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 12 + chunk.len()];
    put_be16(&mut out[0..], 5000);
    put_be16(&mut out[2..], 5000);
    put_be32(&mut out[4..], vtag);
    out[12..].copy_from_slice(chunk);
    set_crc(&mut out);
    out
}

#[allow(clippy::too_many_arguments)]
fn build_data_pkt(
    vtag: u32,
    tsn: u32,
    stream_id: u16,
    stream_seq: u16,
    ppid: u32,
    flags: u8,
    payload: &[u8],
) -> Vec<u8> {
    let clen = 16 + payload.len();
    let padded = (clen + 3) & !3;
    assert!(padded <= 16 + 256);
    let mut chunk = vec![0u8; padded];
    chunk[0] = 0;
    chunk[1] = flags;
    put_be16(&mut chunk[2..], clen as u16);
    put_be32(&mut chunk[4..], tsn);
    put_be16(&mut chunk[8..], stream_id);
    put_be16(&mut chunk[10..], stream_seq);
    put_be32(&mut chunk[12..], ppid);
    chunk[16..clen].copy_from_slice(payload);
    build_raw_sctp_pkt(vtag, &chunk)
}

fn build_sack_pkt(vtag: u32, cum_tsn: u32, a_rwnd: u32, gaps: &[(u16, u16)]) -> Vec<u8> {
    let clen = 16 + gaps.len() * 4;
    let mut chunk = vec![0u8; clen];
    chunk[0] = 3;
    put_be16(&mut chunk[2..], clen as u16);
    put_be32(&mut chunk[4..], cum_tsn);
    put_be32(&mut chunk[8..], a_rwnd);
    put_be16(&mut chunk[12..], gaps.len() as u16);
    for (i, (s, e)) in gaps.iter().enumerate() {
        put_be16(&mut chunk[16 + i * 4..], *s);
        put_be16(&mut chunk[18 + i * 4..], *e);
    }
    build_raw_sctp_pkt(vtag, &chunk)
}

fn build_forward_tsn_pkt(vtag: u32, new_cum_tsn: u32, streams: &[(u16, u16)]) -> Vec<u8> {
    let clen = 8 + streams.len() * 4;
    let mut chunk = vec![0u8; clen];
    chunk[0] = 192;
    put_be16(&mut chunk[2..], clen as u16);
    put_be32(&mut chunk[4..], new_cum_tsn);
    for (i, (sid, sseq)) in streams.iter().enumerate() {
        put_be16(&mut chunk[8 + i * 4..], *sid);
        put_be16(&mut chunk[10 + i * 4..], *sseq);
    }
    build_raw_sctp_pkt(vtag, &chunk)
}

fn dcep_open(label: &[u8], channel_type: u8) -> Vec<u8> {
    let mut m = vec![0u8; 12 + label.len()];
    m[0] = 0x03;
    m[1] = channel_type;
    m[9] = label.len() as u8;
    m[12..].copy_from_slice(label);
    m
}

/// Synthetic INIT -> INIT ACK (-> COOKIE ECHO) with a chosen peer initial TSN; returns the
/// server's verification tag and the cookie.
fn handshake_synthetic_peer(
    s: &mut Ep,
    peer_vtag: u32,
    peer_init_tsn: u32,
    now_ms: u64,
    complete_handshake: bool,
) -> (u32, [u8; 48]) {
    let mut init_chunk = [0u8; 20];
    init_chunk[0] = 1;
    put_be16(&mut init_chunk[2..], 20);
    put_be32(&mut init_chunk[4..], peer_vtag);
    put_be32(&mut init_chunk[8..], 262144);
    put_be16(&mut init_chunk[12..], 64);
    put_be16(&mut init_chunk[14..], 64);
    put_be32(&mut init_chunk[16..], peer_init_tsn);

    let pkt = build_raw_sctp_pkt(0, &init_chunk);
    assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
    assert_eq!(s.io.wire.len(), 1);

    let ack = s.io.wire.pop_front().unwrap();
    assert!(ack.len() >= 12 + 24 + 48);
    assert_eq!(ack[12], 2);
    let srv_vtag = get_be32(&ack[16..]);
    assert_ne!(srv_vtag, 0);
    let mut cookie = [0u8; 48];
    cookie.copy_from_slice(&ack[36..84]);

    if complete_handshake {
        let mut ce = [0u8; 52];
        ce[0] = 10;
        put_be16(&mut ce[2..], 52);
        ce[4..].copy_from_slice(&cookie);
        let pkt = build_raw_sctp_pkt(srv_vtag, &ce);
        assert_eq!(s.sctp.feed_packet(&pkt, now_ms + 5, &mut s.io), Ok(()));
        assert!(s.sctp.is_established());
        s.io.wire.clear();
    }
    (srv_vtag, cookie)
}

fn has_tlv_param(params: &[u8], want_type: u16, want_len: u16) -> bool {
    let len = params.len();
    let mut off = 0usize;
    while off + 4 <= len {
        let ptype = get_be16(&params[off..]);
        let plen = get_be16(&params[off + 2..]) as usize;
        if plen < 4 || off + plen > len {
            break;
        }
        if ptype == want_type && plen == want_len as usize {
            return true;
        }
        let step = (plen + 3) & !3;
        if step > len - off {
            break;
        }
        off += step;
    }
    false
}

#[test]
fn crc32c_vectors() {
    assert_eq!(crc32c(b"123456789"), 0xE306_9283);
    assert_eq!(crc32c(b""), 0);
}

fn malformed_packets(srv: &mut Ep) {
    let now = 1000;
    assert!(srv.sctp.feed_packet(&[], now, &mut srv.io).is_err());
    let tiny = [0u8; 8];
    assert_eq!(
        srv.sctp.feed_packet(&tiny, now, &mut srv.io),
        Err(SctpError::InvalidArgument)
    );
    assert_eq!(SctpError::InvalidArgument.code(), -1);

    let mut bad_crc = [0u8; 32];
    bad_crc[12] = 1;
    bad_crc[15] = 20;
    let r = srv.sctp.feed_packet(&bad_crc, now, &mut srv.io);
    assert_eq!(r.map_err(SctpError::code), Err(-2));

    let mut trunc = [0u8; 16];
    trunc[12] = 1;
    trunc[15] = 2;
    set_crc(&mut trunc);
    let r = srv.sctp.feed_packet(&trunc, now, &mut srv.io);
    assert_eq!(r.map_err(SctpError::code), Err(-3));

    let mut trunc = [0u8; 16];
    trunc[12] = 1;
    trunc[14] = 0x01;
    trunc[15] = 0x00;
    set_crc(&mut trunc);
    let r = srv.sctp.feed_packet(&trunc, now, &mut srv.io);
    assert_eq!(r.map_err(SctpError::code), Err(-3));
}

#[test]
fn main_flow_handshake_dcep_fragmentation_and_loss() {
    let mut cli = ep(true, 0x1111);
    let mut srv = ep(false, 0x2222);

    malformed_packets(&mut srv);

    // 1. Four-way handshake.
    let mut now_ms = 1000u64;
    cli.sctp.start(now_ms, &mut cli.io);
    pump(&mut cli, &mut srv, &mut now_ms, 10);
    assert!(cli.sctp.is_established());
    assert!(srv.sctp.is_established());

    // 2. DATA_CHANNEL_OPEN ("input") -> DATA_CHANNEL_ACK.
    let open = dcep_open(b"input", 0);
    assert_eq!(
        cli.sctp.submit_message(0, 50, &open, now_ms, &mut cli.io),
        Ok(())
    );
    pump(&mut cli, &mut srv, &mut now_ms, 10);
    assert_eq!(srv.io.dc_open_count, 1);
    assert_eq!(srv.io.dc_label, b"input");
    assert!(srv.sctp.is_dc_open());
    assert!(cli.sctp.is_dc_open());

    // 3. Small messages both ways and an empty string.
    let msg_c2s = br#"{"type":"mouse-move","x":100}"#;
    assert_eq!(cli.sctp.enqueue_text(msg_c2s), Ok(()));
    pump(&mut cli, &mut srv, &mut now_ms, 10);
    assert_eq!(srv.io.msg_count, 1);
    assert_eq!(srv.io.last_msg, msg_c2s);

    let msg_s2c = br#"{"type":"cursor","shape":"pointer"}"#;
    assert_eq!(srv.sctp.enqueue_text(msg_s2c), Ok(()));
    pump(&mut cli, &mut srv, &mut now_ms, 10);
    assert_eq!(cli.io.msg_count, 1);
    assert_eq!(cli.io.last_msg, msg_s2c);

    assert_eq!(srv.sctp.enqueue_text(b""), Ok(()));
    pump(&mut cli, &mut srv, &mut now_ms, 10);
    assert_eq!(cli.io.msg_count, 2);
    assert!(cli.io.last_msg.is_empty());

    // 4. 80 KiB fragmented message followed by an ordering sentinel.
    let big: Vec<u8> = (0..81920usize).map(|i| b'A' + (i % 26) as u8).collect();
    cli.io.expected_80k = Some(big.clone());
    assert_eq!(srv.sctp.enqueue_text(&big), Ok(()));
    assert_eq!(srv.sctp.enqueue_text(b"ORDER_SENTINEL"), Ok(()));
    pump(&mut cli, &mut srv, &mut now_ms, 40);
    assert!(cli.io.saw_80k);
    assert!(cli.io.saw_80k_match);
    assert!(cli.io.saw_sentinel);
    assert!(cli.io.sentinel_after_80k);

    // 5. Every 7th server packet dropped: SACK, fast retransmit and T3 recover the message.
    cli.io.saw_80k = false;
    cli.io.saw_80k_match = false;
    cli.io.saw_sentinel = false;
    cli.io.sentinel_after_80k = false;
    srv.io.drop_every_n = 7;
    srv.io.dropped_count = 0;

    assert_eq!(srv.sctp.enqueue_text(&big), Ok(()));
    assert_eq!(srv.sctp.enqueue_text(b"ORDER_SENTINEL"), Ok(()));
    pump(&mut cli, &mut srv, &mut now_ms, 200);
    assert!(srv.io.dropped_count >= 5);
    assert!(cli.io.saw_80k);
    assert!(cli.io.saw_80k_match);
    assert!(cli.io.saw_sentinel);
    assert!(cli.io.sentinel_after_80k);

    // Oversized message rejected.
    let over = vec![0u8; SCTP_MAX_MSG_SIZE + 1];
    assert!(srv.sctp.enqueue_text(&over).is_err());
}

#[test]
fn cookie_echo_adversarial() {
    let mut srv = ep(false, 0x3333);
    let t0 = 100_000u64;
    let (srv_vtag, cookie) = handshake_synthetic_peer(&mut srv, 0x1234_5678, 1000, t0, false);
    assert!(!srv.sctp.is_established());

    let mut ce = [0u8; 52];
    ce[0] = 10;
    put_be16(&mut ce[2..], 52);

    // 1. Wrong outer verification tag.
    ce[4..].copy_from_slice(&cookie);
    let pkt = build_raw_sctp_pkt(srv_vtag ^ 1, &ce);
    let r = srv.sctp.feed_packet(&pkt, t0 + 10, &mut srv.io);
    assert_eq!(r.map_err(SctpError::code), Err(-4));
    assert!(!srv.sctp.is_established());

    // 2. Tampered cookie body (bit flip in peer_rwnd).
    ce[4..].copy_from_slice(&cookie);
    ce[24] ^= 0x01;
    let pkt = build_raw_sctp_pkt(srv_vtag, &ce);
    assert_eq!(
        srv.sctp.feed_packet(&pkt, t0 + 10, &mut srv.io),
        Err(SctpError::Rejected)
    );
    assert!(!srv.sctp.is_established());

    // 3. Tampered HMAC tag.
    ce[4..].copy_from_slice(&cookie);
    ce[44] ^= 0x80;
    let pkt = build_raw_sctp_pkt(srv_vtag, &ce);
    assert_eq!(
        srv.sctp.feed_packet(&pkt, t0 + 10, &mut srv.io),
        Err(SctpError::Rejected)
    );
    assert!(!srv.sctp.is_established());

    // 4. Expired cookie (> 60 s) and a cookie from the future.
    ce[4..].copy_from_slice(&cookie);
    let pkt = build_raw_sctp_pkt(srv_vtag, &ce);
    assert_eq!(
        srv.sctp.feed_packet(&pkt, t0 + 60_001, &mut srv.io),
        Err(SctpError::Rejected)
    );
    assert!(!srv.sctp.is_established());
    assert_eq!(
        srv.sctp.feed_packet(&pkt, t0 - 1, &mut srv.io),
        Err(SctpError::Rejected)
    );
    assert!(!srv.sctp.is_established());

    // 5. Valid cookie within the 60 s window.
    assert_eq!(srv.sctp.feed_packet(&pkt, t0 + 59_999, &mut srv.io), Ok(()));
    assert!(srv.sctp.is_established());
}

#[test]
fn fragment_mismatch_sack_hb_and_tsn_wrap() {
    let mut srv = ep(false, 0x4444);
    let now_ms = 5000u64;
    let (srv_vtag, _) = handshake_synthetic_peer(&mut srv, 0xCAFE_BABE, 0xFFFF_FFFE, now_ms, true);

    // 1. TSN wraparound with out-of-order arrival.
    let wrap_tsns = [0xFFFF_FFFEu32, 0xFFFF_FFFF, 0, 1, 2];
    let wrap_msgs: [&[u8]; 5] = [b"M0", b"M1", b"M2", b"M3", b"M4"];
    for &k in &[1usize, 3, 4, 0, 2] {
        let pkt = build_data_pkt(srv_vtag, wrap_tsns[k], 0, k as u16, 51, 0x03, wrap_msgs[k]);
        assert_eq!(srv.sctp.feed_packet(&pkt, now_ms, &mut srv.io), Ok(()));
    }
    assert_eq!(srv.io.ordered_log.len(), 5);
    for (logged, want) in srv.io.ordered_log.iter().zip(wrap_msgs) {
        assert_eq!(logged, want);
    }
    let pkt = build_data_pkt(srv_vtag, 0xFFFF_FFFE, 0, 0, 51, 0x03, b"DUP");
    assert_eq!(srv.sctp.feed_packet(&pkt, now_ms, &mut srv.io), Ok(()));
    assert_eq!(srv.io.msg_count, 5);

    // 2. Continuation fragments with mismatched stream id / sequence.
    let mut next_tsn = 3u32;
    let mut feed = |srv: &mut Ep, sid: u16, ssn: u16, flags: u8, p: &[u8]| {
        let pkt = build_data_pkt(srv_vtag, next_tsn, sid, ssn, 51, flags, p);
        next_tsn += 1;
        assert_eq!(srv.sctp.feed_packet(&pkt, now_ms, &mut srv.io), Ok(()));
    };
    feed(&mut srv, 0, 10, 0x02, b"AAA");
    feed(&mut srv, 1, 10, 0x01, b"BBB");
    assert_eq!(srv.io.msg_count, 5);
    feed(&mut srv, 0, 10, 0x01, b"CCC");
    assert_eq!(srv.io.msg_count, 5);
    feed(&mut srv, 0, 11, 0x02, b"DDD");
    feed(&mut srv, 0, 12, 0x01, b"EEE");
    assert_eq!(srv.io.msg_count, 5);
    feed(&mut srv, 0, 13, 0x02, b"HELLO_");
    feed(&mut srv, 0, 13, 0x01, b"WORLD");
    assert_eq!(srv.io.msg_count, 6);
    assert_eq!(srv.io.last_msg, b"HELLO_WORLD");

    // 3. SACK claiming 5 gap blocks that are not there.
    let mut bad_sack = [0u8; 16];
    bad_sack[0] = 3;
    put_be16(&mut bad_sack[2..], 16);
    put_be32(&mut bad_sack[8..], 262144);
    put_be16(&mut bad_sack[12..], 5);
    let pkt = build_raw_sctp_pkt(srv_vtag, &bad_sack);
    assert_eq!(srv.sctp.feed_packet(&pkt, now_ms, &mut srv.io), Ok(()));

    // 4. Oversized PMTU-probe HEARTBEATs are dropped without a HEARTBEAT ACK.
    srv.io.wire.clear();
    let mut pmtu_hb = vec![0x41u8; 1188];
    pmtu_hb[0] = 4;
    pmtu_hb[1] = 0;
    put_be16(&mut pmtu_hb[2..], 1188);
    let pkt = build_raw_sctp_pkt(srv_vtag, &pmtu_hb);
    assert_eq!(pkt.len(), 1200);
    assert_eq!(srv.sctp.feed_packet(&pkt, now_ms, &mut srv.io), Ok(()));
    assert!(srv.io.wire.is_empty());

    let mut big_hb = vec![0x42u8; 1384];
    big_hb[0] = 4;
    big_hb[1] = 0;
    put_be16(&mut big_hb[2..], 1384);
    let pkt = build_raw_sctp_pkt(srv_vtag, &big_hb);
    assert_eq!(srv.sctp.feed_packet(&pkt, now_ms, &mut srv.io), Ok(()));
    assert!(srv.io.wire.is_empty());

    let mut ok_hb = [0x55u8; 16];
    ok_hb[0] = 4;
    ok_hb[1] = 0;
    put_be16(&mut ok_hb[2..], 16);
    let pkt = build_raw_sctp_pkt(srv_vtag, &ok_hb);
    assert_eq!(srv.sctp.feed_packet(&pkt, now_ms, &mut srv.io), Ok(()));
    assert_eq!(srv.io.wire.len(), 1);
    assert_eq!(srv.io.wire[0][12], 5);
}

#[test]
fn dtls_want_write_retry() {
    let mut cli = ep(true, 0x5555);
    let mut srv = ep(false, 0x6666);
    let mut now_ms = 2000u64;
    cli.sctp.start(now_ms, &mut cli.io);
    pump(&mut cli, &mut srv, &mut now_ms, 10);
    assert!(cli.sctp.is_established());
    assert!(srv.sctp.is_established());

    let open = dcep_open(b"input", 0);
    assert_eq!(
        cli.sctp.submit_message(0, 50, &open, now_ms, &mut cli.io),
        Ok(())
    );
    pump(&mut cli, &mut srv, &mut now_ms, 10);
    assert!(srv.sctp.is_dc_open());

    // Four WANT_WRITE results: tick 1 flushes twice, ticks 2 and 3 once each.
    srv.io.wire.clear();
    srv.io.want_write_count = 4;
    let payload = b"WANT_WRITE_RETRY_PAYLOAD";
    assert_eq!(srv.sctp.enqueue_text(payload), Ok(()));
    for _ in 0..3 {
        srv.sctp.tick(now_ms, &mut srv.io);
        assert!(srv.io.wire.is_empty());
    }
    assert_eq!(srv.io.want_write_count, 0);
    // The fourth tick at the same time (well before the RTO) sends the chunk.
    srv.sctp.tick(now_ms, &mut srv.io);
    assert_eq!(srv.io.wire.len(), 1);

    let p = srv.io.wire.pop_front().unwrap();
    assert_eq!(cli.sctp.feed_packet(&p, now_ms, &mut cli.io), Ok(()));
    assert_eq!(cli.io.msg_count, 1);
    assert_eq!(cli.io.last_msg, payload);
}

#[test]
fn withdrawn_sack_gap_ack() {
    let mut srv = ep(false, 0x7777);
    let now_ms = 10_000u64;
    let (srv_vtag, _) = handshake_synthetic_peer(&mut srv, 0x1122_3344, 100, now_ms, true);

    let payload = [b'X'; 2560];
    assert_eq!(
        srv.sctp
            .submit_message(0, 51, &payload, now_ms, &mut srv.io),
        Ok(())
    );
    assert_eq!(srv.io.wire.len(), 3);
    let tsn0 = get_be32(&srv.io.wire[0][16..]);
    let tsn1 = get_be32(&srv.io.wire[1][16..]);
    let tsn2 = get_be32(&srv.io.wire[2][16..]);
    assert!(tsn1 == tsn0.wrapping_add(1) && tsn2 == tsn0.wrapping_add(2));
    srv.io.wire.clear();

    // SACK 1: cum = tsn0, gap-acks tsn2.
    let pkt = build_sack_pkt(srv_vtag, tsn0, 262144, &[(2, 2)]);
    assert_eq!(srv.sctp.feed_packet(&pkt, now_ms + 10, &mut srv.io), Ok(()));
    // SACK 2: the peer withdraws the gap ack.
    let pkt = build_sack_pkt(srv_vtag, tsn0, 262144, &[]);
    assert_eq!(srv.sctp.feed_packet(&pkt, now_ms + 20, &mut srv.io), Ok(()));

    // Past the 200 ms T3: tsn1 and the reneged tsn2 are both retransmitted.
    srv.io.wire.clear();
    srv.sctp.tick(now_ms + 250, &mut srv.io);
    assert_eq!(srv.io.wire.len(), 2);
    assert_eq!(get_be32(&srv.io.wire[0][16..]), tsn1);
    assert_eq!(get_be32(&srv.io.wire[1][16..]), tsn2);
}

#[test]
fn zero_rwnd_probe() {
    let mut srv = ep(false, 0x8888);
    let now_ms = 20_000u64;
    let (srv_vtag, _) = handshake_synthetic_peer(&mut srv, 0x5566_7788, 200, now_ms, true);

    let init_msg = b"probe-setup\0";
    assert_eq!(
        srv.sctp
            .submit_message(0, 51, init_msg, now_ms, &mut srv.io),
        Ok(())
    );
    assert_eq!(srv.io.wire.len(), 1);
    let tsn0 = get_be32(&srv.io.wire[0][16..]);
    srv.io.wire.clear();

    let pkt = build_sack_pkt(srv_vtag, tsn0, 0, &[]);
    assert_eq!(srv.sctp.feed_packet(&pkt, now_ms + 10, &mut srv.io), Ok(()));

    // A 5-chunk message with a closed window sends exactly one probe.
    let big_msg = [b'Z'; 5000];
    assert_eq!(
        srv.sctp
            .submit_message(0, 51, &big_msg, now_ms + 20, &mut srv.io),
        Ok(())
    );
    assert_eq!(srv.io.wire.len(), 1);

    srv.sctp.tick(now_ms + 50, &mut srv.io);
    assert_eq!(srv.io.wire.len(), 1);

    // Window reopens: the remaining 4 chunks go out at once.
    let probe_tsn = get_be32(&srv.io.wire[0][16..]);
    srv.io.wire.clear();
    let pkt = build_sack_pkt(srv_vtag, probe_tsn, 65536, &[]);
    assert_eq!(srv.sctp.feed_packet(&pkt, now_ms + 60, &mut srv.io), Ok(()));
    assert_eq!(srv.io.wire.len(), 4);
}

#[test]
fn pr_sctp_and_dual_channel() {
    // 1. Forward-TSN-Supported (0xC000, len 4) in INIT and INIT ACK.
    let mut cli = ep(true, 0x9999);
    let mut srv = ep(false, 0xAAAA);
    let mut now_ms = 30_000u64;

    cli.sctp.start(now_ms, &mut cli.io);
    assert_eq!(cli.io.wire.len(), 1);
    let init_pkt = cli.io.wire.pop_front().unwrap();
    assert!(init_pkt.len() >= 12 + 24);
    assert_eq!(init_pkt[12], 1);
    let init_clen = get_be16(&init_pkt[14..]) as usize;
    assert!(init_clen >= 24);
    assert!(has_tlv_param(&init_pkt[32..12 + init_clen], 0xC000, 4));

    assert_eq!(srv.sctp.feed_packet(&init_pkt, now_ms, &mut srv.io), Ok(()));
    assert_eq!(srv.io.wire.len(), 1);
    let ack_pkt = &srv.io.wire[0];
    assert_eq!(ack_pkt[12], 2);
    let ack_clen = get_be16(&ack_pkt[14..]) as usize;
    assert!(ack_clen >= 24 + 48 + 4);
    assert!(has_tlv_param(&ack_pkt[32..12 + ack_clen], 0xC000, 4));

    pump(&mut cli, &mut srv, &mut now_ms, 10);
    assert!(cli.sctp.is_established());
    assert!(srv.sctp.is_established());

    // 5a. "input" on stream 0 then "mouse" on stream 2: outbound text stays on stream 0.
    let open_input = dcep_open(b"input", 0);
    assert_eq!(
        cli.sctp
            .submit_message(0, 50, &open_input, now_ms, &mut cli.io),
        Ok(())
    );
    pump(&mut cli, &mut srv, &mut now_ms, 10);
    assert_eq!(srv.io.dc_open_count, 1);

    let open_mouse = dcep_open(b"mouse", 0x81);
    assert_eq!(
        cli.sctp
            .submit_message(2, 50, &open_mouse, now_ms, &mut cli.io),
        Ok(())
    );
    pump(&mut cli, &mut srv, &mut now_ms, 10);
    assert_eq!(srv.io.dc_open_count, 2);

    srv.io.wire.clear();
    assert_eq!(srv.sctp.enqueue_text(b"cursor"), Ok(()));
    srv.sctp.tick(now_ms, &mut srv.io);
    assert_eq!(srv.io.wire.len(), 1);
    assert_eq!(srv.io.wire[0][12], 0);
    assert_eq!(get_be16(&srv.io.wire[0][20..]), 0);

    // 5b. "mouse" before "input": mouse does not open the channel or take the stream.
    let mut cli = ep(true, 0xBBBB);
    let mut srv = ep(false, 0xCCCC);
    cli.sctp.start(now_ms, &mut cli.io);
    pump(&mut cli, &mut srv, &mut now_ms, 10);
    assert_eq!(
        cli.sctp
            .submit_message(2, 50, &open_mouse, now_ms, &mut cli.io),
        Ok(())
    );
    pump(&mut cli, &mut srv, &mut now_ms, 10);
    assert_eq!(srv.io.dc_open_count, 1);
    assert!(!srv.sctp.is_dc_open());
    let r = srv.sctp.enqueue_text(b"early");
    assert_eq!(r.map_err(SctpError::code), Err(-2));
    assert_eq!(
        cli.sctp
            .submit_message(0, 50, &open_input, now_ms, &mut cli.io),
        Ok(())
    );
    pump(&mut cli, &mut srv, &mut now_ms, 10);
    assert_eq!(srv.io.dc_open_count, 2);
    assert!(srv.sctp.is_dc_open());
    srv.io.wire.clear();
    assert_eq!(srv.sctp.enqueue_text(b"cursor2"), Ok(()));
    srv.sctp.tick(now_ms, &mut srv.io);
    assert_eq!(srv.io.wire.len(), 1);
    assert_eq!(get_be16(&srv.io.wire[0][20..]), 0);

    // 2-4. Synthetic peer: U|B|E fast path, independent-stream B|E fast path, FORWARD TSN.
    let mut s = ep(false, 0xDDDD);
    let base_tsn = 500u32;
    let (srv_vtag, _) = handshake_synthetic_peer(&mut s, 0xABCD_1234, base_tsn, now_ms, true);

    // TSN 501 unordered across the missing 500: delivered at once.
    let pkt = build_data_pkt(srv_vtag, base_tsn + 1, 2, 0, 51, 0x07, b"MOVE_1");
    assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
    assert_eq!(s.io.msg_count, 1);
    assert_eq!(s.io.last_msg, b"MOVE_1");
    // A duplicate of 501 is not re-delivered.
    assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
    assert_eq!(s.io.msg_count, 1);

    // TSN 502 ordered on stream 0 with ssn == in_ssn: delivered at once.
    let pkt = build_data_pkt(srv_vtag, base_tsn + 2, 0, 0, 51, 0x03, b"CLICK_0");
    assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
    assert_eq!(s.io.msg_count, 2);
    assert_eq!(s.io.last_msg, b"CLICK_0");

    // TSN 504 stream 0 ssn 2 while ssn 1 is missing: buffered.
    let pkt = build_data_pkt(srv_vtag, base_tsn + 4, 0, 2, 51, 0x03, b"CLICK_2");
    assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
    assert_eq!(s.io.msg_count, 2);

    // Late TSN 500: delivered once, 501 and 502 not repeated.
    let pkt = build_data_pkt(srv_vtag, base_tsn, 2, 0, 51, 0x07, b"MOVE_0");
    assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
    assert_eq!(s.io.msg_count, 3);
    assert_eq!(s.io.last_msg, b"MOVE_0");

    // FORWARD TSN to 503 (stream 0 ssn 1): drains 504 and SACKs cum 504.
    s.io.wire.clear();
    let pkt = build_forward_tsn_pkt(srv_vtag, base_tsn + 3, &[(0, 1)]);
    assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
    assert_eq!(s.io.msg_count, 4);
    assert_eq!(s.io.last_msg, b"CLICK_2");
    assert_eq!(s.io.wire.len(), 1);
    assert_eq!(s.io.wire[0][12], 3);
    assert_eq!(get_be32(&s.io.wire[0][16..]), base_tsn + 4);

    // in_ssn[0] is 3: TSN 506 ssn 3 across missing 505 goes through fast path B.
    let pkt = build_data_pkt(srv_vtag, base_tsn + 6, 0, 3, 51, 0x03, b"CLICK_3");
    assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
    assert_eq!(s.io.msg_count, 5);
    assert_eq!(s.io.last_msg, b"CLICK_3");

    // FORWARD TSN over 505 only advances cum to 506 without repeating CLICK_3.
    s.io.wire.clear();
    let pkt = build_forward_tsn_pkt(srv_vtag, base_tsn + 5, &[]);
    assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
    assert_eq!(s.io.msg_count, 5);
    assert_eq!(s.io.wire.len(), 1);
    assert_eq!(get_be32(&s.io.wire[0][16..]), base_tsn + 6);
}

#[test]
fn pr_sctp_ooo_and_forward_tsn_edge_cases() {
    let now_ms = 40_000u64;

    // 1. Large FORWARD TSN (gap >= 128) across ring index 0 delivers the fragmented message.
    {
        let mut s = ep(false, 0x1357);
        let (vtag, _) = handshake_synthetic_peer(&mut s, 0x1357_2468, 500, now_ms, true);
        for (tsn, flags, p) in [
            (511u32, 0x02u8, &b"PART1_"[..]),
            (512, 0x00, b"PART2_"),
            (513, 0x01, b"PART3"),
        ] {
            let pkt = build_data_pkt(vtag, tsn, 0, 0, 51, flags, p);
            assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
        }
        assert_eq!(s.io.msg_count, 0);

        s.io.wire.clear();
        let pkt = build_forward_tsn_pkt(vtag, 650, &[]);
        assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
        assert_eq!(s.io.msg_count, 1);
        assert_eq!(s.io.last_msg, b"PART1_PART2_PART3");
        assert_eq!(s.io.wire.len(), 1);
        assert_eq!(get_be32(&s.io.wire[0][16..]), 650);
    }

    // 2. Abandoned fragmented message is discarded, not delivered truncated.
    {
        let mut s = ep(false, 0x2468);
        let (vtag, _) = handshake_synthetic_peer(&mut s, 0x2468_1357, 500, now_ms, true);
        let pkt = build_data_pkt(vtag, 501, 0, 0, 51, 0x02, b"BEGIN");
        assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
        let pkt = build_data_pkt(vtag, 503, 0, 0, 51, 0x01, b"END");
        assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
        assert_eq!(s.io.msg_count, 0);

        let pkt = build_forward_tsn_pkt(vtag, 503, &[(0, 0)]);
        assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
        assert_eq!(s.io.msg_count, 0);

        let pkt = build_data_pkt(vtag, 504, 0, 1, 51, 0x03, b"AFTER");
        assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
        assert_eq!(s.io.msg_count, 1);
        assert_eq!(s.io.last_msg, b"AFTER");
    }

    // 3. Stream 0 out of order behind a missing mouse TSN 500.
    {
        let mut s = ep(false, 0x9988);
        let (vtag, _) = handshake_synthetic_peer(&mut s, 0x9988_7766, 500, now_ms, true);
        let pkt = build_data_pkt(vtag, 502, 0, 1, 51, 0x03, b"SSN_1");
        assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
        assert_eq!(s.io.msg_count, 0);

        let pkt = build_data_pkt(vtag, 501, 0, 0, 51, 0x03, b"SSN_0");
        assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
        assert_eq!(s.io.msg_count, 2);
        assert_eq!(s.io.ordered_log, vec![b"SSN_0".to_vec(), b"SSN_1".to_vec()]);

        let pkt = build_data_pkt(vtag, 500, 2, 0, 51, 0x07, b"MOUSE_0");
        assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
        assert_eq!(s.io.msg_count, 3);
        assert_eq!(s.io.ordered_log.len(), 3);
        assert_eq!(s.io.ordered_log[2], b"MOUSE_0");
    }

    // 4. Contiguous stream 0 arrival releases buffered SSN 1 across missing mouse TSN 501.
    {
        let mut s = ep(false, 0x7766);
        let (vtag, _) = handshake_synthetic_peer(&mut s, 0x7766_5544, 500, now_ms, true);
        let pkt = build_data_pkt(vtag, 502, 0, 1, 51, 0x03, b"SSN_1");
        assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
        assert_eq!(s.io.msg_count, 0);

        let pkt = build_data_pkt(vtag, 500, 0, 0, 51, 0x03, b"SSN_0");
        assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
        assert_eq!(s.io.msg_count, 2);
        assert_eq!(s.io.ordered_log, vec![b"SSN_0".to_vec(), b"SSN_1".to_vec()]);

        let pkt = build_data_pkt(vtag, 501, 2, 0, 51, 0x07, b"MOUSE_1");
        assert_eq!(s.sctp.feed_packet(&pkt, now_ms, &mut s.io), Ok(()));
        assert_eq!(s.io.msg_count, 3);
        assert_eq!(s.io.ordered_log.len(), 3);
        assert_eq!(s.io.ordered_log[2], b"MOUSE_1");
    }
}

#[test]
fn api_error_paths() {
    let cfg = SctpConfig {
        near_port: 0,
        far_port: 0,
        is_initiator: true,
    };
    // Random source failure.
    let mut fail = |_: &mut [u8]| false;
    assert_eq!(
        Sctp::create(&cfg, &mut fail).err(),
        Some(SctpError::RandomFailed)
    );

    // A zero tag is replaced and zero ports default to 5000.
    let mut s = Sctp::create_with_values(&cfg, 0, 77, [9u8; 32]);
    let mut io = Io::default();
    s.start(0, &mut io);
    let init = io.wire.pop_front().unwrap();
    assert_eq!(get_be16(&init[0..]), 5000);
    assert_eq!(get_be16(&init[2..]), 5000);
    assert_eq!(get_be32(&init[4..]), 0);
    assert_eq!(get_be32(&init[16..]), 0x5452_4301);
    assert_eq!(get_be32(&init[28..]), 77);

    // Not established yet.
    let r = s.submit_message(0, 51, b"x", 0, &mut io);
    assert_eq!(r.map_err(SctpError::code), Err(-1));
    assert_eq!(s.enqueue_text(b"x"), Err(SctpError::NotOpen));

    // T1 retransmits INIT with the RTO doubling up to 1 s.
    io.wire.clear();
    for (t, expect) in [
        (199u64, 0usize),
        (200, 1),
        (599, 1),
        (600, 2),
        (1400, 3),
        (2400, 4),
    ] {
        s.tick(t, &mut io);
        assert_eq!(io.wire.len(), expect, "t={t}");
    }
}

#[test]
fn user_queue_limits() {
    let mut cli = ep(true, 0x4242);
    let mut srv = ep(false, 0x4343);
    let mut now_ms = 1000u64;
    cli.sctp.start(now_ms, &mut cli.io);
    pump(&mut cli, &mut srv, &mut now_ms, 10);
    let open = dcep_open(b"input", 0);
    assert_eq!(
        cli.sctp.submit_message(0, 50, &open, now_ms, &mut cli.io),
        Ok(())
    );
    pump(&mut cli, &mut srv, &mut now_ms, 10);
    assert!(srv.sctp.is_dc_open());

    // 32 descriptors fit; the 33rd is refused with -3.
    let shared = srv.sctp.shared();
    for _ in 0..32 {
        assert_eq!(shared.enqueue_text(b"m"), Ok(()));
    }
    assert_eq!(shared.enqueue_text(b"m").map_err(SctpError::code), Err(-3));
    pump(&mut cli, &mut srv, &mut now_ms, 10);
    assert_eq!(cli.io.msg_count, 32);

    // Byte capacity: two 256 KiB messages fill 512 KiB; one more byte does not fit.
    let big = vec![b'q'; SCTP_MAX_MSG_SIZE];
    assert_eq!(shared.enqueue_text(&big), Ok(()));
    assert_eq!(shared.enqueue_text(&big), Ok(()));
    assert_eq!(shared.enqueue_text(b"z"), Err(SctpError::QueueFull));
    pump(&mut cli, &mut srv, &mut now_ms, 200);
    assert_eq!(cli.io.msg_count, 34);
    assert_eq!(cli.io.last_msg.len(), SCTP_MAX_MSG_SIZE);
}
