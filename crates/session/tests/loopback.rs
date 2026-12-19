//! End to end over loopback: a browser-like viewer built from the leaf crates negotiates with an
//! `RtcSession`, connects, and receives real VideoToolbox video, AudioToolbox Opus and
//! data-channel messages; plus the transport scenarios (renegotiation, registry, stats,
//! liveness) that do not need a browser's media stack.

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::*;
use polter_media::{
    hardware_hevc_supported, CaptureLimits, MediaError, MediaTransportBackend,
    MediaTransportBackendKind, MediaTransportRegistry, Value,
};
use polter_session::{register, BackendConfig, RtcBackend};

fn backend() -> RtcBackend {
    RtcBackend::new(false, BackendConfig::default())
}

fn rtp_ts_of(pts_ns: i64) -> u32 {
    ((pts_ns as u64).wrapping_mul(90) / 1_000_000) as u32
}

fn nal_types_h264(nals: &[Vec<u8>]) -> Vec<u8> {
    nals.iter().map(|n| n[0] & 0x1F).collect()
}

fn nal_types_h265(nals: &[Vec<u8>]) -> Vec<u8> {
    nals.iter().map(|n| (n[0] >> 1) & 0x3F).collect()
}

fn int_stat(stats: &polter_media::StatsMap, key: &str) -> i64 {
    match stats.get(key) {
        Some(Value::Int(v)) => *v,
        other => panic!("{key}: {other:?}"),
    }
}

fn double_stat(stats: &polter_media::StatsMap, key: &str) -> f64 {
    match stats.get(key) {
        Some(Value::Double(v)) => *v,
        other => panic!("{key}: {other:?}"),
    }
}

fn str_stat(stats: &polter_media::StatsMap, key: &str) -> String {
    match stats.get(key) {
        Some(Value::Str(v)) => v.clone(),
        other => panic!("{key}: {other:?}"),
    }
}

/// Checks the received video of `pts` frames: complete frames reassemble into well-formed NAL
/// units, the first one is a key frame with parameter sets and RTP timestamps follow the
/// presentation times.
fn check_video(peer: &Peer, pts: &[i64], hevc: bool, min_frames: usize) {
    let video = peer.state().video.clone();
    let frames = complete_frames(&video);
    assert!(
        frames.len() >= min_frames,
        "only {} complete frames of {}",
        frames.len(),
        pts.len()
    );
    let expected_pt = if hevc { H265_PT } else { H264_PT };
    assert!(video.iter().all(|p| p[1] & 0x7F == expected_pt));
    let expected_ts: Vec<u32> = pts.iter().map(|&p| rtp_ts_of(p)).collect();
    for (i, (ts, pkts)) in frames.iter().enumerate() {
        assert!(expected_ts.contains(ts), "unexpected RTP timestamp {ts}");
        if hevc {
            let nals = depacketize_h265(pkts);
            let types = nal_types_h265(&nals);
            assert!(nals.iter().all(|n| n.len() >= 3));
            // Slices (0..=21), parameter sets (32..=34) and SEI (39, 40).
            let known = |t: &u8| *t <= 21 || (32..=34).contains(t) || *t == 39 || *t == 40;
            assert!(types.iter().all(known), "{types:?}");
            if i == 0 {
                assert_eq!(&types[..3], &[32, 33, 34], "VPS/SPS/PPS first: {types:?}");
                assert!(
                    types[3..].iter().any(|t| (16..=21).contains(t)),
                    "{types:?}"
                );
                assert!(types[3..].iter().all(|t| *t >= 16), "{types:?}");
            }
        } else {
            let nals = depacketize_h264(pkts);
            let types = nal_types_h264(&nals);
            assert!(nals.iter().all(|n| n.len() >= 2 && n[0] & 0x80 == 0));
            if i == 0 {
                assert_eq!(&types[..2], &[7, 8], "SPS/PPS first: {types:?}");
                assert!(types[2..].iter().all(|t| *t == 5), "{types:?}");
            } else {
                assert!(
                    types.iter().all(|t| matches!(t, 1 | 5 | 6 | 7 | 8)),
                    "{types:?}"
                );
            }
        }
    }
    // Timestamps increase with the frames.
    assert!(frames.windows(2).all(|w| w[1].0 > w[0].0));
}

/// H.264 clean connect, checked without a browser decoder.
#[test]
fn h264_video_end_to_end() {
    let b = backend();
    let h = connect(&b, "H264", false);
    assert_eq!(
        h.limits,
        polter_media::resolve_h264_profile_and_limits("640032").1
    );
    assert!(h.answer.contains("a=rtpmap:102 H264/90000"));
    assert!(h.answer.contains("a=setup:passive"));
    let pts = push_frames(h.session.as_ref(), 1280, 720, 30, 45, 0);
    assert!(
        h.peer.wait(4000, |s| complete_frames(&s.video).len() >= 40),
        "expected >= 40 complete H.264 frames"
    );
    check_video(&h.peer, &pts, false, 40);

    let stats = h.session.stats(true);
    assert_h264_encoder(&str_stat(&stats, "encoderImplementation"));
    assert_eq!(int_stat(&stats, "frameWidth"), 1280);
    assert_eq!(int_stat(&stats, "frameHeight"), 720);
    assert!(int_stat(&stats, "framesEncoded") >= 40);
    assert!(int_stat(&stats, "framesSent") >= 40);
    assert!(int_stat(&stats, "keyFramesEncoded") >= 1);
    assert!(int_stat(&stats, "packetsSent") > 0);
    assert!(int_stat(&stats, "targetBitrate") > 0);
    assert!(!stats.contains_key("audioPacketsSent"));
    assert_eq!(stats.get("powerEfficientEncoder"), Some(&Value::Bool(true)));
    assert_eq!(
        stats.get("qualityLimitationReason"),
        Some(&Value::Str("none".into()))
    );
    let snap = h.session.snapshot();
    assert_eq!(snap.connection_state, "connected");
    assert_eq!(snap.ice_state, "connected");
    assert_eq!(snap.width, Some(1280));
    assert_eq!(snap.height, Some(720));
    assert_h264_encoder(snap.encoder.as_deref().unwrap_or_default());
    assert!(snap.fps.unwrap_or(0.0) > 10.0);
    h.session.close();
    assert_eq!(h.session.snapshot().connection_state, "closed");
    assert_eq!(h.rec.disconnected(), 0);
}

/// The H.264 encoder this system uses: VideoToolbox on macOS; on Linux NVENC, VA-API or
/// openh264 (reported with its version).
fn assert_h264_encoder(name: &str) {
    if cfg!(target_os = "macos") {
        assert_eq!(name, "VideoToolbox Low Latency");
    } else {
        assert!(
            ["openh264", "NVENC", "VA-API"]
                .iter()
                .any(|p| name.starts_with(p)),
            "{name}"
        );
    }
}

fn assert_hevc_encoder(name: &str) {
    if cfg!(target_os = "macos") {
        assert_eq!(name, "VideoToolbox HEVC");
    } else {
        assert!(
            ["NVENC", "VA-API"].iter().any(|p| name.starts_with(p)),
            "{name}"
        );
    }
}

/// HEVC connect, checked without a browser decoder.
#[test]
fn hevc_video_end_to_end() {
    if !hardware_hevc_supported() {
        eprintln!("hardware HEVC not available: skipped");
        return;
    }
    let b = backend();
    let h = connect(&b, "H265", false);
    assert!(h.answer.contains("a=rtpmap:104 H265/90000"));
    assert_eq!(h.limits, CaptureLimits::hevc_level(153).unwrap());
    let pts = push_frames(h.session.as_ref(), 1280, 720, 30, 40, 0);
    assert!(
        h.peer.wait(4000, |s| complete_frames(&s.video).len() >= 30),
        "expected >= 30 complete HEVC frames"
    );
    check_video(&h.peer, &pts, true, 30);
    let stats = h.session.stats(true);
    assert_hevc_encoder(&str_stat(&stats, "encoderImplementation"));
    assert_eq!(int_stat(&stats, "frameWidth"), 1280);
    assert!(int_stat(&stats, "framesEncoded") >= 30);
    h.session.close();
}

/// PCM through `push_audio_pcm` arrives as Opus RTP with 20 ms timestamps.
#[test]
fn opus_audio_end_to_end() {
    let b = backend();
    let h = connect(&b, "H264", true);
    assert!(h.answer.contains("a=rtpmap:111 opus/48000/2"));
    assert!(h.session.has_audio());
    let mut tone = ToneGenerator::new();
    for _ in 0..50 {
        h.session.push_audio_pcm(&tone.chunk_10ms(), 0);
    }
    // 50 x 10 ms is 25 packets of 20 ms.
    assert!(
        h.peer.wait(3000, |s| s.audio.len() >= 25),
        "expected 25 Opus packets"
    );
    std::thread::sleep(Duration::from_millis(100));
    let audio = h.peer.state().audio.clone();
    assert_eq!(audio.len(), 25);
    for (i, p) in audio.iter().enumerate() {
        assert_eq!(p[1] & 0x7F, OPUS_PT);
        assert_eq!(rtp_ts(p), 960 * i as u32, "20 ms of 48 kHz per packet");
        let payload = p.len() - rtp_header_len(p);
        assert!(payload > 0 && payload <= 1275);
    }
    assert!(audio
        .windows(2)
        .all(|w| rtp_seq(&w[1]) == rtp_seq(&w[0]).wrapping_add(1)));
    // Opus TOC: 20 ms frames (configurations with a 20 ms frame size end in 0b01 or 0b11).
    let toc = audio[0][rtp_header_len(&audio[0])];
    assert!(toc & 0x04 != 0, "stereo TOC expected, got {toc:#04x}");
    let stats = h.session.stats(true);
    assert!(wait_until(1000, || int_stat(
        &h.session.stats(true),
        "audioPacketsSent"
    ) >= 24));
    assert!(stats.contains_key("audioBytesSent"));
    h.session.close();
    assert!(!h.session.has_audio());
}

/// Data channel: messages both ways, input messages reach the callback in
/// order, and a 64 KiB clipboard payload arrives intact before the message after it.
#[test]
fn data_channel_both_ways() {
    let b = backend();
    let h = connect(&b, "H264", false);
    assert_eq!(h.rec.dc_labels(), vec!["input".to_string()]);

    let client_to_host = br#"{"type":"mouse-move","x":512,"y":384}"#.to_vec();
    let binary_input = vec![0x01u8, 0x00, 0x10, 0x00, 0x20, 0x00];
    let video_ready = b"video-ready".to_vec();
    h.peer.send_text(&client_to_host);
    h.peer.send_binary(&binary_input);
    h.peer.send_text(&video_ready);
    assert!(wait_until(3000, || h.rec.dc_msgs().len() >= 3));
    assert_eq!(
        h.rec.dc_msgs(),
        vec![client_to_host, binary_input, video_ready]
    );

    let host_to_client = br#"{"type":"cursor-shape","cursor":"pointer"}"#;
    assert!(h
        .session
        .send_data_channel_text(std::str::from_utf8(host_to_client).unwrap()));
    assert!(h
        .peer
        .wait(3000, |s| s.dc_msgs.iter().any(|m| m == host_to_client)));

    let raw_body = r#"Line \"quoted\" \n Polter-Clip-0123456789ABCDEF "#.repeat(1400);
    let mut escaped = String::new();
    for c in raw_body.chars() {
        match c {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            c => escaped.push(c),
        }
    }
    let clipboard = format!(r#"{{"type":"clipboard","text":"{escaped}"}}"#);
    assert!(clipboard.len() >= 65_536);
    let sentinel = r#"{"type":"clipboard-sentinel","seq":999}"#;
    assert!(h.session.send_data_channel_text(&clipboard));
    assert!(h.session.send_data_channel_text(sentinel));
    assert!(
        h.peer
            .wait(5000, |s| s.dc_msgs.iter().any(|m| m == sentinel.as_bytes())),
        "order sentinel did not arrive"
    );
    let msgs = h.peer.state().dc_msgs.clone();
    let clip_idx = msgs
        .iter()
        .position(|m| m == clipboard.as_bytes())
        .expect("64 KiB clipboard payload missing or corrupted");
    let sent_idx = msgs.iter().position(|m| m == sentinel.as_bytes()).unwrap();
    assert!(clip_idx < sent_idx, "clipboard arrived out of order");
    h.session.close();
    assert!(!h.session.send_data_channel_text("late"));
}

/// Audio enabled late through renegotiation while video
/// keeps flowing.
#[test]
fn late_audio_renegotiation() {
    let b = backend();
    let h = connect(&b, "H264", false);
    let session = Arc::clone(&h.session);
    let stop = Arc::new(AtomicBool::new(false));
    let feed = {
        let session = Arc::clone(&session);
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut n = 0u64;
            while !stop.load(Ordering::SeqCst) {
                let frame = synthetic_frame(1280, 720, n);
                let ts = polter_media::clock::monotonic_host_ns();
                session.push_video_frame(&frame, ts, n == 0);
                n += 1;
                std::thread::sleep(Duration::from_millis(33));
            }
        })
    };
    assert!(h.peer.wait(3000, |s| complete_frames(&s.video).len() >= 12));
    let frames_before = complete_frames(&h.peer.state().video).len();
    assert!(!session.has_audio());

    // Audio pushed before renegotiation is dropped.
    let mut tone = ToneGenerator::new();
    session.push_audio_pcm(&tone.chunk_10ms(), 0);
    session.push_audio_pcm(&tone.chunk_10ms(), 0);

    let answer = session
        .renegotiate_audio(&h.peer.offer(true, 3))
        .unwrap()
        .expect("audio renegotiation answer");
    assert!(answer.contains("m=audio "));
    assert!(answer.contains("a=rtpmap:111 opus/48000/2"));
    assert!(answer.contains("a=sendonly"));
    assert!(session.has_audio());

    for _ in 0..60 {
        session.push_audio_pcm(&tone.chunk_10ms(), 0);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        h.peer.wait(3000, |s| s.audio.len() >= 15),
        "no Opus after renegotiation"
    );
    assert!(h.peer.wait(3000, |s| complete_frames(&s.video).len()
        >= frames_before + 12));
    stop.store(true, Ordering::SeqCst);
    feed.join().unwrap();

    let audio = h.peer.state().audio.clone();
    assert!(audio
        .windows(2)
        .all(|w| rtp_ts(&w[1]).wrapping_sub(rtp_ts(&w[0])) == 960));
    let stats = session.stats(true);
    assert!(int_stat(&stats, "audioPacketsSent") >= 15);

    // Renegotiating back without audio stops it.
    let answer = session
        .renegotiate_audio(&h.peer.offer(false, 4))
        .unwrap()
        .unwrap();
    assert!(!answer.contains("m=audio "));
    assert!(!session.has_audio());
    session.close();
}

/// An unnegotiated session refuses stream updates and audio
/// renegotiation; closed sessions report closed.
#[test]
fn pending_session_refuses_updates() {
    let b = backend();
    let pending = b.make_session().unwrap();
    assert!(!pending.update_stream(Some(10), true, Some(30)));
    assert_eq!(pending.renegotiate_audio("").unwrap(), None);
    assert!(!pending.has_audio());
    let snap = pending.snapshot();
    assert_eq!(snap.connection_state, "connecting");
    assert_eq!(snap.ice_state, "checking");
    assert_h264_encoder(snap.encoder.as_deref().unwrap_or_default());
    assert_eq!(snap.width, None);
    assert_eq!(snap.frames_encoded, Some(0));
    assert!(!pending.send_data_channel_text("x"));

    let no_hosts = polter_media::MediaTransportOfferOptions::new("v=0\r\n".into(), 30, vec![]);
    let err = pending
        .negotiate_offer(&no_hosts, &mut |_| Ok(()))
        .unwrap_err();
    assert_eq!(err.to_string(), "No host IP available for RTC negotiation.");
    let bad = offer_options("v=0\r\n".into(), "H264", 30);
    let err = pending.negotiate_offer(&bad, &mut |_| Ok(())).unwrap_err();
    assert_eq!(
        err.to_string(),
        "RTC engine failed to negotiate SDP offer (rc=-3)."
    );
    pending.close();
    pending.close();
    let snap = pending.snapshot();
    assert_eq!(snap.connection_state, "closed");
    assert_eq!(snap.ice_state, "closed");
    assert_eq!(snap.encoder, None);
    assert!(pending.stats(true).is_empty());
    assert!(!pending.update_stream(None, false, None));
    let err = pending.negotiate_offer(&bad, &mut |_| Ok(())).unwrap_err();
    assert_eq!(err, MediaError::SessionClosed);
}

/// The engine is compiled server-only: an offer asking the host to be the DTLS client is
/// refused, and a failing `on_negotiated` aborts the answer.
#[test]
fn negotiation_refusals() {
    let b = backend();
    let s = b.make_session().unwrap();
    let peer = Peer::new();
    let passive = peer
        .offer(false, 2)
        .replace("a=setup:actpass", "a=setup:passive");
    let err = s
        .negotiate_offer(&offer_options(passive, "H264", 30), &mut |_| Ok(()))
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "RTC engine failed to negotiate SDP offer (rc=-3)."
    );
    s.close();

    let s = b.make_session().unwrap();
    let err = s
        .negotiate_offer(
            &offer_options(peer.offer(false, 2), "H264", 30),
            &mut |_| Err(MediaError::Message("prepare failed".into())),
        )
        .unwrap_err();
    assert_eq!(err.to_string(), "prepare failed");
    assert!(!s.update_stream(None, false, Some(10)));
    s.close();

    // Closed from inside `on_negotiated`: the negotiation reports the session closed.
    let s = b.make_session().unwrap();
    let inner = Arc::clone(&s);
    let err = s
        .negotiate_offer(
            &offer_options(peer.offer(false, 2), "H264", 30),
            &mut |_| {
                inner.close();
                Ok(())
            },
        )
        .unwrap_err();
    assert_eq!(err, MediaError::SessionClosed);
}

/// Registry configuration, three sequential sessions and two concurrent
/// sessions with different sizes.
#[test]
fn sequential_and_concurrent_lifecycle() {
    assert_eq!(
        MediaTransportRegistry::configured_kind(None),
        MediaTransportBackendKind::Rtc
    );
    assert_eq!(
        MediaTransportRegistry::configured_kind(Some("rtc")),
        MediaTransportBackendKind::Rtc
    );
    assert_eq!(
        MediaTransportRegistry::configured_kind(Some("lite")),
        MediaTransportBackendKind::Rtc
    );
    assert_eq!(
        MediaTransportRegistry::configured_kind(Some("invalid")),
        MediaTransportBackendKind::Rtc
    );
    register(BackendConfig::default());
    assert!(MediaTransportRegistry::shared().is_registered(MediaTransportBackendKind::Rtc));
    let b = MediaTransportRegistry::shared()
        .make_backend(MediaTransportBackendKind::Rtc, false)
        .unwrap();
    assert_eq!(b.kind(), MediaTransportBackendKind::Rtc);
    assert!(b.supported_codecs().contains(&"H264".to_string()));
    assert_eq!(b.supported_codecs(), polter_media::supported_codecs());

    for i in 0..3 {
        let h = connect(b.as_ref(), "H264", false);
        let pts = push_frames(h.session.as_ref(), 640, 360, 30, 8, 0);
        assert!(
            h.peer.wait(3000, |s| complete_frames(&s.video).len() >= 5),
            "sequential session {i} received no frames"
        );
        check_video(&h.peer, &pts, false, 5);
        h.session.close();
    }

    let h1 = connect(b.as_ref(), "H264", false);
    let h2 = connect(b.as_ref(), "H264", false);
    let s1 = Arc::clone(&h1.session);
    let t1 = std::thread::spawn(move || push_frames(s1.as_ref(), 1280, 720, 30, 12, 0));
    let s2 = Arc::clone(&h2.session);
    let t2 = std::thread::spawn(move || push_frames(s2.as_ref(), 640, 360, 30, 12, 0));
    let (p1, p2) = (t1.join().unwrap(), t2.join().unwrap());
    assert!(h1.peer.wait(4000, |s| complete_frames(&s.video).len() >= 8));
    assert!(h2.peer.wait(4000, |s| complete_frames(&s.video).len() >= 8));
    check_video(&h1.peer, &p1, false, 8);
    check_video(&h2.peer, &p2, false, 8);
    let (st1, st2) = (h1.session.stats(false), h2.session.stats(false));
    assert_eq!(
        (int_stat(&st1, "frameWidth"), int_stat(&st1, "frameHeight")),
        (1280, 720)
    );
    assert_eq!(
        (int_stat(&st2, "frameWidth"), int_stat(&st2, "frameHeight")),
        (640, 360)
    );
    h1.session.close();
    h2.session.close();
}

/// Stats report the average and total encode time and the QP read from the bitstream.
#[test]
fn stats_report_encode_times() {
    let b = backend();
    let h = connect(&b, "H264", false);
    assert!(h.session.update_stream(Some(10), true, Some(30)));
    push_frames(h.session.as_ref(), 1280, 720, 30, 20, 0);
    assert!(h.peer.wait(4000, |s| complete_frames(&s.video).len() >= 15));
    let stats = h.session.stats(false);
    assert!(int_stat(&stats, "framesEncoded") >= 15);
    let avg = double_stat(&stats, "avgEncodeMs");
    assert!(avg > 0.0 && avg < 250.0, "avgEncodeMs {avg}");
    assert!(double_stat(&stats, "totalEncodeTime") > 0.0);
    assert!(double_stat(&stats, "framesPerSecond") > 0.0);
    let qp = int_stat(&stats, "encodeQp");
    assert!((0..=51).contains(&qp), "encodeQp {qp}");
    let mean = double_stat(&stats, "encodeQpMean");
    assert!((0.0..=51.0).contains(&mean), "encodeQpMean {mean}");
    assert!(!stats.contains_key("framesSent"));
    h.session.close();
}

/// A picture loss indication from the viewer reaches the key-frame callback, throttled.
#[test]
fn keyframe_request_reaches_callback() {
    let b = backend();
    let h = connect(&b, "H264", false);
    push_frames(h.session.as_ref(), 640, 360, 30, 3, 0);
    h.peer.send_pli();
    assert!(wait_until(3000, || *h
        .rec
        .keyframe_requests
        .lock()
        .unwrap()
        >= 1));
    let first = *h.rec.keyframe_requests.lock().unwrap();
    // A second request right away falls inside the throttle window.
    h.peer.send_pli();
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(*h.rec.keyframe_requests.lock().unwrap(), first);
    std::thread::sleep(Duration::from_millis(500));
    h.peer.send_pli();
    assert!(wait_until(3000, || *h
        .rec
        .keyframe_requests
        .lock()
        .unwrap()
        > first));
    h.session.close();
}

/// An idle session whose viewer keeps sending RTCP stays connected; once the
/// viewer's traffic stops, the liveness watchdog reports the disconnect within 11.5 s.
#[test]
fn abrupt_disconnect_after_idle() {
    let b = backend();
    let h = connect(&b, "H264", false);
    push_frames(h.session.as_ref(), 1280, 720, 30, 15, 0);
    assert!(h.peer.wait(4000, |s| complete_frames(&s.video).len() >= 10));
    std::thread::sleep(Duration::from_secs(9));
    assert_eq!(h.rec.disconnected(), 0, "idle session must stay connected");
    assert!(h.peer.state().rr_sent > 10);

    let start = std::time::Instant::now();
    h.peer.go_silent();
    assert!(
        wait_until(11_500, || h.rec.disconnected() == 1),
        "disconnect not reported"
    );
    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_millis(7_000), "{elapsed:?}");
    assert!(elapsed < Duration::from_millis(11_500), "{elapsed:?}");
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(h.rec.disconnected(), 1);
    h.session.close();
}
