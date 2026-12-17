//! Tests against the real Windows APIs. Each writes its output under `target/windows-out/` so
//! independent tools (ffmpeg) can check it.
#![cfg(target_os = "windows")]

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use polter_win_media::encode::{
    self, CodecProfile, EncoderEvent, H264Profile, OpenParams, VideoEncoder,
};

fn out_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("windows-out");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Needs a working Microsoft H.264 encoder MFT: real Windows, or Wine with the 64-bit
/// GStreamer base and x264 plugins (not in the build image). Run with `--ignored`.
#[test]
#[ignore = "needs a Media Foundation H.264 encoder (real Windows)"]
fn software_mft_encodes_h264() {
    let params = OpenParams {
        width: 320,
        height: 240,
        fps: 30,
        bitrate_bps: 1_000_000,
        profile: CodecProfile::h264_from_sdp("42e01f"),
        adapter_luid: 0,
    };
    assert_eq!(
        params.profile,
        CodecProfile::H264 {
            profile: H264Profile::Baseline,
            level_idc: 31
        }
    );
    let (tx, rx) = mpsc::channel();
    let enc = VideoEncoder::with_kinds(
        params,
        encode::software_kinds(),
        Duration::from_secs(5),
        Box::new(move |e| {
            let _ = tx.send(e);
        }),
    );
    let mut stream = Vec::new();
    let mut keys = 0;
    let mut frames = 0;
    let mut events = Vec::new();
    for n in 0..60u32 {
        enc.submit(encode::test_frame(320, 240, n));
        if n == 30 {
            enc.request_key_frame();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while let Ok(e) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            match e {
                EncoderEvent::Frame(f) => {
                    frames += 1;
                    keys += usize::from(f.key);
                    stream.extend_from_slice(&f.data);
                    break;
                }
                EncoderEvent::NoEncoder(why) => {
                    events.push(why.clone());
                    break;
                }
                other => events.push(format!("{other:?}")),
            }
        }
        if !events.is_empty() && frames == 0 && n > 3 {
            break;
        }
    }
    enc.stop();
    eprintln!(
        "events: {events:?}; frames {frames}, key frames {keys}, {} bytes",
        stream.len()
    );
    assert!(
        frames >= 50,
        "software encoder produced {frames} frames: {events:?}"
    );
    assert!(keys >= 2, "first frame and the requested key frame");
    std::fs::write(out_dir().join("software.h264"), &stream).unwrap();
}
