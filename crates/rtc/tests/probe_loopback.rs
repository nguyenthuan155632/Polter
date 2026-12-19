//! Bandwidth probing over loopback: a browser-like peer acknowledges every packet with
//! transport-wide feedback, the host answers with probe padding on the retransmission stream,
//! and the padding is checked to be what a browser accepts (RTX of recent video, or RTX
//! padding-only packets) and to be counted by the estimator.

mod common;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use common::*;
use polter_dtls::Dtls;
use polter_rtc::{Session, SessionConfig};
use polter_srtp::Srtp;
use polter_stun::DatagramKind;

const PEER_UFRAG: &str = "Prob";
const PEER_PWD: &str = "probePeerIcePassword01234";
const TWCC_EXT: u8 = 3;
const VIDEO_PT: u8 = 102;
const RTX_PT: u8 = 103;

fn video_offer(peer_port: u16, fp: &str, with_rtx: bool) -> String {
    let (formats, rtx) = if with_rtx {
        (
            "102 103",
            "a=rtpmap:103 rtx/90000\r\na=fmtp:103 apt=102\r\n",
        )
    } else {
        ("102", "")
    };
    format!(
        "v=0\r\n\
         o=- 4611731400430051337 2 IN IP4 127.0.0.1\r\n\
         s=-\r\n\
         t=0 0\r\n\
         a=group:BUNDLE 0\r\n\
         a=msid-semantic: WMS\r\n\
         m=video 9 UDP/TLS/RTP/SAVPF {formats}\r\n\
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
         {rtx}"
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

struct Peer {
    sock: std::net::UdpSocket,
    server: SocketAddr,
    srtp: Srtp,
    epoch: Instant,
    /// Decrypted RTP packets in arrival order.
    rtp: Vec<Vec<u8>>,
    /// Arrival time (us since `epoch`) by transport-wide sequence number.
    arrivals: BTreeMap<u16, i64>,
    next_report: Option<u16>,
    reports: u8,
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
            let n = self.srtp.unprotect_rtp(&mut rx).expect("srtp");
            rx.truncate(n);
            if let Some(seq) = transport_seqno(&rx) {
                assert!(
                    self.arrivals.insert(seq, at).is_none(),
                    "transport-wide sequence number {seq} sent twice"
                );
                if self.next_report.is_none() {
                    self.next_report = Some(seq);
                }
            }
            self.rtp.push(rx);
        }
    }

    /// Reports everything received since the last report, as a browser does every 50 ms.
    fn report(&mut self, media_ssrc: u32) {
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
        let mut fb = twcc_feedback(media_ssrc, first, &arrivals, self.reports);
        self.reports = self.reports.wrapping_add(1);
        let len = fb.len();
        fb.resize(len + 64, 0);
        let n = self.srtp.protect_rtcp(&mut fb, len).expect("srtcp");
        self.sock.send_to(&fb[..n], self.server).unwrap();
        self.next_report = Some(last.wrapping_add(1));
    }
}

/// Opens a session against a loopback peer; returns the session, the peer, the video SSRC
/// and the RTX SSRC (0 when RTX is not negotiated).
fn connect(with_rtx: bool) -> (Session, Arc<CbState>, Peer, u32, u32) {
    let cb = Arc::new(CbState::default());
    let rtc = Session::create(SessionConfig {
        callbacks: Box::new(Recorder(Arc::clone(&cb))),
        highest_bps: 20_000_000,
        mtu: 1200,
        ..SessionConfig::default()
    })
    .unwrap();
    rtc.set_preferred_codec(Some("H264"));
    rtc.set_bitrate_limits(300_000, 20_000_000);

    let (sock, peer_port) = make_loopback_udp_sock();
    let mut dtls = Dtls::create().unwrap();
    let offer = video_offer(peer_port, dtls.fingerprint(), with_rtx);
    let answer = rtc
        .handle_offer(offer.as_bytes(), &["127.0.0.1"], 8192)
        .unwrap();
    let answer = String::from_utf8(answer).unwrap();
    let srv_ufrag = parse_answer_field(&answer, "a=ice-ufrag:").unwrap();
    let srv_pwd = parse_answer_field(&answer, "a=ice-pwd:").unwrap();
    let srv_fp = parse_answer_field(&answer, "a=fingerprint:sha-256 ").unwrap();
    let video_ssrc = parse_answer_ssrc(&answer);
    let rtx_ssrc = parse_answer_field(&answer, "a=ssrc-group:FID ")
        .map(|v| v.split(' ').nth(1).unwrap().parse().unwrap())
        .unwrap_or(0);
    assert_eq!(rtx_ssrc != 0, with_rtx);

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
        &[9u8; 12],
    );
    let peer = Peer {
        sock,
        server,
        srtp: Srtp::create(&srtp_keys(&keys)).unwrap(),
        epoch: Instant::now(),
        rtp: Vec::new(),
        arrivals: BTreeMap::new(),
        next_report: None,
        reports: 0,
    };
    (rtc, cb, peer, video_ssrc, rtx_ssrc)
}

/// Streams small frames for `millis`, acknowledging every 50 ms, until `done` holds.
fn stream(
    rtc: &Session,
    peer: &mut Peer,
    video_ssrc: u32,
    millis: u64,
    done: &dyn Fn(&Peer) -> bool,
) {
    let sps: Vec<u8> = vec![0x67, 0x42, 0xE0, 0x1F, 0xDA, 0x01, 0x40, 0x16, 0xE8];
    let pps: Vec<u8> = vec![0x68, 0xCE, 0x3C, 0x80];
    let deadline = now_millis() + millis;
    let mut frame = 0u32;
    let mut framed_at = 0u64;
    let mut reported_at = now_millis();
    while now_millis() < deadline && !done(peer) {
        let now = now_millis();
        if now >= framed_at + 33 {
            framed_at = now;
            let intra = frame == 0;
            let nal: Vec<u8> = std::iter::once(if intra { 0x65u8 } else { 0x41 })
                .chain((0..2400u32).map(|i| (i * 31 + frame) as u8))
                .collect();
            let mut data = (nal.len() as u32).to_be_bytes().to_vec();
            data.extend_from_slice(&nal);
            let (s, p): (&[u8], &[u8]) = if intra { (&sps, &pps) } else { (&[], &[]) };
            rtc.send_video_frame(&data, true, 3000 * (frame + 1), intra, s, p)
                .unwrap();
            frame += 1;
        }
        peer.pump();
        if now >= reported_at + 50 {
            reported_at = now;
            peer.report(video_ssrc);
        }
    }
}

#[test]
fn feedback_draws_rtx_probe_padding_the_viewer_can_take() {
    let (rtc, _cb, mut peer, video_ssrc, rtx_ssrc) = connect(true);
    let start_bps = rtc.get_stats().estimate_bps;
    stream(&rtc, &mut peer, video_ssrc, 4000, &|p| {
        p.rtp.iter().filter(|r| r[1] & 0x7F == RTX_PT).count() >= 40
    });
    // Let the last cluster be reported and judged.
    stream(&rtc, &mut peer, video_ssrc, 300, &|_| false);
    let st = rtc.get_stats();
    rtc.destroy();

    let media: BTreeMap<u16, &Vec<u8>> = peer
        .rtp
        .iter()
        .filter(|p| p[1] & 0x7F == VIDEO_PT)
        .map(|p| (u16::from_be_bytes([p[2], p[3]]), p))
        .collect();
    let rtx: Vec<&Vec<u8>> = peer.rtp.iter().filter(|p| p[1] & 0x7F == RTX_PT).collect();
    assert!(!media.is_empty());
    assert!(rtx.len() >= 40, "only {} probe packets", rtx.len());

    let mut repeats = 0;
    let mut padding_only = 0;
    for p in &rtx {
        assert_eq!(u32::from_be_bytes([p[8], p[9], p[10], p[11]]), rtx_ssrc);
        assert!(
            transport_seqno(p).is_some(),
            "probe packet without transport-wide seqno"
        );
        let h = header_len(p);
        if p[0] & 0x20 != 0 {
            // RTP padding: the last octet counts the padding, nothing else is carried.
            let pad = usize::from(p[p.len() - 1]);
            assert!(
                pad >= 1 && h + pad == p.len(),
                "padding-only packet carries payload"
            );
            padding_only += 1;
        } else {
            // RFC 4588: original sequence number, then the original payload.
            let osn = u16::from_be_bytes([p[h], p[h + 1]]);
            let original = media.get(&osn).expect("RTX repeats a packet never sent");
            assert_eq!(&p[h + 2..], &original[header_len(original)..]);
            assert_eq!(p[4..8], original[4..8], "RTX keeps the original timestamp");
            repeats += 1;
        }
    }
    assert!(repeats > 0, "no RTX repeat of recent video");
    assert_eq!(padding_only + repeats, rtx.len());
    // The clean loopback path lets the probe raise the estimate.
    assert!(
        st.estimate_bps > start_bps,
        "estimate {} not above the start {}",
        st.estimate_bps,
        start_bps
    );
    assert!(st.estimate_bps <= 20_000_000);
    assert_eq!(st.repair_count, 0, "padding is not counted as NACK repair");
}

#[test]
fn no_padding_without_rtx() {
    let (rtc, _cb, mut peer, video_ssrc, _) = connect(false);
    stream(&rtc, &mut peer, video_ssrc, 1500, &|_| false);
    rtc.destroy();
    assert!(peer.rtp.len() > 20);
    assert!(peer.rtp.iter().all(|p| p[1] & 0x7F == VIDEO_PT));
}

#[test]
fn no_padding_at_a_fixed_rate() {
    let (rtc, _cb, mut peer, video_ssrc, _) = connect(true);
    rtc.set_bitrate_limits(6_000_000, 6_000_000);
    stream(&rtc, &mut peer, video_ssrc, 1500, &|_| false);
    rtc.destroy();
    assert!(peer.rtp.len() > 20);
    assert!(peer.rtp.iter().all(|p| p[1] & 0x7F == VIDEO_PT));
}
