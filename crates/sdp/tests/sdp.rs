//! Offer parsing and answer generation: field-level checks, adversarial offers and
//! full answers compared byte for byte with the files in `golden/`.

use polter_sdp::*;

const SAMPLE_OFFER: &str = "v=0\r\n\
o=- 123456789 2 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
a=group:BUNDLE 0 1\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 96 102 104\r\n\
c=IN IP4 0.0.0.0\r\n\
a=rtcp:9 IN IP4 0.0.0.0\r\n\
a=candidate:1 1 udp 2122260223 127.0.0.1 54321 typ host generation 0\r\n\
a=candidate:2 1 tcp 1518280447 127.0.0.1 9 typ host tcptype active\r\n\
a=ice-ufrag:remufrag\r\n\
a=ice-pwd:remotepassword1234567890\r\n\
a=fingerprint:sha-256 11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00\r\n\
a=setup:actpass\r\n\
a=mid:0\r\n\
a=recvonly\r\n\
a=rtcp-mux\r\n\
a=extmap:5 http://www.webrtc.org/experiments/rtp-hdrext/playout-delay\r\n\
a=rtpmap:96 VP8/90000\r\n\
a=rtpmap:102 H264/90000\r\n\
a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\n\
a=rtpmap:104 H264/90000\r\n\
a=fmtp:104 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=640032\r\n\
m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n\
c=IN IP4 0.0.0.0\r\n\
a=mid:1\r\n\
a=sctp-port:5000\r\n";

const HEVC_OFFER: &str = "v=0\r\n\
o=- 999 2 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
a=group:BUNDLE 0\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 102 103 108 109\r\n\
c=IN IP4 0.0.0.0\r\n\
a=ice-ufrag:hevcuf\r\n\
a=ice-pwd:hevcpassword123456789012\r\n\
a=fingerprint:sha-256 AA:BB:CC\r\n\
a=setup:actpass\r\n\
a=mid:0\r\n\
a=recvonly\r\n\
a=rtcp-mux\r\n\
a=extmap:3 http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01\r\n\
a=extmap:5 http://www.webrtc.org/experiments/rtp-hdrext/playout-delay\r\n\
a=rtpmap:102 H264/90000\r\n\
a=rtcp-fb:102 nack\r\n\
a=rtcp-fb:102 nack pli\r\n\
a=rtcp-fb:102 transport-cc\r\n\
a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=640032\r\n\
a=rtpmap:103 rtx/90000\r\n\
a=fmtp:103 apt=102\r\n\
a=rtpmap:108 H265/90000\r\n\
a=rtcp-fb:108 nack\r\n\
a=rtcp-fb:108 nack pli\r\n\
a=rtcp-fb:108 transport-cc\r\n\
a=fmtp:108 level-id=153;profile-id=1;tier-flag=0;tx-mode=SRST\r\n\
a=rtpmap:109 rtx/90000\r\n\
a=fmtp:109 apt=108\r\n";

const MULTI_HEVC_OFFER: &str = "v=0\r\n\
o=- 4 2 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
a=group:BUNDLE 0\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 108 110 111 112\r\n\
c=IN IP4 0.0.0.0\r\n\
a=mid:0\r\n\
a=ice-ufrag:hevcuf2\r\n\
a=ice-pwd:hevcpassword123456789012\r\n\
a=fingerprint:sha-256 01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF\r\n\
a=setup:actpass\r\n\
a=recvonly\r\n\
a=rtcp-mux\r\n\
a=rtpmap:108 H265/90000\r\n\
a=fmtp:108 level-id=93;profile-id=1;tier-flag=0;tx-mode=SRST\r\n\
a=rtpmap:110 H265/90000\r\n\
a=fmtp:110 level-id=153;profile-id=1;tier-flag=0;tx-mode=SRST\r\n\
a=rtpmap:111 H265/90000\r\n\
a=fmtp:111 level-id=99999999999999999999;max-recv-level-id=186abc;profile-id=1;tier-flag=0;tx-mode=SRST\r\n\
a=rtpmap:112 H265/90000\r\n\
a=fmtp:112 level-id=180;profile-id=2;tier-flag=0;tx-mode=SRST\r\n";

const WILDCARD_DONL_OFFER: &str = "v=0\r\n\
o=- 888 2 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
a=group:BUNDLE 0\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 108 109\r\n\
c=IN IP4 0.0.0.0\r\n\
a=ice-ufrag:wild\r\n\
a=ice-pwd:wildpassword123456789012\r\n\
a=fingerprint:sha-256 AA:BB:CC\r\n\
a=setup:actpass\r\n\
a=mid:0\r\n\
a=recvonly\r\n\
a=rtcp-mux\r\n\
a=rtcp-fb:* nack\r\n\
a=rtcp-fb:* nack pli\r\n\
a=rtcp-fb:* transport-cc\r\n\
a=rtpmap:108 H265/90000\r\n\
a=fmtp:108 level-id=153;profile-id=1;sprop-max-don-diff=32767;tx-mode=SRST\r\n\
a=rtpmap:109 rtx/90000\r\n\
a=fmtp:109 apt=108\r\n";

const BUNDLE_OFFER: &str = "v=0\r\n\
o=- 777 3 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
a=group:BUNDLE 0 1 2\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 104\r\n\
c=IN IP4 0.0.0.0\r\n\
a=ice-ufrag:m3uf\r\n\
a=ice-pwd:m3password12345678901234\r\n\
a=fingerprint:sha-256 AA:BB:CC\r\n\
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
a=max-message-size:262144\r\n\
m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
c=IN IP4 0.0.0.0\r\n\
a=mid:2\r\n\
a=recvonly\r\n\
a=rtcp-mux\r\n\
a=rtpmap:111 opus/48000/2\r\n\
a=fmtp:111 minptime=10;useinbandfec=1;stereo=1\r\n";

const INACTIVE_AUDIO_OFFER: &str = "v=0\r\n\
o=- 778 2 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
a=group:BUNDLE 0 1\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 104\r\n\
c=IN IP4 0.0.0.0\r\n\
a=ice-ufrag:inactuf\r\n\
a=ice-pwd:inactpassword123456789012\r\n\
a=fingerprint:sha-256 AA:BB:CC\r\n\
a=setup:actpass\r\n\
a=mid:0\r\n\
a=recvonly\r\n\
a=rtcp-mux\r\n\
a=rtpmap:104 H264/90000\r\n\
a=fmtp:104 packetization-mode=1;profile-level-id=640032\r\n\
m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
c=IN IP4 0.0.0.0\r\n\
a=mid:1\r\n\
a=inactive\r\n\
a=rtcp-mux\r\n\
a=rtpmap:111 opus/48000/2\r\n";

const BUNDLE_ONLY_OFFER: &str = "v=0\r\n\
o=- 779 2 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
a=group:BUNDLE 0 1 2\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 104\r\n\
c=IN IP4 0.0.0.0\r\n\
a=ice-ufrag:bofuf\r\n\
a=ice-pwd:bofpassword1234567890123\r\n\
a=fingerprint:sha-256 AA:BB:CC\r\n\
a=setup:actpass\r\n\
a=mid:0\r\n\
a=recvonly\r\n\
a=rtcp-mux\r\n\
a=rtpmap:104 H264/90000\r\n\
a=fmtp:104 packetization-mode=1;profile-level-id=640032\r\n\
m=audio 0 UDP/TLS/RTP/SAVPF 111\r\n\
c=IN IP4 0.0.0.0\r\n\
a=mid:1\r\n\
a=bundle-only\r\n\
a=recvonly\r\n\
a=rtcp-mux\r\n\
a=rtpmap:111 opus/48000/2\r\n\
m=application 0 UDP/DTLS/SCTP webrtc-datachannel\r\n\
c=IN IP4 0.0.0.0\r\n\
a=mid:2\r\n\
a=bundle-only\r\n\
a=sctp-port:5000\r\n";

const REPLACED_AUDIO_OFFER: &str = "v=0\r\n\
o=- 780 4 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
a=group:BUNDLE 0 2\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 104\r\n\
c=IN IP4 0.0.0.0\r\n\
a=ice-ufrag:repuf\r\n\
a=ice-pwd:reppassword1234567890123\r\n\
a=fingerprint:sha-256 AA:BB:CC\r\n\
a=setup:actpass\r\n\
a=mid:0\r\n\
a=recvonly\r\n\
a=rtcp-mux\r\n\
a=rtpmap:104 H264/90000\r\n\
a=fmtp:104 packetization-mode=1;profile-level-id=640032\r\n\
m=audio 0 UDP/TLS/RTP/SAVPF 111\r\n\
c=IN IP4 0.0.0.0\r\n\
a=mid:1\r\n\
a=inactive\r\n\
m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
c=IN IP4 0.0.0.0\r\n\
a=mid:2\r\n\
a=recvonly\r\n\
a=rtcp-mux\r\n\
a=rtpmap:111 opus/48000/2\r\n";

const MMS_OFFER_HEAD: &str = "v=0\r\n\
o=- 781 2 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
a=group:BUNDLE 0 1\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 104\r\n\
c=IN IP4 0.0.0.0\r\n\
a=ice-ufrag:mmsuf\r\n\
a=ice-pwd:mmspassword1234567890123\r\n\
a=fingerprint:sha-256 AA:BB:CC\r\n\
a=setup:actpass\r\n\
a=mid:0\r\n\
a=recvonly\r\n\
a=rtpmap:104 H264/90000\r\n\
a=fmtp:104 packetization-mode=1;profile-level-id=640032\r\n\
m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n\
c=IN IP4 0.0.0.0\r\n\
a=mid:1\r\n\
a=sctp-port:5000\r\n";

const BUNDLE_ORDER_OFFER: &str = "v=0\r\n\
o=- 783 2 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
a=group:BUNDLE v a\r\n\
m=audio 0 UDP/TLS/RTP/SAVPF 111\r\n\
c=IN IP4 0.0.0.0\r\n\
a=mid:a\r\n\
a=bundle-only\r\n\
a=recvonly\r\n\
a=rtcp-mux\r\n\
a=rtpmap:111 opus/48000/2\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 104\r\n\
c=IN IP4 0.0.0.0\r\n\
a=ice-ufrag:orduf\r\n\
a=ice-pwd:ordpassword1234567890123\r\n\
a=fingerprint:sha-256 AA:BB:CC\r\n\
a=setup:actpass\r\n\
a=mid:v\r\n\
a=recvonly\r\n\
a=rtcp-mux\r\n\
a=rtpmap:104 H264/90000\r\n\
a=fmtp:104 packetization-mode=1;profile-level-id=640032\r\n";

const HOST_IPS: &[&str] = &["127.0.0.1"];
const LOCAL_FP: &str =
    "AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99";

/// Answer parameters shared by the tests.
fn base_params(offer: &SdpOffer) -> SdpAnswerParams<'_> {
    SdpAnswerParams {
        offer,
        near_user: "locufrag",
        near_secret: "localpassword123456789012",
        near_cert_digest: LOCAL_FP,
        near_is_dtls_server: true,
        video_source_id: 0x1234_5678,
        repair_source_id: 0,
        audio_source_id: 0,
        with_audio: false,
        accept_data_channel: false,
        answer_version: 0,
        near_port: 40123,
        host_addresses: HOST_IPS,
        with_fec: false,
    }
}

fn parse(s: &str) -> SdpOffer {
    match parse_offer(s.as_bytes()) {
        Ok(o) => o,
        Err(e) => panic!("parse failed: {e:?}"),
    }
}

fn parse_ex(s: &str, pref: &str) -> SdpOffer {
    match parse_offer_preferring(s.as_bytes(), Some(pref)) {
        Ok(o) => o,
        Err(e) => panic!("parse failed: {e:?}"),
    }
}

fn answer(ap: &SdpAnswerParams<'_>) -> String {
    match write_answer(ap, 4096) {
        Ok(a) => String::from_utf8(a).unwrap_or_default(),
        Err(e) => panic!("answer failed: {e:?}"),
    }
}

fn fails(s: &str) -> bool {
    parse_offer(s.as_bytes()).is_err()
}

#[test]
fn sample_offer_parse_and_answer() {
    let offer = parse(SAMPLE_OFFER);
    assert!(offer.offers_video);
    assert_eq!(offer.far_user, b"remufrag");
    assert_eq!(offer.far_secret, b"remotepassword1234567890");
    assert_eq!(offer.far_setup, SetupRole::Actpass);
    assert_eq!(offer.video_media_id, b"0");
    assert!(offer.muxed_rtcp);
    assert_eq!(offer.playout_ext, 5);
    // H.264 High 640032 (PT 104) is preferred over Constrained Baseline 42e01f (PT 102).
    assert_eq!(offer.h264_payload_type, 104);
    assert_eq!(offer.h264_profile_level, b"640032");
    assert_eq!(offer.h264_packet_mode, 1);
    assert_eq!(offer.msections.len(), 2);
    assert_eq!(offer.candidates.len(), 1);
    assert_eq!(offer.candidates[0].ip, b"127.0.0.1");
    assert_eq!(offer.candidates[0].port, 54321);

    let a = answer(&base_params(&offer));
    assert!(a.contains("a=group:BUNDLE 0\r\n"));
    assert!(a.contains("m=video 40123 UDP/TLS/RTP/SAVPF 104\r\n"));
    assert!(a.contains("a=setup:passive\r\n"));
    assert!(a.contains("a=sendonly\r\n"));
    assert!(a.contains("a=rtcp-mux\r\n"));
    assert!(a.contains("a=rtpmap:104 H264/90000\r\n"));
    assert!(a.contains("a=extmap:5 http://www.webrtc.org/experiments/rtp-hdrext/playout-delay\r\n"));
    assert!(a.contains("a=candidate:1 1 udp "));
    assert!(a.contains(" 127.0.0.1 40123 typ host"));
    assert!(a.contains("m=application 0 UDP/DTLS/SCTP webrtc-datachannel\r\n"));
    assert_eq!(a.as_bytes(), include_bytes!("golden/sample.sdp"));
}

#[test]
fn adversarial_empty_input() {
    assert_eq!(parse_offer(b""), Err(SdpError::InvalidOffer));
    assert_eq!(SdpError::InvalidOffer.code(), -2);
}

#[test]
fn adversarial_missing_video_creds_fingerprint() {
    assert!(fails(
        "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
         a=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\n"
    ));
    assert!(fails(
        "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
         a=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\na=rtpmap:96 H264/90000\r\n\
         a=fmtp:96 packetization-mode=1\r\n"
    ));
    assert!(fails(
        "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
         a=ice-ufrag:u\r\na=fingerprint:sha-256 AA\r\na=rtpmap:96 H264/90000\r\n\
         a=fmtp:96 packetization-mode=1\r\n"
    ));
    assert!(fails(
        "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
         a=ice-ufrag:u\r\na=ice-pwd:p\r\na=rtpmap:96 H264/90000\r\n\
         a=fmtp:96 packetization-mode=1\r\n"
    ));
}

#[test]
fn adversarial_pt_over_127_and_inexact_clock() {
    assert!(fails(
        "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 128\r\n\
         a=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\n\
         a=rtpmap:128 H264/90000\r\n\
         a=fmtp:128 packetization-mode=1\r\n\
         a=rtpmap:102 H264/900000\r\n\
         a=fmtp:102 packetization-mode=1\r\n"
    ));
}

#[test]
fn adversarial_malformed_mline_and_extmap_range() {
    let offer = parse(
        "v=0\r\n\
         m=broken\r\n\
         m=video 9 UDP/TLS/RTP/SAVPF 102\r\n\
         a=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\n\
         a=extmap:0 http://www.webrtc.org/experiments/rtp-hdrext/playout-delay\r\n\
         a=extmap:15 http://www.webrtc.org/experiments/rtp-hdrext/playout-delay\r\n\
         a=rtpmap:102 H264/90000\r\n\
         a=fmtp:102 packetization-mode=1;profile-level-id=42e01f\r\n",
    );
    assert_eq!(offer.msections.len(), 1);
    assert_eq!(offer.playout_ext, 0);
}

#[test]
fn adversarial_direction_qualified_extmap() {
    let offer = parse(
        "v=0\r\n\
         m=video 9 UDP/TLS/RTP/SAVPF 102\r\n\
         a=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\n\
         a=extmap:7/sendonly http://www.webrtc.org/experiments/rtp-hdrext/playout-delay\r\n\
         a=rtpmap:102 H264/90000\r\n\
         a=fmtp:102 packetization-mode=1;profile-level-id=42e01f\r\n",
    );
    assert_eq!(offer.playout_ext, 7);
}

#[test]
fn adversarial_fmtp_before_rtpmap() {
    let offer = parse(
        "v=0\r\n\
         m=video 9 UDP/TLS/RTP/SAVPF 104 102\r\n\
         a=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\n\
         a=fmtp:104 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=640032\r\n\
         a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=0;profile-level-id=640034\r\n\
         a=rtpmap:104 H264/90000\r\n\
         a=rtpmap:102 H264/90000\r\n",
    );
    assert_eq!(offer.h264_payload_type, 104);
    assert_eq!(offer.h264_packet_mode, 1);
    assert_eq!(offer.h264_profile_level, b"640032");
}

#[test]
fn adversarial_mode0_only_h264_rejected() {
    assert!(fails(
        "v=0\r\n\
         m=video 9 UDP/TLS/RTP/SAVPF 102\r\n\
         a=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\n\
         a=rtpmap:102 H264/90000\r\n\
         a=fmtp:102 packetization-mode=0;profile-level-id=42e01f\r\n"
    ));
    assert!(fails(
        "v=0\r\n\
         m=video 9 UDP/TLS/RTP/SAVPF 102\r\n\
         a=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\n\
         a=rtpmap:102 H264/90000\r\n"
    ));
}

#[test]
fn adversarial_truncated_answer_buffer() {
    // A minimal offer that parses (packetization-mode=1), so only the capacity can fail.
    let offer = parse(
        "v=0\r\n\
         m=video 9 UDP/TLS/RTP/SAVPF 102\r\n\
         a=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\n\
         a=rtpmap:102 H264/90000\r\n\
         a=fmtp:102 packetization-mode=1\r\n",
    );
    let ap = base_params(&offer);
    assert_eq!(write_answer(&ap, 100), Err(SdpError::InvalidArgument));
    assert_eq!(write_answer(&ap, 300), Err(SdpError::BufferTooSmall));
    assert_eq!(SdpError::BufferTooSmall.code(), -1);
    // The answer must fit with one byte to spare.
    let full = write_answer(&ap, 4096).unwrap_or_default();
    assert!(write_answer(&ap, full.len()).is_err());
    assert_eq!(write_answer(&ap, full.len() + 1).as_ref(), Ok(&full));
}

fn long_cred_offer(ufrag: &str, pwd: &str) -> String {
    format!(
        "v=0\r\n\
         m=video 9 UDP/TLS/RTP/SAVPF 102\r\n\
         a=ice-ufrag:{ufrag}\r\n\
         a=ice-pwd:{pwd}\r\n\
         a=fingerprint:sha-256 AA\r\n\
         a=rtpmap:102 H264/90000\r\n\
         a=fmtp:102 packetization-mode=1;profile-level-id=42e01f\r\n"
    )
}

#[test]
fn adversarial_256_char_ice_credentials() {
    let u256 = "u".repeat(256);
    let p256 = "p".repeat(256);
    let u257 = "U".repeat(257);
    let p257 = "P".repeat(257);
    let offer = parse(&long_cred_offer(&u256, &p256));
    assert_eq!(offer.far_user, u256.as_bytes());
    assert_eq!(offer.far_secret, p256.as_bytes());
    assert!(fails(&long_cred_offer(&u257, &p256)));
    assert!(fails(&long_cred_offer(&u256, &p257)));
}

#[test]
fn hevc_rtx_twcc_feedback() {
    let offer = parse_ex(HEVC_OFFER, "H265");
    assert_eq!(offer.chosen_codec, CodecChoice::H265);
    assert_eq!(offer.video_payload_type, 108);
    assert_eq!(offer.repair_payload_type, 109);
    assert_eq!(offer.transport_cc_ext, 3);
    assert_eq!(offer.playout_ext, 5);
    assert!(offer.feedback_nack && offer.feedback_nack_pli && offer.feedback_transport_cc);

    let mut ap = base_params(&offer);
    ap.video_source_id = 0x1111_2222;
    ap.repair_source_id = 0x3333_4444;
    let a = answer(&ap);
    assert!(a.contains("m=video 40123 UDP/TLS/RTP/SAVPF 108 109\r\n"));
    assert!(a.contains("a=rtpmap:108 H265/90000\r\n"));
    assert!(a.contains("a=rtpmap:109 rtx/90000\r\n"));
    assert!(a.contains("a=fmtp:109 apt=108\r\n"));
    assert!(a.contains("a=rtcp-fb:108 nack\r\n"));
    assert!(a.contains("a=rtcp-fb:108 transport-cc\r\n"));
    assert!(a.contains("a=ssrc-group:FID 286335522 858997828\r\n"));
    assert!(a.contains(
        "a=extmap:3 http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01\r\n"
    ));
    assert_eq!(a.as_bytes(), include_bytes!("golden/hevc_rtx.sdp"));

    // Without RTX, generic NACK is not advertised.
    ap.repair_source_id = 0;
    let a = answer(&ap);
    assert!(!a.contains("a=rtcp-fb:108 nack\r\n"));
    assert!(a.contains("a=rtcp-fb:108 nack pli\r\n"));
    assert_eq!(a.as_bytes(), include_bytes!("golden/hevc_no_rtx.sdp"));
}

#[test]
fn h265_preference_falls_back_to_h264() {
    let offer = parse_ex(SAMPLE_OFFER, "H265");
    assert_eq!(offer.chosen_codec, CodecChoice::H264);
    assert_eq!(offer.video_payload_type, 104);
}

#[test]
fn multiple_hevc_prefers_highest_level() {
    let offer = parse_ex(MULTI_HEVC_OFFER, "H265");
    assert_eq!(offer.chosen_codec, CodecChoice::H265);
    assert_eq!(offer.video_payload_type, 110);
}

/// An offer shaped by a viewer asking for a colour format: only HEVC of one profile, H.264
/// after it as the fallback.
fn single_profile_offer(profile: u8) -> String {
    MULTI_HEVC_OFFER
        .replace(
            "m=video 9 UDP/TLS/RTP/SAVPF 108 110 111 112",
            "m=video 9 UDP/TLS/RTP/SAVPF 112 96",
        )
        .replace("a=rtpmap:108 H265/90000\r\na=fmtp:108 level-id=93;profile-id=1;tier-flag=0;tx-mode=SRST\r\n", "")
        .replace("a=rtpmap:110 H265/90000\r\na=fmtp:110 level-id=153;profile-id=1;tier-flag=0;tx-mode=SRST\r\n", "")
        .replace(
            "a=rtpmap:111 H265/90000\r\na=fmtp:111 level-id=99999999999999999999;max-recv-level-id=186abc;profile-id=1;tier-flag=0;tx-mode=SRST\r\n",
            "",
        )
        .replace("profile-id=2", &format!("profile-id={profile}"))
        + "a=rtpmap:96 H264/90000\r\na=fmtp:96 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=640034\r\n"
}

#[test]
fn hevc_of_one_profile_is_chosen_and_answered_with_its_profile() {
    for profile in [2u8, 4] {
        let offer = parse_ex(&single_profile_offer(profile), "H265");
        assert_eq!(offer.chosen_codec, CodecChoice::H265);
        assert_eq!(offer.video_payload_type, 112);
        let fmtp = String::from_utf8_lossy(&offer.video_format_params).into_owned();
        assert!(fmtp.contains(&format!("profile-id={profile}")), "{fmtp}");
        let a = answer(&base_params(&offer));
        assert!(
            a.contains(&format!(
                "a=fmtp:112 level-id=180;profile-id={profile};tier-flag=0;tx-mode=SRST\r\n"
            )),
            "{a}"
        );
        // An H.264 session of the same offer is unaffected.
        assert_eq!(
            parse_ex(&single_profile_offer(profile), "H264").video_payload_type,
            96
        );
    }
}

#[test]
fn wildcard_rtcp_fb_and_donl_sanitization() {
    let offer = parse_ex(WILDCARD_DONL_OFFER, "H265");
    assert_eq!(offer.chosen_codec, CodecChoice::H265);
    assert_eq!(offer.video_payload_type, 108);
    assert_eq!(offer.repair_payload_type, 109);
    assert!(offer.feedback_nack && offer.feedback_nack_pli && offer.feedback_transport_cc);

    let mut ap = base_params(&offer);
    ap.video_source_id = 0x1111_2222;
    ap.repair_source_id = 0x3333_4444;
    let a = answer(&ap);
    assert!(a.contains("a=rtcp-fb:108 nack\r\n"));
    assert!(a.contains("a=rtcp-fb:108 nack pli\r\n"));
    assert!(a.contains("a=rtcp-fb:108 transport-cc\r\n"));
    assert!(!a.contains("sprop-max-don-diff=32767"));
    assert!(
        a.contains("a=fmtp:108 level-id=153;profile-id=1;sprop-max-don-diff=0;tx-mode=SRST\r\n")
    );
    assert_eq!(a.as_bytes(), include_bytes!("golden/wildcard_donl.sdp"));
}

/// Answer parameters of the BUNDLE scenarios.
fn bundle_params(offer: &SdpOffer) -> SdpAnswerParams<'_> {
    let mut ap = base_params(offer);
    ap.video_source_id = 0x1111_2222;
    ap.repair_source_id = 0;
    ap.audio_source_id = 0x5555_6666;
    ap.accept_data_channel = true;
    ap.with_audio = true;
    ap.answer_version = 3;
    ap
}

#[test]
fn multi_msection_bundle() {
    let offer = parse(BUNDLE_OFFER);
    assert!(offer.offers_video && offer.video_media_id == b"0");
    assert!(
        offer.offers_data_channel && offer.app_media_id == b"1" && offer.association_port == 5000
    );
    assert!(
        offer.offers_audio
            && offer.audio_media_id == b"2"
            && offer.audio_payload_type == 111
            && offer.stereo_audio
    );

    let a = answer(&bundle_params(&offer));
    assert!(a.contains("o=- 4219847261 3 IN IP4 127.0.0.1\r\n"));
    assert!(a.contains("a=group:BUNDLE 0 1 2\r\n"));
    assert!(a.contains("m=application 40123 UDP/DTLS/SCTP webrtc-datachannel\r\n"));
    assert!(a.contains("a=sctp-port:5000\r\n"));
    assert!(a.contains("a=max-message-size:262144\r\n"));
    assert!(a.contains("m=audio 40123 UDP/TLS/RTP/SAVPF 111\r\n"));
    assert!(a.contains("a=rtpmap:111 opus/48000/2\r\n"));
    assert!(a.contains("a=fmtp:111 minptime=10;useinbandfec=1;stereo=1\r\n"));
    assert!(a.contains("a=ssrc:1431660134 cname:poltrtc\r\n"));
    assert_eq!(a.as_bytes(), include_bytes!("golden/bundle.sdp"));
}

#[test]
fn inactive_audio_answered_inactive() {
    let offer = parse(INACTIVE_AUDIO_OFFER);
    assert!(!offer.offers_audio);
    assert_eq!(offer.audio_section_index, Some(1));
    let mut ap = bundle_params(&offer);
    ap.with_audio = false;
    ap.accept_data_channel = false;
    ap.near_port = 9;
    let a = answer(&ap);
    assert!(a.contains("a=group:BUNDLE 0 1\r\n"));
    assert!(a.contains("m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n"));
    let audio = &a[a.find("m=audio 9 ").unwrap_or(a.len())..];
    assert!(!audio.is_empty());
    assert!(audio.contains("a=inactive\r\n"));
    assert!(!audio.contains("a=sendonly\r\n"));
    assert!(!audio.contains("a=ssrc:"));
    assert_eq!(a.as_bytes(), include_bytes!("golden/inactive_audio.sdp"));
}

#[test]
fn bundle_only_sections_are_active() {
    let offer = parse(BUNDLE_ONLY_OFFER);
    assert!(
        offer.offers_audio
            && offer.audio_section_index == Some(1)
            && offer.audio_payload_type == 111
    );
    assert!(
        offer.offers_data_channel
            && offer.app_section_index == Some(2)
            && offer.association_port == 5000
    );
    // Omitted a=max-message-size defaults to 65536 (RFC 8841 section 6.1).
    assert_eq!(offer.message_size_limit, 65536);
    let mut ap = bundle_params(&offer);
    ap.near_port = 9;
    let a = answer(&ap);
    assert!(a.contains("a=group:BUNDLE 0 1 2\r\n"));
    assert!(a.contains("m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n"));
    assert!(a.contains("m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n"));
    assert!(!a.contains("a=bundle-only"));
    assert_eq!(a.as_bytes(), include_bytes!("golden/bundle_only.sdp"));
}

#[test]
fn stopped_audio_then_replacement_keeps_unique_mids() {
    let offer = parse(REPLACED_AUDIO_OFFER);
    assert!(offer.offers_audio);
    assert_eq!(offer.audio_section_index, Some(2));
    assert_eq!(offer.audio_media_id, b"2");
    let mut ap = bundle_params(&offer);
    ap.accept_data_channel = false;
    let a = answer(&ap);
    assert!(a.contains("a=group:BUNDLE 0 2\r\n"));
    let rej = a.find("m=audio 0 UDP/TLS/RTP/SAVPF 111\r\n");
    let acc = a.find("m=audio 40123 UDP/TLS/RTP/SAVPF 111\r\n");
    let (Some(rej), Some(acc)) = (rej, acc) else {
        panic!("audio sections missing");
    };
    assert!(rej < acc);
    let mid1 = a[rej..].find("a=mid:1\r\n").map(|o| rej + o);
    assert!(mid1.is_some_and(|m| m < acc));
    let mid2 = a.find("a=mid:2\r\n");
    assert!(mid2.is_some_and(|m| m > acc));
    let mid2 = mid2.unwrap_or(0);
    assert!(!a[mid2 + 9..].contains("a=mid:2\r\n"));
    assert_eq!(a.as_bytes(), include_bytes!("golden/replaced_audio.sdp"));
}

#[test]
fn peer_max_message_size() {
    let offer = parse(&format!("{MMS_OFFER_HEAD}a=max-message-size:4096\r\n"));
    assert!(offer.offers_data_channel && offer.message_size_limit == 4096);
    let offer = parse(&format!("{MMS_OFFER_HEAD}a=max-message-size:0\r\n"));
    assert!(offer.offers_data_channel && offer.message_size_limit == SCTP_MAX_MSG_SIZE);
}

#[test]
fn bundle_tag_order_preserved() {
    let offer = parse(BUNDLE_ORDER_OFFER);
    assert!(
        offer.offers_video && offer.video_media_id == b"v" && offer.video_section_index == Some(1)
    );
    assert!(
        offer.offers_audio && offer.audio_media_id == b"a" && offer.audio_section_index == Some(0)
    );
    let mut ap = bundle_params(&offer);
    ap.accept_data_channel = false;
    let a = answer(&ap);
    assert!(a.contains("a=group:BUNDLE v a\r\n"));
    assert!(a.contains("m=audio 40123 UDP/TLS/RTP/SAVPF 111\r\n"));
    assert!(a.contains("m=video 40123 UDP/TLS/RTP/SAVPF 104\r\n"));
    assert_eq!(a.as_bytes(), include_bytes!("golden/bundle_order.sdp"));
}

const MIN_VIDEO: &str = "v=0\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 102\r\n\
a=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 aa:bb\r\n\
a=rtpmap:102 H264/90000\r\n\
a=fmtp:102 packetization-mode=1\r\n";

#[test]
fn defaults_and_fingerprint_case() {
    let offer = parse(MIN_VIDEO);
    assert_eq!(offer.far_cert_digest, b"AA:BB");
    assert_eq!(offer.video_media_id, b"0");
    assert_eq!(offer.h264_profile_level, b"42e01f");
    assert_eq!(offer.video_payload_type, 102);
    assert_eq!(offer.h264_payload_type, 102);
    assert_eq!(offer.repair_payload_type, 0);
}

#[test]
fn input_ends_at_nul() {
    let mut s = MIN_VIDEO.as_bytes().to_vec();
    s.extend_from_slice(b"\0a=setup:passive\r\n");
    let offer = parse_offer(&s).unwrap_or_default();
    assert_eq!(offer.far_setup, SetupRole::Actpass);
    let s = format!("{MIN_VIDEO}a=setup:PASSIVE\r\n");
    assert_eq!(parse(&s).far_setup, SetupRole::Passive);
}

#[test]
fn candidates_deduplicated_and_capped() {
    let mut s = String::from(MIN_VIDEO);
    s.push_str("a=candidate:1 1 udp 1 10.0.0.1 1000 typ host\r\n");
    s.push_str("a=candidate:2 1 UDP 1 10.0.0.1 1000 typ host\r\n");
    s.push_str("a=candidate:3 1 udp 1 01.2.3.4 1000 typ host\r\n");
    s.push_str("a=candidate:4 1 udp 1 fe80::1%en0 1000 typ host\r\n");
    s.push_str("a=candidate:5 1 udp 1 10.0.0.2 65536 typ host\r\n");
    s.push_str("a=candidate:6 2 udp 1 10.0.0.3 1000 typ host\r\n");
    s.push_str("a=candidate:7 1 udp 1 10.0.0.4 1000 typ\r\n");
    for i in 0..20 {
        s.push_str(&format!(
            "a=candidate:9 1 udp 1 10.1.0.{i} 2000 typ host\r\n"
        ));
    }
    let offer = parse(&s);
    assert_eq!(offer.candidates.len(), MAX_CANDIDATES);
    assert_eq!(offer.candidates[0].ip, b"10.0.0.1");
    assert_eq!(offer.candidates[1].ip, b"01.2.3.4");
    assert_eq!(offer.candidates[2].ip, b"fe80::1%en0");
    assert_eq!(offer.candidates[15].ip, b"10.1.0.12");
}

#[test]
fn long_lines_cut_to_1023_bytes() {
    let fp = "F".repeat(300);
    let offer = parse(&format!(
        "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\na=ice-ufrag:u\r\na=ice-pwd:p\r\n\
         a=fingerprint:sha-256 {fp}\r\na=rtpmap:102 H264/90000\r\n\
         a=fmtp:102 packetization-mode=1\r\n"
    ));
    assert_eq!(offer.far_cert_digest.len(), FINGERPRINT_CAP - 1);
    // An attribute pushed past byte 1023 of its line is not seen.
    let pad = " ".repeat(1100);
    let s = format!("{MIN_VIDEO}a=setup:active\r\na=rtcp-mux{pad}x\r\n");
    let offer = parse(&s);
    assert_eq!(offer.far_setup, SetupRole::Active);
    assert!(!offer.muxed_rtcp);
}

#[test]
fn answer_quirks_port_zero_ipv6_and_rejected_sections() {
    let s =
        format!("{MIN_VIDEO}m=text 9 RTP/AVP 0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 0\r\na=sendonly\r\n");
    let offer = parse(&s);
    assert_eq!(offer.audio_payload_type, 0);
    let ips = ["fd7a:115c:a1e0::1", "", "100.64.0.2"];
    let mut ap = base_params(&offer);
    ap.near_port = 0;
    ap.near_is_dtls_server = false;
    ap.host_addresses = &ips;
    let a = answer(&ap);
    assert!(a.contains("m=video 9 UDP/TLS/RTP/SAVPF 102\r\nc=IN IP6 fd7a:115c:a1e0::1\r\n"));
    assert!(a.contains("a=setup:active\r\n"));
    // The video section advertises the raw local port; the skipped entry keeps its index.
    assert!(a.contains("a=candidate:1 1 udp 2122260223 fd7a:115c:a1e0::1 0 typ host"));
    assert!(a.contains("a=candidate:3 1 udp 2122259711 100.64.0.2 0 typ host"));
    assert!(a.contains("m=text 0 RTP/AVP 0\r\nc=IN IP4 0.0.0.0\r\na=mid:1\r\na=inactive\r\n"));
    // A send-only audio offer without Opus is answered inactive with its first format.
    assert!(a.contains("m=audio 9 UDP/TLS/RTP/SAVPF 0\r\n"));
    assert!(a.contains("a=group:BUNDLE 0 1\r\n"));
}

#[test]
fn answer_argument_checks() {
    let offer = parse(MIN_VIDEO);
    let mut ap = base_params(&offer);
    ap.host_addresses = &[];
    assert_eq!(write_answer(&ap, 4096), Err(SdpError::InvalidArgument));
    assert_eq!(SdpError::InvalidArgument.code(), -1);
}

#[test]
fn bundle_list_overflow_fails() {
    // Parsed mids are at most 31 bytes, so only a hand-edited offer can overflow the
    // 255-byte BUNDLE tag list (here "v..v d..d 2").
    let mut offer = parse(BUNDLE_OFFER);
    assert!(write_answer(&bundle_params(&offer), 4096).is_ok());
    offer.video_media_id = vec![b'v'; 126];
    offer.app_media_id = vec![b'd'; 126];
    assert!(write_answer(&bundle_params(&offer), 8192).is_ok());
    offer.app_media_id.push(b'd');
    assert_eq!(
        write_answer(&bundle_params(&offer), 8192),
        Err(SdpError::BufferTooSmall)
    );
}

/// Video section as libwebrtc offers it: H.264 with RTX, then RED, RTX for RED and ULPFEC.
const FEC_OFFER: &str = "v=0\r\n\
o=- 5555 2 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
a=group:BUNDLE 0\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 102 103 116 117 118\r\n\
c=IN IP4 0.0.0.0\r\n\
a=ice-ufrag:fecuf\r\n\
a=ice-pwd:fecpassword1234567890123\r\n\
a=fingerprint:sha-256 AA:BB:CC\r\n\
a=setup:actpass\r\n\
a=mid:0\r\n\
a=extmap:3 http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01\r\n\
a=recvonly\r\n\
a=rtcp-mux\r\n\
a=rtpmap:102 H264/90000\r\n\
a=rtcp-fb:102 goog-remb\r\n\
a=rtcp-fb:102 transport-cc\r\n\
a=rtcp-fb:102 ccm fir\r\n\
a=rtcp-fb:102 nack\r\n\
a=rtcp-fb:102 nack pli\r\n\
a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\n\
a=rtpmap:103 rtx/90000\r\n\
a=fmtp:103 apt=102\r\n\
a=rtpmap:116 red/90000\r\n\
a=rtpmap:117 rtx/90000\r\n\
a=fmtp:117 apt=116\r\n\
a=rtpmap:118 ulpfec/90000\r\n";

/// `FEC_OFFER` without its RED, RTX-for-RED and ULPFEC lines.
fn without_fec_lines(offer: &str) -> String {
    offer
        .replace(" 116 117 118", "")
        .split("\r\n")
        .filter(|l| !l.contains(":116 ") && !l.contains(":117 ") && !l.contains(":118 "))
        .collect::<Vec<_>>()
        .join("\r\n")
}

fn fec_params(offer: &SdpOffer) -> SdpAnswerParams<'_> {
    let mut ap = base_params(offer);
    ap.video_source_id = 0x1111_2222;
    ap.repair_source_id = 0x3333_4444;
    ap
}

#[test]
fn red_ulpfec_and_their_rtx_are_parsed() {
    let offer = parse(FEC_OFFER);
    assert_eq!(offer.video_payload_type, 102);
    assert_eq!(offer.repair_payload_type, 103);
    assert_eq!(offer.red_payload_type, 116);
    assert_eq!(offer.red_repair_payload_type, 117);
    assert_eq!(offer.ulpfec_payload_type, 118);

    // Firefox lists ulpfec before red and the RTX type for RED last.
    let firefox = FEC_OFFER.replace("a=rtpmap:116 red/90000\r\n", "").replace(
        "a=rtpmap:118 ulpfec/90000\r\n",
        "a=rtpmap:118 ulpfec/90000\r\na=rtpmap:116 RED/90000\r\n",
    );
    let offer = parse(&firefox);
    assert_eq!(
        (
            offer.red_payload_type,
            offer.red_repair_payload_type,
            offer.ulpfec_payload_type
        ),
        (116, 117, 118)
    );

    // Neither offered: all zero.
    let plain = parse(&without_fec_lines(FEC_OFFER));
    assert_eq!(
        (
            plain.red_payload_type,
            plain.red_repair_payload_type,
            plain.ulpfec_payload_type
        ),
        (0, 0, 0)
    );
}

#[test]
fn fec_answer_only_when_enabled_and_complete() {
    let offer = parse(FEC_OFFER);
    let mut ap = fec_params(&offer);

    // Switched off: byte for byte the answer to the same offer without RED and ULPFEC.
    assert!(!ap.negotiates_fec());
    let off = answer(&ap);
    let plain_offer = parse(&without_fec_lines(FEC_OFFER));
    assert_eq!(off, answer(&fec_params(&plain_offer)));
    assert!(!off.contains("red/90000") && !off.contains("ulpfec/90000"));
    assert_eq!(off.as_bytes(), include_bytes!("golden/fec_off.sdp"));

    ap.with_fec = true;
    assert!(ap.negotiates_fec());
    let on = answer(&ap);
    assert!(on.contains("m=video 40123 UDP/TLS/RTP/SAVPF 102 103 116 117 118\r\n"));
    assert!(on.contains(
        "a=fmtp:103 apt=102\r\n\
         a=rtpmap:116 red/90000\r\n\
         a=rtpmap:117 rtx/90000\r\n\
         a=fmtp:117 apt=116\r\n\
         a=rtpmap:118 ulpfec/90000\r\n\
         a=ssrc-group:FID 286335522 858997828\r\n"
    ));
    assert!(!on.contains("a=rtcp-fb:116") && !on.contains("a=rtcp-fb:118"));
    assert_eq!(on.as_bytes(), include_bytes!("golden/fec_on.sdp"));

    // Everything else in the answer is unchanged.
    let stripped: String = on
        .replace(" 116 117 118", "")
        .split("\r\n")
        .filter(|l| !l.contains(":116 ") && !l.contains(":117 ") && !l.contains(":118 "))
        .collect::<Vec<_>>()
        .join("\r\n");
    assert_eq!(stripped, off);
}

#[test]
fn fec_needs_every_payload_type_and_rtx() {
    let cases: [(&str, &str); 4] = [
        ("a=rtpmap:116 red/90000\r\n", ""),
        ("a=rtpmap:118 ulpfec/90000\r\n", ""),
        ("a=fmtp:117 apt=116\r\n", ""),
        ("a=rtcp-fb:102 nack\r\n", ""),
    ];
    for (line, with) in cases {
        let offer = parse(&FEC_OFFER.replace(line, with));
        let mut ap = fec_params(&offer);
        ap.with_fec = true;
        assert!(!ap.negotiates_fec(), "FEC answered without {line:?}");
        let a = answer(&ap);
        assert!(!a.contains("red/90000") && !a.contains("ulpfec/90000"));
    }

    // Without an RTX stream (no repair SSRC) a lost FEC packet could never be repaired.
    let offer = parse(FEC_OFFER);
    let mut ap = fec_params(&offer);
    ap.with_fec = true;
    ap.repair_source_id = 0;
    assert!(!ap.negotiates_fec());
    assert!(!answer(&ap).contains("red/90000"));

    // A RED type colliding with the codec is refused.
    let offer =
        parse(&FEC_OFFER.replace("a=rtpmap:116 red/90000\r\n", "a=rtpmap:103 red/90000\r\n"));
    let mut ap = fec_params(&offer);
    ap.with_fec = true;
    assert!(!ap.negotiates_fec());
}

#[test]
fn existing_golden_answers_ignore_the_fec_switch() {
    // None of these offers carries RED/ULPFEC: switching FEC on changes nothing.
    for (offer, pref, golden) in [
        (
            SAMPLE_OFFER,
            "H264",
            &include_bytes!("golden/sample.sdp")[..],
        ),
        (
            HEVC_OFFER,
            "H265",
            &include_bytes!("golden/hevc_rtx.sdp")[..],
        ),
        (
            WILDCARD_DONL_OFFER,
            "H265",
            &include_bytes!("golden/wildcard_donl.sdp")[..],
        ),
    ] {
        let offer = parse_ex(offer, pref);
        let mut ap = base_params(&offer);
        if golden != include_bytes!("golden/sample.sdp") {
            ap.video_source_id = 0x1111_2222;
            ap.repair_source_id = 0x3333_4444;
        }
        ap.with_fec = true;
        assert!(!ap.negotiates_fec());
        assert_eq!(answer(&ap).as_bytes(), golden);
    }
}
