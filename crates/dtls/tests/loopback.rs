//! Loopback handshakes between a client and a server endpoint of this crate.

use std::collections::VecDeque;

use polter_dtls::{Dtls, DtlsError, FeedResult, SrtpKeys, MAX_APP_DATA_LEN};

/// Moves every queued outgoing datagram of `from` into `q`.
fn drain(from: &mut Dtls, q: &mut VecDeque<Vec<u8>>) {
    while let Some(d) = from.poll_transmit() {
        q.push_back(d);
    }
}

struct Pair {
    client: Dtls,
    server: Dtls,
    c_to_s: VecDeque<Vec<u8>>,
    s_to_c: VecDeque<Vec<u8>>,
}

fn pair(server_expected: Option<&str>, client_expected: Option<&str>) -> Pair {
    let mut client = Dtls::create().unwrap();
    let mut server = Dtls::create().unwrap();
    assert_eq!(client.fingerprint().len(), 95);
    assert_eq!(server.fingerprint().len(), 95);
    let exp_s = server_expected
        .map(str::to_owned)
        .unwrap_or_else(|| client.fingerprint().to_owned());
    let exp_c = client_expected
        .map(str::to_owned)
        .unwrap_or_else(|| server.fingerprint().to_owned());
    client.start(false, &exp_c).unwrap();
    server.start(true, &exp_s).unwrap();
    Pair {
        client,
        server,
        c_to_s: VecDeque::new(),
        s_to_c: VecDeque::new(),
    }
}

/// Runs a full handshake between a client and a server: returns the first error code, or 0.
fn run_dtls_handshake(
    server_expected: Option<&str>,
    client_expected: Option<&str>,
    out_client: &mut Option<SrtpKeys>,
    out_server: &mut Option<SrtpKeys>,
) -> i32 {
    let mut p = pair(server_expected, client_expected);
    let mut err = 0;
    p.client.tick(0).unwrap();
    drain(&mut p.client, &mut p.c_to_s);

    for _ in 0..64 {
        if (out_client.is_some() && out_server.is_some()) || err != 0 {
            break;
        }
        while let Some(d) = p.c_to_s.pop_front() {
            match p.server.feed_packet(&d, 0) {
                Ok(FeedResult::Connected(k)) => *out_server = Some(k),
                Ok(_) => {}
                Err(e) => {
                    err = e.code();
                    break;
                }
            }
            drain(&mut p.server, &mut p.s_to_c);
        }
        if err != 0 {
            break;
        }
        while let Some(d) = p.s_to_c.pop_front() {
            match p.client.feed_packet(&d, 0) {
                Ok(FeedResult::Connected(k)) => *out_client = Some(k),
                Ok(_) => {}
                Err(e) => {
                    err = e.code();
                    break;
                }
            }
            drain(&mut p.client, &mut p.c_to_s);
        }
    }

    let both_ok = err == 0
        && out_client.is_some()
        && out_server.is_some()
        && p.client.is_connected()
        && p.server.is_connected();

    if both_ok {
        // Oversized (>2048 B) datagram is discarded without failing the session.
        let oversized = [0x16u8; 2100];
        assert_eq!(
            p.server.feed_packet(&oversized, 0).unwrap(),
            FeedResult::Pending
        );
        assert!(p.server.is_connected());

        // Oversized outbound app data fails without failing the session.
        let pmtu_probe = [0x5Au8; 1200];
        assert_eq!(
            p.server.write_app_data(&pmtu_probe).unwrap_err(),
            DtlsError::TooLarge
        );
        assert_eq!(DtlsError::TooLarge.code(), -1);
        assert!(p.server.is_connected());

        let ok_msg = b"dtls-after-oversized-write\0";
        assert_eq!(p.server.write_app_data(ok_msg).unwrap(), ok_msg.len());
        drain(&mut p.server, &mut p.s_to_c);
        let d = p.s_to_c.pop_front().unwrap();
        assert_eq!(p.client.feed_packet(&d, 0).unwrap(), FeedResult::AppData);
        assert!(p.client.has_pending_rx());
        let mut rx = [0u8; 128];
        let n = p.client.read_app_data(&mut rx).unwrap();
        assert_eq!(&rx[..n], ok_msg);
        assert!(!p.client.has_pending_rx());
    }

    if both_ok {
        0
    } else if err != 0 {
        err
    } else {
        -1
    }
}

#[test]
fn happy_path_handshake_exports_matching_srtp_keys() {
    let mut ck = None;
    let mut sk = None;
    assert_eq!(run_dtls_handshake(None, None, &mut ck, &mut sk), 0);
    let ck = ck.unwrap();
    let sk = sk.unwrap();
    assert_eq!(ck.local_key_len, 30);
    assert_eq!(sk.remote_key_len, 30);
    assert_eq!(ck.profile, polter_dtls::SRTP_AES128_CM_HMAC_SHA1_80);
    assert_eq!(ck.local_key[..30], sk.remote_key[..30]);
    assert_eq!(sk.local_key[..30], ck.remote_key[..30]);
    assert_ne!(ck.local_key[..30], ck.remote_key[..30]);
}

#[test]
fn fingerprint_mismatch_fails_closed() {
    let wrong = "00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:\
                 00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00";
    let mut ck = None;
    let mut sk = None;
    assert_eq!(run_dtls_handshake(Some(wrong), None, &mut ck, &mut sk), -4);
}

#[test]
fn empty_expected_fingerprint_fails_closed() {
    let mut ck = None;
    let mut sk = None;
    assert_eq!(run_dtls_handshake(Some(""), None, &mut ck, &mut sk), -4);
}

#[test]
fn client_side_fingerprint_mismatch_fails_closed() {
    let wrong = "AA:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:\
                 00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00";
    let mut ck = None;
    let mut sk = None;
    assert_eq!(run_dtls_handshake(None, Some(wrong), &mut ck, &mut sk), -4);
}

#[test]
fn lower_case_expected_fingerprint_matches() {
    let mut p = pair(None, None);
    let lower = p.client.fingerprint().to_ascii_lowercase();
    p.server.start(true, &lower).unwrap();
    let (ck, sk) = complete(&mut p, 0);
    assert_eq!(ck.local_key, sk.remote_key);
}

/// A ClientHello split into two handshake fragments, in one datagram or two out of order.
fn fragmented_client_hello(coalesced: bool) {
    let mut p = pair(None, None);
    p.client.tick(0).unwrap();
    drain(&mut p.client, &mut p.c_to_s);
    assert_eq!(p.c_to_s.len(), 1);

    let orig = p.c_to_s.pop_front().unwrap();
    assert!(orig.len() > 25 && orig[0] == 0x16 && orig[13] == 0x01);
    let body_len =
        (usize::from(orig[14]) << 16) | (usize::from(orig[15]) << 8) | usize::from(orig[16]);
    assert!(25 + body_len == orig.len() && body_len > 40);
    let split = body_len / 2;
    let len1 = split;
    let len2 = body_len - split;

    let mut frag1 = orig[..25].to_vec();
    let rec1 = (12 + len1) as u16;
    frag1[11..13].copy_from_slice(&rec1.to_be_bytes());
    frag1[19..22].copy_from_slice(&[0, 0, 0]);
    frag1[22..25].copy_from_slice(&u24(len1));
    frag1.extend_from_slice(&orig[25..25 + len1]);

    let mut frag2 = orig[..25].to_vec();
    let rec2 = (12 + len2) as u16;
    frag2[10] = frag2[10].wrapping_add(1);
    frag2[11..13].copy_from_slice(&rec2.to_be_bytes());
    frag2[19..22].copy_from_slice(&u24(split));
    frag2[22..25].copy_from_slice(&u24(len2));
    frag2.extend_from_slice(&orig[25 + split..25 + split + len2]);

    let mut client_keys = None;
    let mut server_keys = None;
    if coalesced {
        let mut combined = frag1.clone();
        combined.extend_from_slice(&frag2);
        assert!(combined.len() <= 2048);
        assert_eq!(
            p.server.feed_packet(&combined, 0).unwrap(),
            FeedResult::Pending
        );
    } else {
        assert_eq!(
            p.server.feed_packet(&frag2, 0).unwrap(),
            FeedResult::Pending
        );
        assert_eq!(
            p.server.feed_packet(&frag2, 0).unwrap(),
            FeedResult::Pending
        );
        assert_eq!(
            p.server.feed_packet(&frag1, 0).unwrap(),
            FeedResult::Pending
        );
    }
    drain(&mut p.server, &mut p.s_to_c);
    assert!(!p.s_to_c.is_empty());

    for _ in 0..64 {
        if client_keys.is_some() && server_keys.is_some() {
            break;
        }
        while let Some(d) = p.s_to_c.pop_front() {
            if let FeedResult::Connected(k) = p.client.feed_packet(&d, 0).unwrap() {
                client_keys = Some(k);
            }
            drain(&mut p.client, &mut p.c_to_s);
        }
        while let Some(mut pkt) = p.c_to_s.pop_front() {
            // Shift the epoch 0 record sequence numbers by one: the second fragment above
            // already used the next number.
            let mut off = 0;
            while off + 13 <= pkt.len() {
                let epoch = u16::from_be_bytes([pkt[off + 3], pkt[off + 4]]);
                let rlen = usize::from(u16::from_be_bytes([pkt[off + 11], pkt[off + 12]]));
                if 13 + rlen > pkt.len() - off {
                    break;
                }
                if epoch == 0 {
                    let mut s = [0u8; 8];
                    s[2..].copy_from_slice(&pkt[off + 5..off + 11]);
                    let rseq = u64::from_be_bytes(s) + 1;
                    pkt[off + 5..off + 11].copy_from_slice(&rseq.to_be_bytes()[2..]);
                }
                off += 13 + rlen;
            }
            if let FeedResult::Connected(k) = p.server.feed_packet(&pkt, 0).unwrap() {
                server_keys = Some(k);
            }
            drain(&mut p.server, &mut p.s_to_c);
        }
    }
    let ck = client_keys.unwrap();
    let sk = server_keys.unwrap();
    assert_eq!(ck.local_key[..30], sk.remote_key[..30]);
    assert_eq!(ck.remote_key[..30], sk.local_key[..30]);
}

#[test]
fn fragmented_client_hello_out_of_order_with_duplicate() {
    fragmented_client_hello(false);
}

#[test]
fn fragmented_client_hello_coalesced() {
    fragmented_client_hello(true);
}

fn u24(v: usize) -> [u8; 3] {
    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
}

/// Delivers everything both ways at time `now` until both sides connect.
fn complete(p: &mut Pair, now: u64) -> (SrtpKeys, SrtpKeys) {
    let mut ck = None;
    let mut sk = None;
    p.client.tick(now).unwrap();
    drain(&mut p.client, &mut p.c_to_s);
    for _ in 0..64 {
        while let Some(d) = p.c_to_s.pop_front() {
            if let FeedResult::Connected(k) = p.server.feed_packet(&d, now).unwrap() {
                sk = Some(k);
            }
            drain(&mut p.server, &mut p.s_to_c);
        }
        while let Some(d) = p.s_to_c.pop_front() {
            if let FeedResult::Connected(k) = p.client.feed_packet(&d, now).unwrap() {
                ck = Some(k);
            }
            drain(&mut p.client, &mut p.c_to_s);
        }
        if ck.is_some() && sk.is_some() {
            break;
        }
    }
    (ck.unwrap(), sk.unwrap())
}

fn read_all(d: &mut Dtls) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = [0u8; 2048];
    loop {
        let n = d.read_app_data(&mut buf).unwrap();
        if n == 0 {
            return out;
        }
        out.push(buf[..n].to_vec());
    }
}

#[test]
fn application_data_both_ways() {
    let mut p = pair(None, None);
    complete(&mut p, 0);

    for i in 0..5u8 {
        let msg = vec![i; 100 + usize::from(i)];
        assert_eq!(p.client.write_app_data(&msg).unwrap(), msg.len());
    }
    let max = vec![0xA5u8; MAX_APP_DATA_LEN];
    assert_eq!(p.client.write_app_data(&max).unwrap(), MAX_APP_DATA_LEN);
    drain(&mut p.client, &mut p.c_to_s);
    assert_eq!(p.c_to_s.len(), 6);
    for d in p.c_to_s.drain(..) {
        assert!(d.len() <= polter_dtls::MTU);
        assert_eq!(p.server.feed_packet(&d, 0).unwrap(), FeedResult::AppData);
    }
    let got = read_all(&mut p.server);
    assert_eq!(got.len(), 6);
    for (i, m) in got.iter().take(5).enumerate() {
        assert_eq!(m, &vec![i as u8; 100 + i]);
    }
    assert_eq!(got[5], max);

    assert_eq!(p.server.write_app_data(b"pong").unwrap(), 4);
    drain(&mut p.server, &mut p.s_to_c);
    let d = p.s_to_c.pop_front().unwrap();
    // A replayed record is ignored.
    assert_eq!(p.client.feed_packet(&d, 0).unwrap(), FeedResult::AppData);
    assert_eq!(p.client.feed_packet(&d, 0).unwrap(), FeedResult::AppData);
    assert_eq!(read_all(&mut p.client), vec![b"pong".to_vec()]);

    // Too small a buffer returns the record in pieces.
    p.server.write_app_data(b"0123456789").unwrap();
    drain(&mut p.server, &mut p.s_to_c);
    let d = p.s_to_c.pop_front().unwrap();
    p.client.feed_packet(&d, 0).unwrap();
    let mut small = [0u8; 4];
    assert_eq!(p.client.read_app_data(&mut small).unwrap(), 4);
    assert_eq!(&small, b"0123");
    assert_eq!(p.client.read_app_data(&mut small).unwrap(), 4);
    assert_eq!(p.client.read_app_data(&mut small).unwrap(), 2);
    assert_eq!(&small[..2], b"89");
    assert_eq!(p.client.read_app_data(&mut small).unwrap(), 0);

    // Tampered records are dropped silently.
    p.server.write_app_data(b"tamper").unwrap();
    drain(&mut p.server, &mut p.s_to_c);
    let mut d = p.s_to_c.pop_front().unwrap();
    let last = d.len() - 1;
    d[last] ^= 1;
    p.client.feed_packet(&d, 0).unwrap();
    assert_eq!(p.client.read_app_data(&mut small).unwrap(), 0);
    assert!(p.client.is_connected());
}

#[test]
fn write_before_connect_and_empty_write_are_invalid() {
    let mut p = pair(None, None);
    assert_eq!(
        p.client.write_app_data(b"x").unwrap_err(),
        DtlsError::InvalidState
    );
    let mut buf = [0u8; 4];
    assert_eq!(
        p.client.read_app_data(&mut buf).unwrap_err(),
        DtlsError::InvalidState
    );
    assert_eq!(p.client.flush_tx().unwrap_err(), DtlsError::InvalidState);
    complete(&mut p, 0);
    assert_eq!(
        p.client.write_app_data(b"").unwrap_err(),
        DtlsError::InvalidState
    );
    assert!(p.client.flush_tx().unwrap());
}

#[test]
fn close_notify_reaches_peer() {
    let mut p = pair(None, None);
    complete(&mut p, 0);
    p.server.send_close_notify().unwrap();
    drain(&mut p.server, &mut p.s_to_c);
    let d = p.s_to_c.pop_front().unwrap();
    assert_eq!(p.client.feed_packet(&d, 0).unwrap(), FeedResult::AppData);
    let mut buf = [0u8; 16];
    let e = p.client.read_app_data(&mut buf).unwrap_err();
    assert_eq!(e, DtlsError::PeerClosed);
    assert_eq!(e.code(), -10);
    assert!(!p.client.is_connected());
    assert_eq!(
        p.client.feed_packet(&d, 0).unwrap_err(),
        DtlsError::InvalidState
    );
}

#[test]
fn lost_flights_are_retransmitted_on_timer() {
    let mut p = pair(None, None);
    let mut now = 0u64;
    p.client.tick(now).unwrap();
    drain(&mut p.client, &mut p.c_to_s);
    // Lose the ClientHello.
    p.c_to_s.clear();
    assert_eq!(p.client.next_timeout(), Some(250));
    now = 249;
    p.client.tick(now).unwrap();
    assert!(p.client.poll_transmit().is_none());
    now = 250;
    p.client.tick(now).unwrap();
    drain(&mut p.client, &mut p.c_to_s);
    assert_eq!(p.c_to_s.len(), 1);
    assert_eq!(p.client.next_timeout(), Some(750));

    // Server answers; lose its flight once.
    let ch = p.c_to_s.pop_front().unwrap();
    p.server.feed_packet(&ch, now).unwrap();
    drain(&mut p.server, &mut p.s_to_c);
    assert!(!p.s_to_c.is_empty());
    p.s_to_c.clear();
    now = 500;
    p.server.tick(now).unwrap();
    drain(&mut p.server, &mut p.s_to_c);
    assert!(!p.s_to_c.is_empty(), "server retransmits its flight");

    // Deliver the server flight, then lose the client's second flight.
    while let Some(d) = p.s_to_c.pop_front() {
        assert_eq!(p.client.feed_packet(&d, now).unwrap(), FeedResult::Pending);
    }
    drain(&mut p.client, &mut p.c_to_s);
    assert!(!p.c_to_s.is_empty());
    p.c_to_s.clear();
    now = 750;
    p.client.tick(now).unwrap();
    drain(&mut p.client, &mut p.c_to_s);
    assert!(!p.c_to_s.is_empty(), "client retransmits its second flight");

    let mut sk = None;
    while let Some(d) = p.c_to_s.pop_front() {
        if let FeedResult::Connected(k) = p.server.feed_packet(&d, now).unwrap() {
            sk = Some(k);
        }
    }
    let sk = sk.unwrap();
    drain(&mut p.server, &mut p.s_to_c);
    // Lose the server's final flight: the client times out and resends its flight; the
    // connected server answers it from read_app_data.
    p.s_to_c.clear();
    now = 1250;
    p.client.tick(now).unwrap();
    drain(&mut p.client, &mut p.c_to_s);
    assert!(!p.c_to_s.is_empty());
    while let Some(d) = p.c_to_s.pop_front() {
        assert_eq!(p.server.feed_packet(&d, now).unwrap(), FeedResult::AppData);
    }
    let mut buf = [0u8; 64];
    assert_eq!(p.server.read_app_data(&mut buf).unwrap(), 0);
    drain(&mut p.server, &mut p.s_to_c);
    assert!(!p.s_to_c.is_empty(), "server resends its final flight");
    let mut ck = None;
    while let Some(d) = p.s_to_c.pop_front() {
        if let FeedResult::Connected(k) = p.client.feed_packet(&d, now).unwrap() {
            ck = Some(k);
        }
    }
    let ck = ck.unwrap();
    assert_eq!(ck.local_key, sk.remote_key);
    assert_eq!(ck.remote_key, sk.local_key);
}

#[test]
fn reordered_and_refragmented_flights_complete() {
    let mut p = pair(None, None);
    p.client.tick(0).unwrap();
    drain(&mut p.client, &mut p.c_to_s);
    let mut ck = None;
    let mut sk = None;
    for _ in 0..16 {
        let mut to_server: Vec<Vec<u8>> = p.c_to_s.drain(..).flat_map(refragment).collect();
        to_server.reverse();
        for d in to_server {
            if let FeedResult::Connected(k) = p.server.feed_packet(&d, 0).unwrap() {
                sk = Some(k);
            }
        }
        drain(&mut p.server, &mut p.s_to_c);
        let mut to_client: Vec<Vec<u8>> = p.s_to_c.drain(..).flat_map(refragment).collect();
        to_client.reverse();
        for d in to_client {
            if let FeedResult::Connected(k) = p.client.feed_packet(&d, 0).unwrap() {
                ck = Some(k);
            }
        }
        drain(&mut p.client, &mut p.c_to_s);
        if ck.is_some() && sk.is_some() {
            break;
        }
    }
    let ck = ck.unwrap();
    let sk = sk.unwrap();
    assert_eq!(ck.local_key, sk.remote_key);
    assert_eq!(ck.remote_key, sk.local_key);
}

/// Splits every record of a datagram into its own datagram; epoch 0 handshake records are cut
/// into 3 fragments, each in a record of its own with a unique, order-preserving sequence number.
fn refragment(dg: Vec<u8>) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut off = 0;
    while off + 13 <= dg.len() {
        let rlen = usize::from(u16::from_be_bytes([dg[off + 11], dg[off + 12]]));
        let rec = &dg[off..off + 13 + rlen];
        off += 13 + rlen;
        let epoch = u16::from_be_bytes([rec[3], rec[4]]);
        let mut s = [0u8; 8];
        s[2..].copy_from_slice(&rec[5..11]);
        let seq = u64::from_be_bytes(s);
        if rec[0] != 22 || epoch != 0 {
            let mut r = rec.to_vec();
            if epoch == 0 {
                r[5..11].copy_from_slice(&(seq * 4).to_be_bytes()[2..]);
            }
            out.push(r);
            continue;
        }
        let hs = &rec[13..];
        let total = (usize::from(hs[1]) << 16) | (usize::from(hs[2]) << 8) | usize::from(hs[3]);
        let body = &hs[12..];
        assert_eq!(body.len(), total, "flights are unfragmented at MTU 1200");
        let cuts = [0, total / 3, 2 * total / 3, total];
        for k in 0..3 {
            let (a, b) = (cuts[k], cuts[k + 1]);
            let mut frag = hs[..6].to_vec();
            frag.extend_from_slice(&u24(a));
            frag.extend_from_slice(&u24(b - a));
            frag.extend_from_slice(&body[a..b]);
            let mut r = rec[..13].to_vec();
            r[5..11].copy_from_slice(&(seq * 4 + k as u64).to_be_bytes()[2..]);
            r[11..13].copy_from_slice(&(frag.len() as u16).to_be_bytes());
            r.extend_from_slice(&frag);
            out.push(r);
        }
    }
    out
}

#[test]
fn handshake_times_out_after_last_retransmission() {
    let mut client = Dtls::create().unwrap();
    client.start(false, "00").unwrap();
    client.tick(0).unwrap();
    let mut sends = vec![0u64];
    while client.poll_transmit().is_some() {}
    let mut now = 0;
    let err = loop {
        now += 25;
        match client.tick(now) {
            Ok(()) => {
                if client.poll_transmit().is_some() {
                    sends.push(now);
                }
            }
            Err(e) => break e,
        }
        assert!(now < 60_000);
    };
    assert_eq!(err, DtlsError::Handshake);
    assert_eq!(err.code(), -2);
    assert_eq!(sends, vec![0, 250, 750, 1750, 3750, 7750, 15750]);
    assert_eq!(now, 31750);
    assert_eq!(client.tick(now + 1000), Ok(()));
    assert_eq!(
        client.feed_packet(&[0x16], now).unwrap_err(),
        DtlsError::InvalidState
    );
}

#[test]
fn server_rejects_non_client_hello_first_record() {
    let mut server = Dtls::create().unwrap();
    server.start(true, "00").unwrap();
    // An application data record in epoch 0 as the first record fails the handshake.
    let mut rec = vec![23, 0xFE, 0xFD, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0];
    assert_eq!(
        server.feed_packet(&rec, 0).unwrap_err(),
        DtlsError::Handshake
    );
    // Garbage that is not a record at all is ignored.
    let mut server = Dtls::create().unwrap();
    server.start(true, "00").unwrap();
    rec[0] = 99;
    assert_eq!(server.feed_packet(&rec, 0).unwrap(), FeedResult::Pending);
    assert_eq!(server.feed_packet(&[], 0).unwrap(), FeedResult::Pending);
}

#[test]
fn not_started_endpoint_rejects_input() {
    let mut d = Dtls::create().unwrap();
    assert_eq!(
        d.feed_packet(&[1, 2, 3], 0).unwrap_err(),
        DtlsError::InvalidState
    );
    assert_eq!(d.tick(0), Ok(()));
    assert!(!d.is_connected());
    assert!(!d.has_pending_rx());
    assert_eq!(d.send_close_notify().unwrap_err(), DtlsError::InvalidState);
}

#[test]
fn receive_queue_drops_oldest_beyond_32() {
    let mut p = pair(None, None);
    complete(&mut p, 0);
    for i in 0..40u8 {
        p.server.write_app_data(&[i]).unwrap();
    }
    drain(&mut p.server, &mut p.s_to_c);
    for d in p.s_to_c.drain(..) {
        assert_eq!(p.client.feed_packet(&d, 0).unwrap(), FeedResult::AppData);
    }
    let got = read_all(&mut p.client);
    assert_eq!(got.len(), 32);
    assert_eq!(got[0], vec![8u8]);
    assert_eq!(got[31], vec![39u8]);
}
