//! Forward error correction over loopback: a browser-like peer drops a share of the packets,
//! acknowledges the rest with transport-wide feedback, reports an 80 ms round trip, never
//! sends a NACK, and runs the reference ULPFEC decoder. With FEC switched on, frames that
//! lost packets complete from the FEC packets alone; switched off, nothing on the wire
//! changes.
//!
//! `cargo test --test fec_loopback -- --nocapture` prints overhead and recovery per loss rate.

mod common;

#[path = "../../rtp/tests/support/ulpfec_decoder.rs"]
mod ulpfec_decoder;

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use common::*;
use polter_dtls::Dtls;
use polter_rtc::{Session, SessionConfig, Stats};
use polter_srtp::Srtp;
use polter_stun::DatagramKind;
use ulpfec_decoder::{recover_all, FecPacket};

const PEER_UFRAG: &str = "Fecp";
const PEER_PWD: &str = "fecPeerIcePassword0123456";
const TWCC_EXT: u8 = 3;
const VIDEO_PT: u8 = 102;
const RTX_PT: u8 = 103;
const RED_PT: u8 = 116;
const RED_RTX_PT: u8 = 117;
const ULPFEC_PT: u8 = 118;
/// Round trip the peer's receiver reports claim.
const REPORTED_RTT_MILLIS: u64 = 80;

fn fec_offer(peer_port: u16, fp: &str) -> String {
    format!(
        "v=0\r\n\
         o=- 4611731400430051337 2 IN IP4 127.0.0.1\r\n\
         s=-\r\n\
         t=0 0\r\n\
         a=group:BUNDLE 0\r\n\
         a=msid-semantic: WMS\r\n\
         m=video 9 UDP/TLS/RTP/SAVPF 102 103 116 117 118\r\n\
         c=IN IP4 0.0.0.0\r\n\
         a=rtcp:9 IN IP4 0.0.0.0\r\n\
         a=candidate:3442447574 1 udp 2122260223 127.0.0.1 {peer_port} typ host generation 0 network-id 1\r\n\
         a=ice-ufrag:{PEER_UFRAG}\r\n\
         a=ice-pwd:{PEER_PWD}\r\n\
         a=ice-options:trickle\r\n\
         a=fingerprint:sha-256 {fp}\r\n\
         a=setup:actpass\r\n\
         a=mid:0\r\n\
         a=extmap:3 http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01\r\n\
         a=recvonly\r\n\
         a=rtcp-mux\r\n\
         a=rtcp-rsize\r\n\
         a=rtpmap:102 H264/90000\r\n\
         a=rtcp-fb:102 transport-cc\r\n\
         a=rtcp-fb:102 nack\r\n\
         a=rtcp-fb:102 nack pli\r\n\
         a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\n\
         a=rtpmap:103 rtx/90000\r\n\
         a=fmtp:103 apt=102\r\n\
         a=rtpmap:116 red/90000\r\n\
         a=rtpmap:117 rtx/90000\r\n\
         a=fmtp:117 apt=116\r\n\
         a=rtpmap:118 ulpfec/90000\r\n"
    )
}

/// RTP header length including the extension block.
fn header_len(p: &[u8]) -> usize {
    let mut h = 12 + 4 * usize::from(p[0] & 0x0F);
    if p[0] & 0x10 != 0 {
        let words = usize::from(u16::from_be_bytes([p[h + 2], p[h + 3]]));
        h += 4 + 4 * words;
    }
    h
}

/// Transport-wide sequence number from a one-byte-header extension block.
fn transport_seqno(p: &[u8]) -> Option<u16> {
    if p[0] & 0x10 == 0 {
        return None;
    }
    let at = 12 + 4 * usize::from(p[0] & 0x0F);
    if p[at] != 0xBE || p[at + 1] != 0xDE {
        return None;
    }
    let end = header_len(p);
    let mut i = at + 4;
    while i < end {
        let b = p[i];
        if b == 0 {
            i += 1;
            continue;
        }
        let id = b >> 4;
        let len = usize::from(b & 0x0F) + 1;
        if id == TWCC_EXT && len == 2 {
            return Some(u16::from_be_bytes([p[i + 1], p[i + 2]]));
        }
        i += 1 + len;
    }
    None
}

/// Builds a TWCC feedback (RTCP PT 205, FMT 15) for `first..first+arrivals.len()`.
fn twcc_feedback(media_ssrc: u32, first: u16, arrivals: &[Option<i64>], count: u8) -> Vec<u8> {
    let first_at = arrivals.iter().flatten().next().copied().unwrap_or(0);
    let ref_64ms = first_at / 64_000;
    let mut cur = ref_64ms * 64_000;
    let mut syms = Vec::new();
    let mut deltas = Vec::new();
    for a in arrivals {
        match a {
            Some(t) => {
                let d = ((t - cur) / 250).clamp(-32768, 32767) as i16;
                cur += i64::from(d) * 250;
                syms.push(if (0..=255).contains(&d) { 1u16 } else { 2 });
                deltas.push(d);
            }
            None => syms.push(0),
        }
    }
    let mut p = vec![0x8F, 205, 0, 0];
    p.extend_from_slice(&0x0BAD_CAFEu32.to_be_bytes());
    p.extend_from_slice(&media_ssrc.to_be_bytes());
    p.extend_from_slice(&first.to_be_bytes());
    p.extend_from_slice(&(arrivals.len() as u16).to_be_bytes());
    p.extend_from_slice(&((ref_64ms as u32) & 0xFF_FFFF).to_be_bytes()[1..]);
    p.push(count);
    for chunk in syms.chunks(7) {
        let mut w: u16 = 0xC000;
        for (k, s) in chunk.iter().enumerate() {
            w |= s << (12 - 2 * k);
        }
        p.extend_from_slice(&w.to_be_bytes());
    }
    for (s, d) in syms.iter().filter(|s| **s != 0).zip(deltas) {
        if *s == 1 {
            p.push(d as u8);
        } else {
            p.extend_from_slice(&d.to_be_bytes());
        }
    }
    while p.len() % 4 != 0 {
        p.push(0);
    }
    let words = (p.len() / 4 - 1) as u16;
    p[2..4].copy_from_slice(&words.to_be_bytes());
    p
}

/// A receiver report whose LSR claims the last sender report left `REPORTED_RTT_MILLIS` ago.
fn receiver_report(media_ssrc: u32) -> Vec<u8> {
    let unix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let ntp_secs = unix.as_secs() + 2_208_988_800;
    let frac = (u64::from(unix.subsec_micros()) << 16) / 1_000_000;
    let middle = (((ntp_secs & 0xFFFF) << 16) | frac) as u32;
    let lsr = middle.wrapping_sub(((REPORTED_RTT_MILLIS << 16) / 1000) as u32);
    let mut p = vec![0x81, 201, 0, 7];
    p.extend_from_slice(&0x0BAD_CAFEu32.to_be_bytes());
    p.extend_from_slice(&media_ssrc.to_be_bytes());
    p.extend_from_slice(&[0; 12]);
    p.extend_from_slice(&lsr.to_be_bytes());
    p.extend_from_slice(&[0; 4]);
    p
}

/// Deterministic loss.
struct Lcg(u32);

impl Lcg {
    fn chance(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(1_103_515_245).wrapping_add(12345);
        f64::from(self.0 >> 8) / f64::from(1u32 << 24)
    }
}

struct Peer {
    sock: std::net::UdpSocket,
    server: SocketAddr,
    srtp: Srtp,
    epoch: Instant,
    loss: f64,
    rng: Lcg,
    video_ssrc: u32,
    arrivals: BTreeMap<u16, i64>,
    next_report: Option<u16>,
    reports: u8,
    /// Every media packet seen (plain, RED stripped), kept or dropped: seq -> (ts, bytes).
    sent_media: BTreeMap<u16, (u32, Vec<u8>)>,
    /// Media packets kept.
    received: BTreeMap<u16, Vec<u8>>,
    /// FEC packets kept.
    fec: Vec<FecPacket>,
    /// Sequence numbers of FEC packets, kept or dropped.
    fec_seqs: BTreeSet<u16>,
    /// Arrival (ms since epoch) of the first FEC packet.
    first_fec_millis: Option<u64>,
    /// Every video packet as it came off the wire (RED-wrapped with FEC on), by seq.
    raw: BTreeMap<u16, Vec<u8>>,
    /// RTX packets kept.
    rtx: Vec<Vec<u8>>,
    media_bytes: u64,
    fec_bytes: u64,
    rtx_packets: u64,
    other_payload_types: u64,
    dropped: u64,
}

impl Peer {
    fn pump(&mut self) {
        if !poll_read(&self.sock, 2) {
            return;
        }
        let at = self.epoch.elapsed().as_micros() as i64;
        for mut rx in recv_all(&self.sock) {
            if DatagramKind::of(&rx) != DatagramKind::Rtp {
                continue;
            }
            let wire = rx.len() as u64;
            let n = self.srtp.unprotect_rtp(&mut rx).expect("srtp");
            rx.truncate(n);
            let lost = self.rng.chance() < self.loss;
            if !lost {
                if let Some(seq) = transport_seqno(&rx) {
                    assert!(self.arrivals.insert(seq, at).is_none());
                    if self.next_report.is_none() {
                        self.next_report = Some(seq);
                    }
                }
            } else {
                self.dropped += 1;
            }
            self.classify(rx, wire, lost);
        }
    }

    fn classify(&mut self, p: Vec<u8>, wire: u64, lost: bool) {
        let ssrc = u32::from_be_bytes([p[8], p[9], p[10], p[11]]);
        let seq = u16::from_be_bytes([p[2], p[3]]);
        let ts = u32::from_be_bytes([p[4], p[5], p[6], p[7]]);
        let pt = p[1] & 0x7F;
        if ssrc != self.video_ssrc {
            if pt == RTX_PT || pt == RED_RTX_PT {
                self.rtx_packets += 1;
                if !lost {
                    self.rtx.push(p);
                }
            }
            return;
        }
        self.raw.insert(seq, p.clone());
        let h = header_len(&p);
        let plain = match pt {
            VIDEO_PT => p.clone(),
            RED_PT if p[h] == ULPFEC_PT => {
                self.fec_bytes += wire;
                self.fec_seqs.insert(seq);
                if self.first_fec_millis.is_none() {
                    self.first_fec_millis = Some(now_millis());
                }
                if !lost {
                    self.fec.push(FecPacket {
                        ssrc,
                        payload: p[h + 1..].to_vec(),
                    });
                }
                return;
            }
            RED_PT => {
                assert_eq!(p[h], VIDEO_PT, "RED block carries the codec payload type");
                let mut plain = p[..h].to_vec();
                plain[1] = (p[1] & 0x80) | VIDEO_PT;
                plain.extend_from_slice(&p[h + 1..]);
                plain
            }
            _ => {
                self.other_payload_types += 1;
                return;
            }
        };
        self.media_bytes += wire;
        if !lost {
            self.received.insert(seq, plain.clone());
        }
        self.sent_media.insert(seq, (ts, plain));
    }

    /// Reports everything received since the last report, as a browser does every 50 ms.
    fn report(&mut self) {
        let (Some(first), Some((&last, _))) = (self.next_report, self.arrivals.last_key_value())
        else {
            return;
        };
        if last.wrapping_sub(first) >= 0x8000 {
            return;
        }
        let arrivals: Vec<Option<i64>> = (0..=last.wrapping_sub(first))
            .map(|i| self.arrivals.get(&first.wrapping_add(i)).copied())
            .collect();
        let fb = twcc_feedback(self.video_ssrc, first, &arrivals, self.reports);
        self.reports = self.reports.wrapping_add(1);
        self.send_rtcp(fb);
        self.next_report = Some(last.wrapping_add(1));
    }

    fn send_rtcp(&mut self, mut p: Vec<u8>) {
        let len = p.len();
        p.resize(len + 64, 0);
        let n = self.srtp.protect_rtcp(&mut p, len).expect("srtcp");
        self.sock.send_to(&p[..n], self.server).unwrap();
    }
}

fn connect(video_fec: bool, loss: f64) -> (Session, Arc<CbState>, Peer, String) {
    let cb = Arc::new(CbState::default());
    let rtc = Session::create(SessionConfig {
        callbacks: Box::new(Recorder(Arc::clone(&cb))),
        highest_bps: 20_000_000,
        mtu: 1200,
        ..SessionConfig::default()
    })
    .unwrap();
    rtc.set_preferred_codec(Some("H264"));
    rtc.set_bitrate_limits(500_000, 20_000_000);
    rtc.set_video_fec(video_fec);

    let (sock, peer_port) = make_loopback_udp_sock();
    let mut dtls = Dtls::create().unwrap();
    let offer = fec_offer(peer_port, dtls.fingerprint());
    let answer = rtc
        .handle_offer(offer.as_bytes(), &["127.0.0.1"], 8192)
        .unwrap();
    let answer = String::from_utf8(answer).unwrap();
    let srv_ufrag = parse_answer_field(&answer, "a=ice-ufrag:").unwrap();
    let srv_pwd = parse_answer_field(&answer, "a=ice-pwd:").unwrap();
    let srv_fp = parse_answer_field(&answer, "a=fingerprint:sha-256 ").unwrap();
    let video_ssrc = parse_answer_ssrc(&answer);

    let server = SocketAddr::from(([127, 0, 0, 1], rtc.near_port()));
    let keys = establish_peer_ice_dtls(
        &|| rtc.get_stats(),
        &cb,
        &mut dtls,
        &sock,
        server,
        &srv_ufrag,
        &srv_pwd,
        &srv_fp,
        PEER_UFRAG,
        0x1122_3344_5566_7788,
        &[7u8; 12],
    );
    let peer = Peer {
        sock,
        server,
        srtp: Srtp::create(&srtp_keys(&keys)).unwrap(),
        epoch: Instant::now(),
        loss,
        rng: Lcg(0xFEC0_0000 ^ (loss * 1000.0) as u32),
        video_ssrc,
        arrivals: BTreeMap::new(),
        next_report: None,
        reports: 0,
        sent_media: BTreeMap::new(),
        received: BTreeMap::new(),
        fec: Vec::new(),
        fec_seqs: BTreeSet::new(),
        first_fec_millis: None,
        raw: BTreeMap::new(),
        rtx: Vec::new(),
        media_bytes: 0,
        fec_bytes: 0,
        rtx_packets: 0,
        other_payload_types: 0,
        dropped: 0,
    };
    (rtc, cb, peer, answer)
}

/// Streams 30 frames a second of 4..14 packets for `millis` (a key frame every 3 s),
/// with feedback every 50 ms and a receiver report every 250 ms. Returns each frame's
/// timestamp and the time it was sent.
fn stream(rtc: &Session, peer: &mut Peer, millis: u64) -> Vec<(u32, u64)> {
    let sps: Vec<u8> = vec![0x67, 0x42, 0xE0, 0x1F, 0xDA, 0x01, 0x40, 0x16, 0xE8];
    let pps: Vec<u8> = vec![0x68, 0xCE, 0x3C, 0x80];
    let start = now_millis();
    let deadline = start + millis;
    let mut frame = 0u32;
    let mut framed_at = 0u64;
    let mut reported_at = start;
    let mut rr_at = start;
    let mut sizes = Lcg(99);
    let mut frames = Vec::new();
    while now_millis() < deadline {
        let now = now_millis();
        if now >= framed_at + 33 {
            framed_at = now;
            let intra = frame.is_multiple_of(90);
            let len = if intra {
                30_000
            } else {
                4_500 + (sizes.chance() * 11_000.0) as usize
            };
            let nal: Vec<u8> = std::iter::once(if intra { 0x65u8 } else { 0x41 })
                .chain((0..len as u32).map(|i| (i.wrapping_mul(31) ^ frame) as u8))
                .collect();
            let mut data = (nal.len() as u32).to_be_bytes().to_vec();
            data.extend_from_slice(&nal);
            let (s, p): (&[u8], &[u8]) = if intra { (&sps, &pps) } else { (&[], &[]) };
            let ts = 3000 * (frame + 1);
            rtc.send_video_frame(&data, true, ts, intra, s, p).unwrap();
            frames.push((ts, now));
            frame += 1;
        }
        peer.pump();
        if now >= reported_at + 50 {
            reported_at = now;
            peer.report();
        }
        if now >= rr_at + 250 {
            rr_at = now;
            let rr = receiver_report(peer.video_ssrc);
            peer.send_rtcp(rr);
        }
    }
    // Let the tail arrive.
    let tail = now_millis() + 150;
    while now_millis() < tail {
        peer.pump();
    }
    frames
}

/// Outcome of one run.
#[derive(Debug)]
struct Outcome {
    frames: usize,
    frames_hit: usize,
    frames_repaired: usize,
    media_lost: usize,
    media_recovered: usize,
    overhead: f64,
    stats: Stats,
}

/// Runs the reference decoder over what arrived and checks every recovered packet byte for
/// byte; counts frames (sent after the first FEC packet, or after 2 s) that lost packets and
/// those the FEC completed.
fn judge(peer: &mut Peer, frames: &[(u32, u64)], stats: Stats) -> Outcome {
    let recovered = recover_all(&mut peer.received, &peer.fec);
    for seq in &recovered {
        let (_, original) = &peer.sent_media[seq];
        assert_eq!(
            &peer.received[seq], original,
            "packet {seq} recovered wrong"
        );
    }
    assert!(
        recovered.iter().all(|s| !peer.fec_seqs.contains(s)),
        "an FEC packet number recovered as media"
    );
    let from = peer
        .first_fec_millis
        .unwrap_or_else(|| frames.first().map_or(0, |f| f.1) + 2000);
    let measured: BTreeSet<u32> = frames
        .iter()
        .filter(|(_, at)| *at >= from)
        .map(|(ts, _)| *ts)
        .collect();
    let mut by_frame: BTreeMap<u32, Vec<u16>> = BTreeMap::new();
    for (seq, (ts, _)) in &peer.sent_media {
        if measured.contains(ts) {
            by_frame.entry(*ts).or_default().push(*seq);
        }
    }
    let recovered: BTreeSet<u16> = recovered.into_iter().collect();
    let mut out = Outcome {
        frames: by_frame.len(),
        frames_hit: 0,
        frames_repaired: 0,
        media_lost: 0,
        media_recovered: 0,
        overhead: peer.fec_bytes as f64 / (peer.fec_bytes + peer.media_bytes).max(1) as f64,
        stats,
    };
    for seqs in by_frame.values() {
        let lost: Vec<u16> = seqs
            .iter()
            .copied()
            .filter(|s| !peer.received.contains_key(s) || recovered.contains(s))
            .collect();
        if lost.is_empty() {
            continue;
        }
        out.frames_hit += 1;
        out.media_lost += lost.len();
        let back = lost.iter().filter(|s| recovered.contains(s)).count();
        out.media_recovered += back;
        if back == lost.len() {
            out.frames_repaired += 1;
        }
    }
    out
}

fn run(loss: f64, millis: u64) -> Outcome {
    let (rtc, _cb, mut peer, answer) = connect(true, loss);
    assert!(answer.contains("a=rtpmap:116 red/90000\r\n"));
    assert!(answer.contains("a=rtpmap:118 ulpfec/90000\r\n"));
    let frames = stream(&rtc, &mut peer, millis);
    let stats = rtc.get_stats();
    rtc.destroy();
    assert_eq!(peer.other_payload_types, 0);
    assert_eq!(stats.red_payload_type, RED_PT);
    assert_eq!(stats.ulpfec_payload_type, ULPFEC_PT);
    let o = judge(&mut peer, &frames, stats);
    println!(
        "loss {:>4.1}%: {} frames, {} lost packets in {} frames; FEC recovered {} packets \
         ({:.1}%), completed {} frames ({:.1}%) with no NACK; FEC share of video bytes {:.1}% \
         (host meter {:.1}%), {} FEC packets, {} RTX sent",
        loss * 100.0,
        o.frames,
        o.media_lost,
        o.frames_hit,
        o.media_recovered,
        100.0 * o.media_recovered as f64 / o.media_lost.max(1) as f64,
        o.frames_repaired,
        100.0 * o.frames_repaired as f64 / o.frames_hit.max(1) as f64,
        o.overhead * 100.0,
        o.stats.fec_share * 100.0,
        o.stats.fec_count,
        o.stats.repair_count,
    );
    o
}

#[test]
fn one_percent_loss() {
    let o = run(0.01, 15_000);
    // At the switch-on threshold protection may or may not engage; whatever FEC went out
    // must stay cheap and never recover a wrong packet (checked in `judge`).
    assert!(o.overhead < 0.25, "{o:?}");
}

#[test]
fn two_percent_loss_is_repaired_without_nack() {
    let o = run(0.02, 15_000);
    assert!(o.stats.fec_count > 0, "{o:?}");
    assert!(o.frames_hit >= 20, "{o:?}");
    // One FEC packet per window of up to ~20 packets at this rate: a window losing two
    // packets, or its FEC packet and one more, stays for NACK.
    assert!(
        o.frames_repaired * 2 >= o.frames_hit,
        "FEC completed only {} of {} frames",
        o.frames_repaired,
        o.frames_hit
    );
    assert!(o.overhead < 0.2, "{o:?}");
    assert_eq!(
        o.stats.repair_count, 0,
        "no NACK was sent, so nothing was retransmitted"
    );
}

#[test]
fn five_percent_loss_is_repaired_without_nack() {
    let o = run(0.05, 15_000);
    assert!(o.stats.fec_count > 0, "{o:?}");
    assert!(o.frames_hit >= 40, "{o:?}");
    assert!(
        o.frames_repaired * 2 >= o.frames_hit,
        "FEC completed only {} of {} frames",
        o.frames_repaired,
        o.frames_hit
    );
    assert!(o.overhead < 0.3, "{o:?}");
    assert_eq!(o.stats.repair_count, 0);
}

#[test]
fn ten_percent_loss() {
    let o = run(0.10, 15_000);
    // The loss-based controller may push the estimate down to where FEC stops; while it
    // runs, it must recover and stay within its cap.
    assert!(o.overhead < 0.45, "{o:?}");
    if o.stats.fec_count > 0 {
        assert!(o.media_recovered > 0, "{o:?}");
    }
}

/// Generic NACK (RTCP PT 205, FMT 1) for one sequence number.
fn nack(media_ssrc: u32, seq: u16) -> Vec<u8> {
    let mut p = vec![0x81, 205, 0, 3];
    p.extend_from_slice(&0x0BAD_CAFEu32.to_be_bytes());
    p.extend_from_slice(&media_ssrc.to_be_bytes());
    p.extend_from_slice(&seq.to_be_bytes());
    p.extend_from_slice(&[0, 0]);
    p
}

#[test]
fn nacked_red_and_fec_packets_come_back_as_rtx_for_red() {
    let (rtc, cb, mut peer, _) = connect(true, 0.05);
    stream(&rtc, &mut peer, 4000);
    assert!(
        !peer.fec_seqs.is_empty(),
        "no FEC packet within 4 s at 5% loss"
    );
    let fec_seq = *peer.fec_seqs.last().unwrap();
    let media_seq = *peer.sent_media.keys().last().unwrap();
    let keyframes = cb
        .keyframe_req_count
        .load(std::sync::atomic::Ordering::SeqCst);
    peer.loss = 0.0;
    peer.rtx.clear();
    for seq in [media_seq, fec_seq] {
        let n = nack(peer.video_ssrc, seq);
        peer.send_rtcp(n);
    }
    let until = now_millis() + 300;
    while now_millis() < until {
        peer.pump();
    }
    let st = rtc.get_stats();
    rtc.destroy();
    assert!(st.repair_count >= 2, "{st:?}");
    assert_eq!(
        cb.keyframe_req_count
            .load(std::sync::atomic::Ordering::SeqCst),
        keyframes,
        "an FEC packet is in the history like any other"
    );
    for seq in [media_seq, fec_seq] {
        let original = &peer.raw[&seq];
        let rtx = peer
            .rtx
            .iter()
            .find(|p| {
                let h = header_len(p);
                p.len() > h + 1 && u16::from_be_bytes([p[h], p[h + 1]]) == seq
            })
            .unwrap_or_else(|| panic!("no RTX of {seq}"));
        // RFC 4588 with apt=RED: the RED payload (block header included) after the OSN.
        assert_eq!(rtx[1] & 0x7F, RED_RTX_PT);
        assert_eq!(&rtx[4..8], &original[4..8]);
        let h = header_len(rtx);
        assert_eq!(&rtx[h + 2..], &original[header_len(original)..]);
    }
}

#[test]
fn switched_off_nothing_changes_on_the_wire() {
    let (rtc, cb, mut peer, answer) = connect(false, 0.05);
    for line in ["red/90000", "ulpfec/90000", "apt=116", " 116 117 118"] {
        assert!(!answer.contains(line), "answer carries {line:?}");
    }
    assert!(answer.contains(" UDP/TLS/RTP/SAVPF 102 103\r\n"));
    stream(&rtc, &mut peer, 3000);
    let st = rtc.get_stats();
    rtc.destroy();
    assert!(peer.sent_media.len() > 200);
    assert_eq!(peer.fec_bytes, 0);
    assert!(peer.fec_seqs.is_empty());
    assert_eq!(peer.other_payload_types, 0);
    assert_eq!((st.fec_count, st.fec_bytes, st.fec_share), (0, 0, 0.0));
    assert_eq!((st.red_payload_type, st.ulpfec_payload_type), (0, 0));
    assert!(!cb.bitrates.lock().unwrap().is_empty());
    // Plain packets only: H.264 straight in the RTP payload, sequence numbers back to back.
    let seqs: Vec<u16> = peer.sent_media.keys().copied().collect();
    assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1));
}

#[test]
fn clean_link_sends_red_but_no_fec() {
    let (rtc, _cb, mut peer, answer) = connect(true, 0.0);
    assert!(answer.contains(" UDP/TLS/RTP/SAVPF 102 103 116 117 118\r\n"));
    stream(&rtc, &mut peer, 3000);
    let st = rtc.get_stats();
    assert_eq!(rtc.video_fec_overhead(), 0.0);
    rtc.destroy();
    assert!(peer.sent_media.len() > 200);
    assert_eq!(st.fec_count, 0);
    assert_eq!(peer.fec_bytes, 0);
    let seqs: Vec<u16> = peer.sent_media.keys().copied().collect();
    assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1));
}
