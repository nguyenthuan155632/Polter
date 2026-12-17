//! End to end over loopback: a minimal browser-like peer built from the leaf crates sends a
//! Chrome-style offer, answers the host's connectivity checks, completes ICE and DTLS as
//! client, opens the data channel, exchanges messages both ways, and depacketizes the SRTP
//! video it receives back into the NAL units that were sent.

mod common;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use common::*;
use polter_dtls::{Dtls, FeedResult};
use polter_rtc::{CodecChoice, Session, SessionConfig, VideoFrame};
use polter_sctp::{Sctp, SctpConfig};
use polter_srtp::Srtp;
use polter_stun::{process_message, write_binding_request, DatagramKind};

const PEER_UFRAG: &str = "Brws";
const PEER_PWD: &str = "browserIcePassword0123456";

fn browser_offer(peer_port: u16, fp: &str) -> String {
    format!(
        "v=0\r\n\
         o=- 4611731400430051336 2 IN IP4 127.0.0.1\r\n\
         s=-\r\n\
         t=0 0\r\n\
         a=group:BUNDLE 0 1 2\r\n\
         a=extmap-allow-mixed\r\n\
         a=msid-semantic: WMS\r\n\
         m=video 9 UDP/TLS/RTP/SAVPF 96 97 102 103\r\n\
         c=IN IP4 0.0.0.0\r\n\
         a=rtcp:9 IN IP4 0.0.0.0\r\n\
         a=candidate:3442447574 1 udp 2122260223 127.0.0.1 {peer_port} typ host generation 0 network-id 1\r\n\
         a=ice-ufrag:{PEER_UFRAG}\r\n\
         a=ice-pwd:{PEER_PWD}\r\n\
         a=ice-options:trickle\r\n\
         a=fingerprint:sha-256 {fp}\r\n\
         a=setup:actpass\r\n\
         a=mid:0\r\n\
         a=extmap:1 urn:ietf:params:rtp-hdrext:toffset\r\n\
         a=extmap:3 http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01\r\n\
         a=extmap:12 http://www.webrtc.org/experiments/rtp-hdrext/playout-delay\r\n\
         a=recvonly\r\n\
         a=rtcp-mux\r\n\
         a=rtcp-rsize\r\n\
         a=rtpmap:96 VP8/90000\r\n\
         a=rtcp-fb:96 goog-remb\r\n\
         a=rtcp-fb:96 transport-cc\r\n\
         a=rtcp-fb:96 ccm fir\r\n\
         a=rtcp-fb:96 nack\r\n\
         a=rtcp-fb:96 nack pli\r\n\
         a=rtpmap:97 rtx/90000\r\n\
         a=fmtp:97 apt=96\r\n\
         a=rtpmap:102 H264/90000\r\n\
         a=rtcp-fb:102 goog-remb\r\n\
         a=rtcp-fb:102 transport-cc\r\n\
         a=rtcp-fb:102 ccm fir\r\n\
         a=rtcp-fb:102 nack\r\n\
         a=rtcp-fb:102 nack pli\r\n\
         a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\n\
         a=rtpmap:103 rtx/90000\r\n\
         a=fmtp:103 apt=102\r\n\
         m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
         c=IN IP4 0.0.0.0\r\n\
         a=rtcp:9 IN IP4 0.0.0.0\r\n\
         a=ice-ufrag:{PEER_UFRAG}\r\n\
         a=ice-pwd:{PEER_PWD}\r\n\
         a=ice-options:trickle\r\n\
         a=fingerprint:sha-256 {fp}\r\n\
         a=setup:actpass\r\n\
         a=mid:1\r\n\
         a=recvonly\r\n\
         a=rtcp-mux\r\n\
         a=rtpmap:111 opus/48000/2\r\n\
         a=rtcp-fb:111 transport-cc\r\n\
         a=fmtp:111 minptime=10;useinbandfec=1\r\n\
         m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n\
         c=IN IP4 0.0.0.0\r\n\
         a=ice-ufrag:{PEER_UFRAG}\r\n\
         a=ice-pwd:{PEER_PWD}\r\n\
         a=ice-options:trickle\r\n\
         a=fingerprint:sha-256 {fp}\r\n\
         a=setup:actpass\r\n\
         a=mid:2\r\n\
         a=sctp-port:5000\r\n\
         a=max-message-size:262144\r\n"
    )
}

/// The browser side: socket, DTLS client, SCTP client, SRTP once keyed, and what arrived.
struct Browser {
    sock: std::net::UdpSocket,
    server: SocketAddr,
    srv_ufrag: String,
    dtls: Dtls,
    sctp: Sctp,
    srtp: Option<Srtp>,
    keys: Option<polter_dtls::SrtpKeys>,
    dc_msgs: Vec<Vec<u8>>,
    rtp: Vec<Vec<u8>>,
    stun_responses_sent: usize,
}

impl Browser {
    /// Handles everything queued on the socket.
    fn pump(&mut self) {
        if !poll_read(&self.sock, 5) {
            return;
        }
        for mut rx in recv_all(&self.sock) {
            match DatagramKind::of(&rx) {
                DatagramKind::Stun => {
                    // Answer the host's connectivity checks like a browser does.
                    let mut resp = [0u8; 256];
                    if let Ok(out) = process_message(
                        &rx,
                        Some(&self.server),
                        PEER_UFRAG,
                        PEER_PWD,
                        &self.srv_ufrag,
                        "",
                        &[],
                        &mut resp,
                    ) {
                        if out.is_request() && out.reply_len() > 0 {
                            self.sock
                                .send_to(&resp[..out.reply_len()], self.server)
                                .unwrap();
                            self.stun_responses_sent += 1;
                        }
                    }
                }
                DatagramKind::Dtls => {
                    let r = self.dtls.feed_packet(&rx, now_millis()).unwrap();
                    flush_dtls(&mut self.dtls, &self.sock, self.server);
                    match r {
                        FeedResult::Connected(k) => {
                            self.srtp = Some(Srtp::create(&srtp_keys(&k)).unwrap());
                            self.keys = Some(k);
                            let mut cb = PeerSctpCb {
                                dtls: &mut self.dtls,
                                sock: &self.sock,
                                server: self.server,
                                msgs: &mut self.dc_msgs,
                            };
                            self.sctp.start(now_millis(), &mut cb);
                        }
                        FeedResult::AppData => {
                            let mut buf = [0u8; 1600];
                            loop {
                                let n = self.dtls.read_app_data(&mut buf).unwrap();
                                if n == 0 {
                                    break;
                                }
                                let mut cb = PeerSctpCb {
                                    dtls: &mut self.dtls,
                                    sock: &self.sock,
                                    server: self.server,
                                    msgs: &mut self.dc_msgs,
                                };
                                self.sctp
                                    .feed_packet(&buf[..n], now_millis(), &mut cb)
                                    .unwrap();
                            }
                        }
                        FeedResult::Pending => {}
                    }
                }
                DatagramKind::Rtp => {
                    if let Some(srtp) = &self.srtp {
                        let n = srtp.unprotect_rtp(&mut rx).unwrap();
                        rx.truncate(n);
                        self.rtp.push(rx);
                    }
                }
                DatagramKind::Rtcp | DatagramKind::Unknown => {}
            }
        }
    }

    fn tick(&mut self) {
        let now = now_millis();
        if self.keys.is_none() {
            self.dtls.tick(now).unwrap();
            flush_dtls(&mut self.dtls, &self.sock, self.server);
        } else {
            let mut cb = PeerSctpCb {
                dtls: &mut self.dtls,
                sock: &self.sock,
                server: self.server,
                msgs: &mut self.dc_msgs,
            };
            self.sctp.tick(now, &mut cb);
        }
    }
}

/// Header length of an RTP packet including its extension block.
fn rtp_header_len(p: &[u8]) -> usize {
    let cc = usize::from(p[0] & 0x0F);
    let mut h = 12 + 4 * cc;
    if p[0] & 0x10 != 0 {
        let words = usize::from(u16::from_be_bytes([p[h + 2], p[h + 3]]));
        h += 4 + 4 * words;
    }
    h
}

/// Depacketizes RFC 6184 single NAL, STAP-A and FU-A payloads, in sequence order.
fn depacketize_h264(pkts: &[&Vec<u8>]) -> Vec<Vec<u8>> {
    let mut nals = Vec::new();
    let mut fu: Option<Vec<u8>> = None;
    for p in pkts {
        let pay = &p[rtp_header_len(p)..];
        let nal_type = pay[0] & 0x1F;
        match nal_type {
            24 => {
                let mut off = 1;
                while off + 2 <= pay.len() {
                    let len = usize::from(u16::from_be_bytes([pay[off], pay[off + 1]]));
                    nals.push(pay[off + 2..off + 2 + len].to_vec());
                    off += 2 + len;
                }
            }
            28 => {
                let ind = pay[0];
                let hdr = pay[1];
                if hdr & 0x80 != 0 {
                    fu = Some(vec![(ind & 0xE0) | (hdr & 0x1F)]);
                }
                let buf = fu.as_mut().expect("FU-A continuation without start");
                buf.extend_from_slice(&pay[2..]);
                if hdr & 0x40 != 0 {
                    nals.push(fu.take().unwrap());
                }
            }
            _ => nals.push(pay.to_vec()),
        }
    }
    nals
}

fn annexb(nals: &[&[u8]]) -> Vec<u8> {
    let mut v = Vec::new();
    for n in nals {
        v.extend_from_slice(&[0, 0, 0, 1]);
        v.extend_from_slice(n);
    }
    v
}

fn avcc(nals: &[&[u8]]) -> Vec<u8> {
    let mut v = Vec::new();
    for n in nals {
        v.extend_from_slice(&(n.len() as u32).to_be_bytes());
        v.extend_from_slice(n);
    }
    v
}

#[test]
fn browser_peer_end_to_end() {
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
    let dtls = Dtls::create().unwrap();
    let offer = browser_offer(peer_port, dtls.fingerprint());
    let answer = rtc
        .handle_offer(offer.as_bytes(), &["127.0.0.1"], 8192)
        .unwrap();
    let answer = String::from_utf8(answer).unwrap();
    assert!(answer.contains("a=setup:passive"));
    assert!(answer.contains("a=rtpmap:102 H264/90000"));
    assert!(answer.contains("m=audio "));
    assert!(answer.contains("a=sctp-port:5000"));
    let srv_ufrag = parse_answer_field(&answer, "a=ice-ufrag:").unwrap();
    let srv_pwd = parse_answer_field(&answer, "a=ice-pwd:").unwrap();
    let srv_fp = parse_answer_field(&answer, "a=fingerprint:sha-256 ").unwrap();
    let video_source_id = parse_answer_ssrc(&answer);

    let server = SocketAddr::from(([127, 0, 0, 1], rtc.near_port()));
    let scfg = SctpConfig {
        near_port: 5000,
        far_port: 5000,
        is_initiator: true,
    };
    let sctp = Sctp::create(&scfg, &mut |b: &mut [u8]| {
        polter_srtp::random_bytes(b).is_ok()
    })
    .unwrap();
    let mut br = Browser {
        sock,
        server,
        srv_ufrag: srv_ufrag.clone(),
        dtls,
        sctp,
        srtp: None,
        keys: None,
        dc_msgs: Vec::new(),
        rtp: Vec::new(),
        stun_responses_sent: 0,
    };
    // setup:actpass answered with passive: the browser is the DTLS client.
    br.dtls.start(false, &srv_fp).unwrap();

    // ICE: one authenticated Binding Request towards the host.
    let mut req = [0u8; 256];
    let n = write_binding_request(
        &srv_ufrag,
        PEER_UFRAG,
        &srv_pwd,
        0x0102_0304_0506_0708,
        &[7u8; 12],
        &mut req,
    )
    .unwrap();
    br.sock.send_to(&req[..n], server).unwrap();

    // ICE + DTLS + SCTP association + DCEP open + messages both ways.
    let small_to_host = br#"{"type":"key","code":"KeyA"}"#.to_vec();
    let big_to_host: Vec<u8> = (0..20_000u32).map(|i| b'a' + (i % 26) as u8).collect();
    let small_to_peer = br#"{"type":"clipboard","text":"hello"}"#.to_vec();
    let big_to_peer: Vec<u8> = (0..30_000u32).map(|i| b'A' + (i % 26) as u8).collect();
    let (mut kicked, mut dcep_sent, mut peer_sent, mut host_sent) = (false, false, false, false);
    let deadline = now_millis() + 8000;
    while now_millis() < deadline
        && !(cb.dc_msg_count.load(Ordering::SeqCst) >= 2 && br.dc_msgs.len() >= 2)
    {
        if !kicked && rtc.get_stats().ice_ready {
            kicked = true;
        }
        br.pump();
        if kicked {
            br.tick();
        }
        let now = now_millis();
        if !dcep_sent && br.sctp.is_established() {
            let mut open = vec![0x03u8, 0, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0];
            open.extend_from_slice(b"input");
            let mut pcb = PeerSctpCb {
                dtls: &mut br.dtls,
                sock: &br.sock,
                server,
                msgs: &mut br.dc_msgs,
            };
            br.sctp.submit_message(0, 50, &open, now, &mut pcb).unwrap();
            dcep_sent = true;
        }
        if !peer_sent && br.sctp.is_dc_open() {
            br.sctp.enqueue_text(&small_to_host).unwrap();
            br.sctp.enqueue_text(&big_to_host).unwrap();
            peer_sent = true;
        }
        if !host_sent && cb.dc_open_count.load(Ordering::SeqCst) >= 1 {
            rtc.send_datachannel(&small_to_peer).unwrap();
            rtc.send_datachannel(&big_to_peer).unwrap();
            host_sent = true;
        }
    }
    assert_eq!(cb.connected_count.load(Ordering::SeqCst), 1);
    assert_eq!(*cb.dc_label.lock().unwrap(), "input");
    let host_got = cb.dc_msgs.lock().unwrap().clone();
    assert_eq!(host_got, vec![small_to_host, big_to_host]);
    assert_eq!(br.dc_msgs, vec![small_to_peer, big_to_peer]);
    assert!(br.stun_responses_sent > 0);
    let st = rtc.get_stats();
    assert!(st.connected && st.ice_ready && st.dtls_ready);
    assert!(st.association_up && st.channel_open);
    assert_eq!(st.chosen_codec, CodecChoice::H264);
    assert_eq!(st.video_payload_type, 102);
    assert_eq!(st.repair_payload_type, 103);
    assert_eq!(st.transport_cc_ext, 3);
    assert!(st.sends_audio);
    assert_eq!(st.audio_payload_type, 111);

    // Video: a keyframe with SPS/PPS and a large IDR slice (FU-A), then two P frames (one
    // Annex B with two slices).
    let sps: Vec<u8> = vec![0x67, 0x42, 0xE0, 0x1F, 0xDA, 0x01, 0x40, 0x16, 0xE8];
    let pps: Vec<u8> = vec![0x68, 0xCE, 0x3C, 0x80];
    let idr: Vec<u8> = std::iter::once(0x65u8)
        .chain((0..5000u32).map(|i| (i * 7 + 3) as u8))
        .collect();
    let p1: Vec<u8> = std::iter::once(0x41u8)
        .chain((0..300u32).map(|i| (i * 13) as u8))
        .collect();
    let p2a: Vec<u8> = std::iter::once(0x41u8)
        .chain((0..2500u32).map(|i| (i ^ 0x5A) as u8))
        .collect();
    let p2b: Vec<u8> = vec![0x41, 0x9A, 0x00, 0x11, 0x22];

    let f1 = avcc(&[&idr]);
    let n1 = rtc
        .send_video_frame_ex(&VideoFrame {
            codec: CodecChoice::H264,
            data: &f1,
            length_prefixed: true,
            rtp_ticks: 3000,
            is_intra: true,
            vps: &[],
            sps: &sps,
            pps: &pps,
        })
        .unwrap();
    let f2 = avcc(&[&p1]);
    let n2 = rtc
        .send_video_frame(&f2, true, 6000, false, &[], &[])
        .unwrap();
    let f3 = annexb(&[&p2a, &p2b]);
    let n3 = rtc
        .send_video_frame(&f3, false, 9000, false, &[], &[])
        .unwrap();
    let total = n1 + n2 + n3;
    assert!(n1 >= 6 && n2 == 1 && n3 >= 4);

    let deadline = now_millis() + 3000;
    while now_millis() < deadline && br.rtp.len() < total {
        br.pump();
        br.tick();
    }
    assert_eq!(br.rtp.len(), total);

    let mut by_seq: BTreeMap<u16, &Vec<u8>> = BTreeMap::new();
    for p in &br.rtp {
        assert_eq!(p[1] & 0x7F, 102);
        assert_eq!(
            u32::from_be_bytes([p[8], p[9], p[10], p[11]]),
            video_source_id
        );
        assert!(p[0] & 0x10 != 0, "header extensions expected");
        by_seq.insert(u16::from_be_bytes([p[2], p[3]]), p);
    }
    let ordered: Vec<&Vec<u8>> = by_seq.values().copied().collect();
    let ts_of = |p: &Vec<u8>| u32::from_be_bytes([p[4], p[5], p[6], p[7]]);
    let frames: Vec<Vec<&Vec<u8>>> = [3000u32, 6000, 9000]
        .iter()
        .map(|&ts| ordered.iter().copied().filter(|p| ts_of(p) == ts).collect())
        .collect();
    for f in &frames {
        let (last, rest) = f.split_last().unwrap();
        assert!(last[1] & 0x80 != 0, "marker on the last packet of a frame");
        assert!(rest.iter().all(|p| p[1] & 0x80 == 0));
    }
    assert_eq!(
        depacketize_h264(&frames[0]),
        vec![sps.clone(), pps.clone(), idr]
    );
    assert_eq!(depacketize_h264(&frames[1]), vec![p1]);
    assert_eq!(depacketize_h264(&frames[2]), vec![p2a, p2b]);

    let deadline = now_millis() + 1000;
    let mut st = rtc.get_stats();
    while now_millis() < deadline && st.packet_count < total as u64 {
        usleep(5000);
        st = rtc.get_stats();
    }
    assert_eq!(st.packet_count, total as u64);
    assert_eq!(st.frames_packed, 3);
    assert_eq!(st.intra_packed, 1);
    assert_eq!(st.outbox_drops, 0);

    rtc.destroy();
    assert_eq!(cb.disconnected_count.load(Ordering::SeqCst), 0);
}
