//! Session scenarios over loopback against a scripted peer (DTLS client, raw STUN, SRTP,
//! SCTP), plus the peer `a=max-message-size` enforcement check.

mod common;

use std::net::{Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use common::*;
use polter_dtls::{Dtls, FeedResult};
use polter_rtc::{RtcError, Session, SessionConfig};
use polter_sctp::{Sctp, SctpConfig};
use polter_srtp::Srtp;
use polter_stun::{demux_packet, stun_build_binding_request, PktKind};

fn with_rtc<R>(cb: &CbState, f: impl FnOnce(&Session) -> R) -> R {
    let g = cb.rtc_handle.lock().unwrap();
    f(g.as_ref().expect("session already destroyed"))
}

fn new_session(cb: &Arc<CbState>, tailscale_only: bool) -> u16 {
    let cfg = SessionConfig {
        callbacks: Box::new(Recorder(Arc::clone(cb))),
        max_bitrate_bps: 10_000_000,
        mtu: 1200,
        tailscale_only,
        ..SessionConfig::default()
    };
    let rtc = Session::create(cfg).unwrap();
    let port = rtc.local_port();
    assert!(port > 0);
    *cb.rtc_handle.lock().unwrap() = Some(rtc);
    port
}

fn srv_v4(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

const SPS: [u8; 8] = [0x67, 0x64, 0x00, 0x32, 0xAC, 0xD9, 0x40, 0x50];
const PPS: [u8; 4] = [0x68, 0xEB, 0xEC, 0xB2];

fn idr_avcc(fill: u8) -> Vec<u8> {
    let mut avcc = vec![0, 0, 0, 64, 0x65];
    avcc.extend(std::iter::repeat_n(fill, 63));
    avcc
}

fn rtcp_fb(fmt: u8, pt: u8, words: u16, media_ssrc: u32, fci: &[u8]) -> Vec<u8> {
    let mut p = vec![0x80 | fmt, pt];
    p.extend_from_slice(&words.to_be_bytes());
    p.extend_from_slice(&1u32.to_be_bytes());
    p.extend_from_slice(&media_ssrc.to_be_bytes());
    p.extend_from_slice(fci);
    p
}

fn protect_rtcp(srtp: &Srtp, pkt: &[u8]) -> Vec<u8> {
    let mut buf = [0u8; 64];
    buf[..pkt.len()].copy_from_slice(pkt);
    let n = srtp.protect_rtcp(&mut buf, pkt.len()).unwrap();
    buf[..n].to_vec()
}

fn run_session_scenario(destroy_inside_callback: bool) {
    let cb = Arc::new(CbState {
        destroy_on_disconnect: destroy_inside_callback,
        ..CbState::default()
    });
    let server_port = new_session(&cb, false);
    let server = srv_v4(server_port);

    let (peer_sock, peer_port) = make_loopback_udp_sock();
    let mut peer_dtls = Dtls::create().unwrap();

    let peer_ufrag = "peerufrg";
    let peer_pwd = "peerpassword123456789012";
    let offer_sdp = format!(
        "v=0\r\n\
         o=- 1001 2 IN IP4 127.0.0.1\r\n\
         s=-\r\n\
         t=0 0\r\n\
         a=group:BUNDLE 0\r\n\
         m=video 9 UDP/TLS/RTP/SAVPF 104 105\r\n\
         c=IN IP4 127.0.0.1\r\n\
         a=candidate:1 1 udp 2122260223 127.0.0.1 {peer_port} typ host generation 0\r\n\
         a=ice-ufrag:{peer_ufrag}\r\n\
         a=ice-pwd:{peer_pwd}\r\n\
         a=fingerprint:sha-256 {}\r\n\
         a=setup:active\r\n\
         a=mid:0\r\n\
         a=recvonly\r\n\
         a=rtcp-mux\r\n\
         a=extmap:3 http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01\r\n\
         a=rtpmap:104 H264/90000\r\n\
         a=rtcp-fb:104 nack\r\n\
         a=rtcp-fb:104 nack pli\r\n\
         a=rtcp-fb:104 transport-cc\r\n\
         a=fmtp:104 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=640032\r\n\
         a=rtpmap:105 rtx/90000\r\n\
         a=fmtp:105 apt=104\r\n",
        peer_dtls.fingerprint()
    );

    let answer = with_rtc(&cb, |r| {
        r.handle_offer(offer_sdp.as_bytes(), &["127.0.0.1"], 4096)
    })
    .unwrap();
    let answer = String::from_utf8(answer).unwrap();

    let srv_ufrag = parse_answer_field(&answer, "a=ice-ufrag:").unwrap();
    let srv_pwd = parse_answer_field(&answer, "a=ice-pwd:").unwrap();
    let srv_fp = parse_answer_field(&answer, "a=fingerprint:sha-256 ").unwrap();
    let srv_ssrc = parse_answer_ssrc(&answer);
    assert_ne!(srv_ssrc, 0);
    let fid = parse_answer_field(&answer, "a=ssrc-group:FID ").unwrap();
    let mut it = fid.split(' ').map(|s| s.parse::<u32>().unwrap());
    let fid_vid_ssrc = it.next().unwrap();
    let fid_rtx_ssrc = it.next().unwrap();
    assert!(fid_vid_ssrc == srv_ssrc && fid_rtx_ssrc != 0 && fid_rtx_ssrc != srv_ssrc);

    // Step 1: ICE + DTLS.
    let tx_id = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
    let stats = || with_rtc(&cb, |r| r.get_stats());
    let peer_keys = establish_peer_ice_dtls(
        &stats,
        &cb,
        &mut peer_dtls,
        &peer_sock,
        server,
        &srv_ufrag,
        &srv_pwd,
        &srv_fp,
        peer_ufrag,
        0x1122_3344_5566_7788,
        &tx_id,
    );
    assert_eq!(cb.disconnected_count.load(Ordering::SeqCst), 0);

    // Step 2: an oversized (> 1600 B) DTLS datagram from the peer and DTLS from a rogue
    // socket must not disconnect the session.
    let big_dtls = [0x16u8; 1700];
    let _ = peer_sock.send_to(&big_dtls, server);
    let (rogue_sock, _) = make_loopback_udp_sock();
    let _ = rogue_sock.send_to(&[0x15u8; 64], server);
    drop(rogue_sock);

    // Step 3: authenticated RTCP PLI -> on_request_keyframe.
    let peer_srtp = Srtp::create(&srtp_keys(&peer_keys)).unwrap();
    let pli = protect_rtcp(&peer_srtp, &rtcp_fb(1, 206, 2, srv_ssrc, &[]));
    assert_eq!(peer_sock.send_to(&pli, server).unwrap(), pli.len());

    let deadline = now_ms() + 2000;
    while now_ms() < deadline && cb.keyframe_req_count.load(Ordering::SeqCst) == 0 {
        usleep(5000);
    }
    assert_eq!(cb.keyframe_req_count.load(Ordering::SeqCst), 1);

    let st = stats();
    assert!(st.connected);
    assert_eq!(st.pli_count, 1);
    assert_eq!(cb.disconnected_count.load(Ordering::SeqCst), 0);

    // An H.264 IDR frame reaches the peer and the stats count the sendto() calls.
    let avcc = idr_avcc(0xAB);
    let sent_pkts = with_rtc(&cb, |r| {
        r.send_video_frame(&avcc, true, 90000, true, &SPS, &PPS)
    });
    assert_eq!(sent_pkts, Ok(2));

    let mut rtp_received = 0;
    let mut first_orig_seq = 0u16;
    let deadline = now_ms() + 2000;
    while now_ms() < deadline && rtp_received < 2 {
        if poll_read(&peer_sock, 10) {
            for mut rx in recv_all(&peer_sock) {
                if demux_packet(&rx) == PktKind::Rtp {
                    let rlen = peer_srtp.unprotect_rtp(&mut rx).unwrap();
                    assert!(rlen > 12);
                    if rtp_received == 0 {
                        first_orig_seq = u16::from_be_bytes([rx[2], rx[3]]);
                    }
                    rtp_received += 1;
                }
            }
        }
    }
    assert_eq!(rtp_received, 2);
    let deadline = now_ms() + 500;
    let mut st;
    loop {
        st = stats();
        if st.packets_sent >= 2 || now_ms() >= deadline {
            break;
        }
        usleep(5000);
    }
    assert!(
        st.packets_sent == 2 && st.bytes_sent > 0 && st.frames_sent == 1 && st.keyframes_sent == 1
    );

    // Step 3b: generic NACK for the first packet -> RFC 4588 RTX retransmission.
    let mut fci = first_orig_seq.to_be_bytes().to_vec();
    fci.extend_from_slice(&[0, 0]);
    let nack = protect_rtcp(&peer_srtp, &rtcp_fb(1, 205, 3, srv_ssrc, &fci));
    assert_eq!(peer_sock.send_to(&nack, server).unwrap(), nack.len());

    let mut rtx_received = false;
    let deadline = now_ms() + 2000;
    while now_ms() < deadline && !rtx_received {
        if poll_read(&peer_sock, 10) {
            for mut rx in recv_all(&peer_sock) {
                if demux_packet(&rx) == PktKind::Rtp {
                    let rlen = peer_srtp.unprotect_rtp(&mut rx).unwrap();
                    assert!(rlen > 14);
                    let pt = rx[1] & 0x7F;
                    let pkt_ssrc = u32::from_be_bytes([rx[8], rx[9], rx[10], rx[11]]);
                    assert_eq!(pt, 105);
                    assert_eq!(pkt_ssrc, fid_rtx_ssrc);
                    let mut hdr_len = 12usize;
                    if rx[0] & 0x10 != 0 {
                        let ext_words = u16::from_be_bytes([rx[14], rx[15]]);
                        hdr_len += 4 + usize::from(ext_words) * 4;
                    }
                    assert!(rlen >= hdr_len + 2);
                    let osn = u16::from_be_bytes([rx[hdr_len], rx[hdr_len + 1]]);
                    assert_eq!(osn, first_orig_seq);
                    rtx_received = true;
                }
            }
        }
    }
    assert!(rtx_received);
    let deadline = now_ms() + 500;
    loop {
        st = stats();
        if st.retransmitted_packets_sent >= 1 || now_ms() >= deadline {
            break;
        }
        usleep(5000);
    }
    assert!(
        st.nack_count >= 1 && st.retransmitted_packets_sent == 1 && st.retransmitted_bytes_sent > 0
    );

    // Step 4: peer close_notify -> on_disconnected fires once, before local teardown.
    peer_dtls.send_close_notify().unwrap();
    flush_dtls(&mut peer_dtls, &peer_sock, server);

    let deadline = now_ms() + 2000;
    while now_ms() < deadline && cb.disconnected_count.load(Ordering::SeqCst) == 0 {
        usleep(5000);
    }
    assert_eq!(cb.disconnected_count.load(Ordering::SeqCst), 1);

    if !destroy_inside_callback {
        assert!(!stats().connected);
        let rtc = cb.rtc_handle.lock().unwrap().take().unwrap();
        rtc.destroy();
        assert_eq!(cb.disconnected_count.load(Ordering::SeqCst), 1);
    } else {
        // The callback destroyed the session; the deferred teardown must release the port.
        let deadline = now_ms() + 2000;
        while now_ms() < deadline && !cb.destroy_cb_done.load(Ordering::SeqCst) {
            usleep(2000);
        }
        assert!(cb.destroy_cb_done.load(Ordering::SeqCst));
        assert!(cb.rtc_handle.lock().unwrap().is_none());
        assert_eq!(cb.disconnected_count.load(Ordering::SeqCst), 1);

        let mut rebound = false;
        let deadline = now_ms() + 2000;
        while now_ms() < deadline {
            if UdpSocket::bind(("0.0.0.0", server_port)).is_ok() {
                rebound = true;
                break;
            }
            usleep(2000);
        }
        assert!(rebound);
    }
}

/// Scenario 1: teardown after peer close_notify, with PLI, NACK/RTX and the oversized-DTLS guard.
#[test]
fn session_close_notify_then_destroy() {
    run_session_scenario(false);
}

/// Scenario 2: the session is destroyed from inside on_disconnected on the I/O thread.
#[test]
fn session_destroy_inside_disconnect_callback() {
    run_session_scenario(true);
}

fn feed_peer_sctp(
    peer_dtls: &mut Dtls,
    peer_sctp: &mut Sctp,
    sock: &UdpSocket,
    server: SocketAddr,
    msgs: &mut Vec<Vec<u8>>,
) {
    if !poll_read(sock, 10) {
        return;
    }
    for rx in recv_all(sock) {
        if demux_packet(&rx) != PktKind::Dtls {
            continue;
        }
        let drc = peer_dtls.feed_packet(&rx, now_ms()).unwrap();
        flush_dtls(peer_dtls, sock, server);
        if drc == FeedResult::AppData {
            let mut sctp_buf = [0u8; 1600];
            loop {
                let rlen = peer_dtls.read_app_data(&mut sctp_buf).unwrap();
                if rlen == 0 {
                    break;
                }
                let mut pcb = PeerSctpCb {
                    dtls: peer_dtls,
                    sock,
                    server,
                    msgs,
                };
                peer_sctp
                    .feed_packet(&sctp_buf[..rlen], now_ms(), &mut pcb)
                    .unwrap();
            }
        }
    }
}

/// Scenario 3: live SCTP data channel both ways, then audio enabled and disabled by
/// renegotiation with SRTP Opus in between.
#[test]
fn audio_renegotiation_and_datachannel() {
    let cb = Arc::new(CbState::default());
    let server_port = new_session(&cb, false);
    let server = srv_v4(server_port);

    let (peer_sock, peer_port) = make_loopback_udp_sock();
    let mut peer_dtls = Dtls::create().unwrap();
    let peer_ufrag = "m3ufrag1";
    let peer_pwd = "m3password12345678901234";
    let peer_fp = peer_dtls.fingerprint().to_owned();

    let video_part = format!(
        "m=video 9 UDP/TLS/RTP/SAVPF 104\r\n\
         c=IN IP4 127.0.0.1\r\n\
         a=candidate:1 1 udp 2122260223 127.0.0.1 {peer_port} typ host generation 0\r\n\
         a=ice-ufrag:{peer_ufrag}\r\n\
         a=ice-pwd:{peer_pwd}\r\n\
         a=fingerprint:sha-256 {peer_fp}\r\n\
         a=setup:active\r\n\
         a=mid:0\r\n\
         a=recvonly\r\n\
         a=rtcp-mux\r\n\
         a=rtpmap:104 H264/90000\r\n\
         a=fmtp:104 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=640032\r\n\
         m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n\
         c=IN IP4 127.0.0.1\r\n\
         a=mid:1\r\n\
         a=sctp-port:5000\r\n\
         a=max-message-size:262144\r\n"
    );
    let offer_sdp = format!(
        "v=0\r\no=- 2001 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0 1\r\n{video_part}"
    );

    let host_ips = ["127.0.0.1"];
    let answer = with_rtc(&cb, |r| {
        r.handle_offer(offer_sdp.as_bytes(), &host_ips, 4096)
    })
    .unwrap();
    let answer = String::from_utf8(answer).unwrap();
    assert!(answer.contains("UDP/DTLS/SCTP webrtc-datachannel"));
    assert!(answer.contains("a=sctp-port:5000"));
    let stats = || with_rtc(&cb, |r| r.get_stats());
    assert!(!stats().audio_enabled);

    let srv_ufrag = parse_answer_field(&answer, "a=ice-ufrag:").unwrap();
    let srv_pwd = parse_answer_field(&answer, "a=ice-pwd:").unwrap();
    let srv_fp = parse_answer_field(&answer, "a=fingerprint:sha-256 ").unwrap();

    let tx_id = [9u8, 8, 7, 6, 5, 4, 3, 2, 1, 10, 11, 12];
    let peer_keys = establish_peer_ice_dtls(
        &stats,
        &cb,
        &mut peer_dtls,
        &peer_sock,
        server,
        &srv_ufrag,
        &srv_pwd,
        &srv_fp,
        peer_ufrag,
        0x2233_4455_6677_8899,
        &tx_id,
    );
    let peer_srtp = Srtp::create(&srtp_keys(&peer_keys)).unwrap();

    // Part A: SCTP-over-DTLS data channel handshake and one message each way.
    let scfg = SctpConfig {
        local_port: 5000,
        remote_port: 5000,
        is_client: true,
    };
    let mut peer_sctp = Sctp::create(&scfg, &mut |b: &mut [u8]| {
        polter_srtp::random_bytes(b).is_ok()
    })
    .unwrap();
    let mut peer_msgs: Vec<Vec<u8>> = Vec::new();
    {
        let mut pcb = PeerSctpCb {
            dtls: &mut peer_dtls,
            sock: &peer_sock,
            server,
            msgs: &mut peer_msgs,
        };
        peer_sctp.start(now_ms(), &mut pcb);
    }

    let ping_msg = br#"{"type":"ping"}"#;
    let pong_msg = br#"{"type":"pong"}"#;
    let (mut dcep_sent, mut ping_sent, mut pong_sent) = (false, false, false);
    let deadline = now_ms() + 5000;
    while now_ms() < deadline
        && !(cb.dc_msg_count.load(Ordering::SeqCst) >= 1 && !peer_msgs.is_empty())
    {
        feed_peer_sctp(
            &mut peer_dtls,
            &mut peer_sctp,
            &peer_sock,
            server,
            &mut peer_msgs,
        );
        let now = now_ms();
        let mut pcb = PeerSctpCb {
            dtls: &mut peer_dtls,
            sock: &peer_sock,
            server,
            msgs: &mut peer_msgs,
        };
        peer_sctp.tick(now, &mut pcb);

        if !dcep_sent && peer_sctp.is_established() {
            let mut dcep_open = [0u8; 12 + 5];
            dcep_open[0] = 0x03;
            dcep_open[9] = 5;
            dcep_open[12..].copy_from_slice(b"input");
            peer_sctp
                .send_message(0, 50, &dcep_open, now, &mut pcb)
                .unwrap();
            dcep_sent = true;
        }
        if !ping_sent && peer_sctp.is_dc_open() {
            peer_sctp.enqueue_text(ping_msg).unwrap();
            ping_sent = true;
        }
        if !pong_sent && cb.dc_open_count.load(Ordering::SeqCst) >= 1 {
            with_rtc(&cb, |r| r.send_datachannel(pong_msg)).unwrap();
            pong_sent = true;
        }
    }

    assert_eq!(cb.dc_open_count.load(Ordering::SeqCst), 1);
    assert_eq!(*cb.dc_label.lock().unwrap(), "input");
    assert_eq!(cb.dc_msg_count.load(Ordering::SeqCst), 1);
    assert_eq!(cb.dc_msgs.lock().unwrap()[0], ping_msg);
    assert_eq!(peer_msgs.len(), 1);
    assert_eq!(peer_msgs[0], pong_msg);

    // Part B: renegotiate to enable audio, then SRTP Opus packets.
    let audio_offer_sdp = format!(
        "v=0\r\no=- 2001 3 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0 1 2\r\n{video_part}\
         m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
         c=IN IP4 127.0.0.1\r\n\
         a=mid:2\r\n\
         a=recvonly\r\n\
         a=rtcp-mux\r\n\
         a=rtpmap:111 opus/48000/2\r\n\
         a=fmtp:111 minptime=10;useinbandfec=1;stereo=1\r\n"
    );
    let answer = with_rtc(&cb, |r| {
        r.renegotiate_offer(audio_offer_sdp.as_bytes(), &host_ips, 4096)
    })
    .unwrap();
    let answer = String::from_utf8(answer).unwrap();
    assert!(answer.contains("m=audio "));
    assert!(answer.contains("UDP/TLS/RTP/SAVPF 111"));
    assert!(answer.contains("a=rtpmap:111 opus/48000/2"));

    let st = stats();
    assert!(st.audio_enabled);
    assert!(st.audio_stereo);

    let opus_frame: [u8; 32] = [
        0xF8, 0xFF, 0xFE, 0x01, 0x02, 0x03, 0x04, 0x05, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70,
        0x80, 0x90, 0xA0, 0xB0, 0xC0, 0xD0, 0xE0, 0xF0, 0x0F, 0x1E, 0x2D, 0x3C, 0x4B, 0x5A, 0x69,
        0x78, 0x87,
    ];
    with_rtc(&cb, |r| r.send_audio_packet(&opus_frame, 960)).unwrap();
    with_rtc(&cb, |r| r.send_audio_packet(&opus_frame, 1920)).unwrap();

    let mut audio_pkts_received = 0;
    let deadline = now_ms() + 2000;
    while now_ms() < deadline && audio_pkts_received < 2 {
        if poll_read(&peer_sock, 10) {
            for mut rx in recv_all(&peer_sock) {
                if demux_packet(&rx) == PktKind::Rtp {
                    let rlen = peer_srtp.unprotect_rtp(&mut rx).unwrap();
                    assert_eq!(rlen, 12 + opus_frame.len());
                    let pt = rx[1] & 0x7F;
                    let ts = u32::from_be_bytes([rx[4], rx[5], rx[6], rx[7]]);
                    assert_eq!(pt, 111);
                    assert_eq!(ts, if audio_pkts_received == 0 { 960 } else { 1920 });
                    assert_eq!(&rx[12..rlen], &opus_frame);
                    audio_pkts_received += 1;
                }
            }
        }
    }
    assert_eq!(audio_pkts_received, 2);
    let deadline = now_ms() + 500;
    let mut st;
    loop {
        st = stats();
        if st.audio_packets_sent >= 2 || now_ms() >= deadline {
            break;
        }
        usleep(5000);
    }
    assert!(st.audio_packets_sent == 2 && st.audio_bytes_sent > 0);

    // Part C: renegotiate back without audio: audio is disabled and packets are dropped.
    with_rtc(&cb, |r| {
        r.renegotiate_offer(offer_sdp.as_bytes(), &host_ips, 4096)
    })
    .unwrap();
    let st = stats();
    assert!(!st.audio_enabled);
    assert!(!st.audio_stereo);

    assert_eq!(
        with_rtc(&cb, |r| r.send_audio_packet(&opus_frame, 2880)),
        Ok(())
    );
    usleep(30000);
    assert_eq!(stats().audio_packets_sent, 2);

    let rtc = cb.rtc_handle.lock().unwrap().take().unwrap();
    rtc.destroy();
}

/// Scenario 4: dual-stack IPv6 [::1] loopback session (ICE/STUN, DTLS, SRTP video).
#[test]
fn ipv6_loopback_session() {
    let cb = Arc::new(CbState::default());
    let server_port = new_session(&cb, false);

    let (peer_sock, peer_port) = make_loopback_udp6_sock();
    let mut peer_dtls = Dtls::create().unwrap();
    let peer_ufrag = "v6ufrag1";
    let peer_pwd = "v6password12345678901234";
    let offer_sdp = format!(
        "v=0\r\n\
         o=- 3001 2 IN IP6 ::1\r\n\
         s=-\r\n\
         t=0 0\r\n\
         a=group:BUNDLE 0\r\n\
         m=video 9 UDP/TLS/RTP/SAVPF 104\r\n\
         c=IN IP6 ::1\r\n\
         a=candidate:1 1 udp 2122260223 ::1 {peer_port} typ host generation 0\r\n\
         a=ice-ufrag:{peer_ufrag}\r\n\
         a=ice-pwd:{peer_pwd}\r\n\
         a=fingerprint:sha-256 {}\r\n\
         a=setup:active\r\n\
         a=mid:0\r\n\
         a=recvonly\r\n\
         a=rtcp-mux\r\n\
         a=rtpmap:104 H264/90000\r\n\
         a=fmtp:104 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=640032\r\n",
        peer_dtls.fingerprint()
    );

    let answer = with_rtc(&cb, |r| {
        r.handle_offer(offer_sdp.as_bytes(), &["::1"], 4096)
    })
    .unwrap();
    let answer = String::from_utf8(answer).unwrap();
    assert!(answer.contains("c=IN IP6 ::1\r\n"));
    assert!(answer.contains(" ::1 "));

    let srv_ufrag = parse_answer_field(&answer, "a=ice-ufrag:").unwrap();
    let srv_pwd = parse_answer_field(&answer, "a=ice-pwd:").unwrap();
    let srv_fp = parse_answer_field(&answer, "a=fingerprint:sha-256 ").unwrap();

    let server = SocketAddr::from((Ipv6Addr::LOCALHOST, server_port));
    peer_dtls.start(false, &srv_fp).unwrap();

    let tx_id = [
        0xA1u8, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xAB, 0xAC,
    ];
    let mut stun_req = [0u8; 256];
    let slen = stun_build_binding_request(
        &srv_ufrag,
        peer_ufrag,
        &srv_pwd,
        0x3344_5566_7788_99AA,
        &tx_id,
        &mut stun_req,
    )
    .unwrap();
    assert!(slen > 20);
    assert_eq!(peer_sock.send_to(&stun_req[..slen], server).unwrap(), slen);

    let stats = || with_rtc(&cb, |r| r.get_stats());
    let mut peer_keys = None;
    let mut saw_ipv6_stun_resp = false;
    let mut dtls_kicked = false;
    let deadline = now_ms() + 5000;
    while now_ms() < deadline
        && !(saw_ipv6_stun_resp
            && peer_keys.is_some()
            && cb.connected_count.load(Ordering::SeqCst) == 1)
    {
        if stats().ice_connected && !dtls_kicked {
            peer_dtls.tick(now_ms()).unwrap();
            flush_dtls(&mut peer_dtls, &peer_sock, server);
            dtls_kicked = true;
        }
        if poll_read(&peer_sock, 10) {
            for rx in recv_all(&peer_sock) {
                let k = demux_packet(&rx);
                if k == PktKind::Stun
                    && rx.len() >= 44
                    && rx[0] == 0x01
                    && rx[1] == 0x01
                    && rx[8..20] == tx_id
                {
                    // IPv6 XOR-MAPPED-ADDRESS (family 0x02) for [::1]:peer_port.
                    assert!(rx[20] == 0x00 && rx[21] == 0x20);
                    assert!(rx[22] == 0x00 && rx[23] == 20);
                    assert!(rx[24] == 0x00 && rx[25] == 0x02);
                    let xport = u16::from_be_bytes([rx[26], rx[27]]);
                    assert_eq!(xport ^ 0x2112, peer_port);
                    let mut mask = [0u8; 16];
                    mask[..4].copy_from_slice(&[0x21, 0x12, 0xA4, 0x42]);
                    mask[4..].copy_from_slice(&tx_id);
                    let dec: Vec<u8> = (0..16).map(|i| rx[28 + i] ^ mask[i]).collect();
                    assert_eq!(dec, Ipv6Addr::LOCALHOST.octets());
                    saw_ipv6_stun_resp = true;
                } else if k == PktKind::Dtls && peer_keys.is_none() {
                    let r = peer_dtls.feed_packet(&rx, now_ms()).unwrap();
                    flush_dtls(&mut peer_dtls, &peer_sock, server);
                    if let FeedResult::Connected(keys) = r {
                        peer_keys = Some(keys);
                    }
                }
            }
        }
        if dtls_kicked && peer_keys.is_none() {
            peer_dtls.tick(now_ms()).unwrap();
            flush_dtls(&mut peer_dtls, &peer_sock, server);
        }
    }

    assert!(saw_ipv6_stun_resp);
    let peer_keys = peer_keys.expect("peer DTLS handshake did not complete");
    assert_eq!(cb.connected_count.load(Ordering::SeqCst), 1);

    // An H.264 IDR frame over IPv6, unprotected by the peer.
    let peer_srtp = Srtp::create(&srtp_keys(&peer_keys)).unwrap();
    let avcc = idr_avcc(0xCD);
    assert_eq!(
        with_rtc(&cb, |r| r
            .send_video_frame(&avcc, true, 90000, true, &SPS, &PPS)),
        Ok(2)
    );

    let mut rtp_received = 0;
    let deadline = now_ms() + 2000;
    while now_ms() < deadline && rtp_received < 2 {
        if poll_read(&peer_sock, 10) {
            for mut rx in recv_all(&peer_sock) {
                if demux_packet(&rx) == PktKind::Rtp {
                    let rlen = peer_srtp.unprotect_rtp(&mut rx).unwrap();
                    assert!(rlen > 12);
                    rtp_received += 1;
                }
            }
        }
    }
    assert_eq!(rtp_received, 2);

    let rtc = cb.rtc_handle.lock().unwrap().take().unwrap();
    rtc.destroy();
}

/// Scenario 5: Tailscale-only mode neither checks nor accepts non-Tailscale candidates and packets.
#[test]
fn tailscale_only_rejects_non_tailscale_peers() {
    let cb = Arc::new(CbState::default());
    let cfg = SessionConfig {
        callbacks: Box::new(Recorder(Arc::clone(&cb))),
        tailscale_only: true,
        ..SessionConfig::default()
    };
    let rtc = Session::create(cfg).unwrap();
    let server_port = rtc.local_port();
    assert!(server_port > 0);

    let (peer4_sock, peer4_port) = make_loopback_udp_sock();
    let (peer6_sock, peer6_port) = make_loopback_udp6_sock();
    let peer_dtls = Dtls::create().unwrap();

    let peer_ufrag = "lanufrag";
    let peer_pwd = "lanpassword1234567890123";
    let offer_sdp = format!(
        "v=0\r\n\
         o=- 4001 2 IN IP4 127.0.0.1\r\n\
         s=-\r\n\
         t=0 0\r\n\
         a=group:BUNDLE 0\r\n\
         m=video 9 UDP/TLS/RTP/SAVPF 104\r\n\
         c=IN IP4 127.0.0.1\r\n\
         a=candidate:1 1 udp 2122260223 127.0.0.1 {peer4_port} typ host generation 0\r\n\
         a=candidate:2 1 udp 2122259967 ::1 {peer6_port} typ host generation 0\r\n\
         a=candidate:3 1 udp 2122259711 192.168.1.50 55555 typ host generation 0\r\n\
         a=candidate:4 1 udp 2122259455 fd00::1 55556 typ host generation 0\r\n\
         a=ice-ufrag:{peer_ufrag}\r\n\
         a=ice-pwd:{peer_pwd}\r\n\
         a=fingerprint:sha-256 {}\r\n\
         a=setup:active\r\n\
         a=mid:0\r\n\
         a=recvonly\r\n\
         a=rtcp-mux\r\n\
         a=rtpmap:104 H264/90000\r\n\
         a=fmtp:104 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=640032\r\n",
        peer_dtls.fingerprint()
    );

    let answer = rtc
        .handle_offer(
            offer_sdp.as_bytes(),
            &["100.64.0.1", "fd7a:115c:a1e0::1"],
            4096,
        )
        .unwrap();
    let answer = String::from_utf8(answer).unwrap();
    let srv_ufrag = parse_answer_field(&answer, "a=ice-ufrag:").unwrap();
    let srv_pwd = parse_answer_field(&answer, "a=ice-pwd:").unwrap();

    // 120 ms (> 2 x the 50 ms check interval): no outbound check may reach 127.0.0.1 or ::1.
    usleep(120_000);
    let mut rx = [0u8; 2048];
    assert!(peer4_sock.recv_from(&mut rx).is_err());
    assert!(peer6_sock.recv_from(&mut rx).is_err());

    // Authenticated Binding Requests from 127.0.0.1 and ::1 must be dropped.
    let tx4 = [1u8, 3, 5, 7, 9, 11, 13, 15, 17, 19, 21, 23];
    let tx6 = [2u8, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24];
    let mut req4 = [0u8; 256];
    let mut req6 = [0u8; 256];
    let len4 =
        stun_build_binding_request(&srv_ufrag, peer_ufrag, &srv_pwd, 1, &tx4, &mut req4).unwrap();
    let len6 =
        stun_build_binding_request(&srv_ufrag, peer_ufrag, &srv_pwd, 2, &tx6, &mut req6).unwrap();
    assert!(len4 > 20 && len6 > 20);

    let srv4 = srv_v4(server_port);
    assert_eq!(peer4_sock.send_to(&req4[..len4], srv4).unwrap(), len4);
    let srv6 = SocketAddr::from((Ipv6Addr::LOCALHOST, server_port));
    assert_eq!(peer6_sock.send_to(&req6[..len6], srv6).unwrap(), len6);

    usleep(120_000);
    assert!(peer4_sock.recv_from(&mut rx).is_err());
    assert!(peer6_sock.recv_from(&mut rx).is_err());

    let st = rtc.get_stats();
    assert!(!st.ice_connected);
    assert!(!st.dtls_connected);
    assert!(!st.connected);
    assert_eq!(cb.connected_count.load(Ordering::SeqCst), 0);

    rtc.destroy();
}

/// Sends beyond the peer's `a=max-message-size` fail with a size error, not "not connected".
#[test]
fn peer_max_message_size_enforcement() {
    let rtc = Session::create(SessionConfig::default()).unwrap();

    let offer_small_mms = "v=0\r\n\
        o=- 999 2 IN IP4 127.0.0.1\r\n\
        s=-\r\n\
        t=0 0\r\n\
        a=group:BUNDLE 0 1\r\n\
        m=video 9 UDP/TLS/RTP/SAVPF 104\r\n\
        c=IN IP4 0.0.0.0\r\n\
        a=ice-ufrag:mmsufrag\r\n\
        a=ice-pwd:mmspassword1234567890123\r\n\
        a=fingerprint:sha-256 11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00\r\n\
        a=setup:actpass\r\n\
        a=mid:0\r\n\
        a=recvonly\r\n\
        a=rtcp-mux\r\n\
        a=rtpmap:104 H264/90000\r\n\
        a=fmtp:104 packetization-mode=1;profile-level-id=640032\r\n\
        m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n\
        c=IN IP4 0.0.0.0\r\n\
        a=mid:1\r\n\
        a=sctp-port:5000\r\n\
        a=max-message-size:1024\r\n";

    rtc.handle_offer(offer_small_mms.as_bytes(), &["127.0.0.1"], 4096)
        .unwrap();

    let buf = [b'A'; 2048];
    let r = rtc.send_datachannel(&buf[..1025]);
    assert_eq!(r, Err(RtcError::MessageTooLarge));
    assert_eq!(r.unwrap_err().code(), -1);
    let r = rtc.send_datachannel(&buf[..1024]);
    assert_eq!(r, Err(RtcError::NotConnected));
    assert_eq!(r.unwrap_err().code(), -2);

    rtc.destroy();
}

/// Argument and state errors report their fixed numeric codes.
#[test]
fn api_error_codes() {
    let rtc = Session::create(SessionConfig::default()).unwrap();
    assert_eq!(
        rtc.handle_offer(b"v=0\r\n", &[], 4096).unwrap_err().code(),
        -1
    );
    assert_eq!(
        rtc.handle_offer(b"v=0\r\n", &["127.0.0.1"], 255)
            .unwrap_err()
            .code(),
        -1
    );
    assert_eq!(
        rtc.handle_offer(b"v=0\r\n", &["127.0.0.1"], 4096)
            .unwrap_err()
            .code(),
        -3
    );
    assert_eq!(
        rtc.renegotiate_offer(b"v=0\r\n", &["127.0.0.1"], 4096)
            .unwrap_err()
            .code(),
        -2
    );
    // No data channel negotiated.
    assert_eq!(rtc.send_datachannel(b"x").unwrap_err().code(), -1);
    // Not connected: frames and audio are accepted and dropped.
    assert_eq!(
        rtc.send_video_frame(&idr_avcc(1), true, 0, true, &SPS, &PPS),
        Ok(0)
    );
    assert_eq!(rtc.send_audio_packet(&[1, 2, 3], 0), Ok(()));
    assert_eq!(rtc.send_audio_packet(&[], 0).unwrap_err().code(), -1);
    assert_eq!(
        rtc.send_audio_packet(&[0u8; 1369], 0).unwrap_err().code(),
        -1
    );
    assert_eq!(
        rtc.send_video_frame(&[], true, 0, true, &SPS, &PPS)
            .unwrap_err()
            .code(),
        -1
    );
    let st = rtc.get_stats();
    assert!(!st.connected && st.packets_sent == 0);
}

/// The Tailscale address filter accepts exactly the CGNAT range, its IPv4-mapped form and
/// the Tailscale ULA prefix.
#[test]
fn tailscale_address_filter() {
    let yes = [
        "100.64.0.1:1",
        "100.127.255.255:1",
        "[::ffff:100.64.0.1]:1",
        "[fd7a:115c:a1e0::1]:1",
        "[fd7a:115c:a1e0:ffff::1]:1",
    ];
    let no = [
        "100.63.255.255:1",
        "100.128.0.0:1",
        "127.0.0.1:1",
        "[::1]:1",
        "[::ffff:127.0.0.1]:1",
        "[fd7a:115c:a1e1::1]:1",
        "[fd00::1]:1",
    ];
    for a in yes {
        assert!(polter_rtc::is_tailscale_addr(&a.parse().unwrap()), "{a}");
    }
    for a in no {
        assert!(!polter_rtc::is_tailscale_addr(&a.parse().unwrap()), "{a}");
    }
}
