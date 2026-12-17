//! Linux-only tests: the libopus decoder used by the shared tests, and capture against a real
//! sound server. The capture tests need a server and are ignored by default; run them with
//! `cargo test -- --ignored` in an environment set up for them (see each test).

use std::ffi::{c_int, c_void};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::opus::opus;
use crate::tests::{goertzel_magnitude, opus_packet_duration_us};
use crate::*;

/// libopus decoder to 48 kHz stereo interleaved Int16.
pub(crate) struct OpusDecoder {
    decoder: *mut c_void,
}

impl OpusDecoder {
    pub(crate) fn new() -> Self {
        let lib = opus().expect("libopus");
        let mut err: c_int = 0;
        // SAFETY: valid rate and channels; `err` is a live out parameter.
        let decoder = unsafe { (lib.decoder_create)(48_000, 2, &mut err) };
        assert!(!decoder.is_null() && err == 0, "opus_decoder_create: {err}");
        Self { decoder }
    }

    pub(crate) fn decode(&mut self, packet: &[u8]) -> Vec<i16> {
        let lib = opus().expect("libopus");
        let mut out = vec![0i16; 5760 * 2];
        // SAFETY: live decoder; input and output buffers are valid for the given sizes.
        let frames = unsafe {
            (lib.decode)(
                self.decoder,
                packet.as_ptr(),
                packet.len() as i32,
                out.as_mut_ptr(),
                5760,
                0,
            )
        };
        assert!(frames >= 0, "opus_decode: {frames}");
        out.truncate(frames as usize * 2);
        out
    }
}

impl Drop for OpusDecoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_decoder_create, destroyed once.
        unsafe { (opus().expect("libopus").decoder_destroy)(self.decoder) };
    }
}

#[test]
fn missing_library_names_the_packages() {
    assert!(super::dl::Library::open(&["libdoes-not-exist.so.0"]).is_none());
    let text = AudioError::MissingLibrary(super::opus::MISSING).to_string();
    assert!(text.contains("libopus0") && text.contains("Fedora") && text.contains("Arch"));
    let text = AudioError::MissingLibrary(super::pulse::MISSING).to_string();
    assert!(text.contains("libpulse0") && text.contains("pulseaudio-libs"));
}

#[test]
fn packets_carry_stereo_20ms_frames() {
    let mut encoder = PacketEncoder::new().expect("encoder");
    let mut packets = Vec::new();
    encoder.feed(&vec![1000i16; 960 * 2 * 3], |p| packets.push(p.to_vec()));
    assert_eq!(packets.len(), 3);
    for p in &packets {
        assert_eq!(opus_packet_duration_us(p), 20_000);
        assert_eq!(p[0] & 0x04, 0x04, "stereo flag");
    }
}

/// Run where libopus and libpulse are not installed: both report it at once.
#[test]
#[ignore]
fn missing_libraries_are_reported() {
    let start = Instant::now();
    let error = PacketEncoder::new().err().expect("no libopus");
    eprintln!("encoder: {error}");
    assert!(matches!(error, AudioError::MissingLibrary(_)));
    let error = SystemAudioCapture::try_start(Box::new(|_: &[i16]| {}))
        .err()
        .expect("no libpulse");
    eprintln!("capture: {error}");
    assert!(matches!(error, AudioError::MissingLibrary(_)));
    // The pipeline still works, silently: no encoder, no packets, no panic.
    let pipeline = AudioPipeline::new(true, None);
    pipeline.enable_audio_pipeline();
    assert!(!pipeline.has_encoder());
    pipeline.push_audio_pcm(&[0; 1920], 0);
    pipeline.disable_audio_pipeline();
    assert!(start.elapsed() < Duration::from_secs(1));
}

/// Needs no reachable server: run with `PULSE_SERVER=unix:/nonexistent`.
#[test]
#[ignore]
fn no_server_fails_fast() {
    let start = Instant::now();
    let result = SystemAudioCapture::try_start(Box::new(|_: &[i16]| {}));
    let took = start.elapsed();
    let error = result.err().expect("no server must be an error");
    eprintln!("error after {took:?}: {error}");
    assert!(matches!(error, AudioError::NoServer(_)), "{error:?}");
    assert!(took < Duration::from_secs(3), "{took:?}");
    // The infallible start also returns at once and stops promptly.
    let start = Instant::now();
    let capture = SystemAudioCapture::start(Box::new(|_: &[i16]| {}));
    std::thread::sleep(Duration::from_millis(200));
    capture.stop();
    assert!(start.elapsed() < Duration::from_secs(2));
}

type Captured = Arc<Mutex<Vec<(Vec<u8>, u32)>>>;

/// Needs a server whose default sink plays a 1 kHz tone (at least at the end of the run). Captures `POLTER_AUDIO_SECONDS`
/// (default 3) seconds through the pipeline, checks the tone and, when `POLTER_AUDIO_OUT` is
/// set, writes the packets there as Ogg Opus for an external decoder.
#[test]
#[ignore]
fn captures_the_default_monitor() {
    let seconds: u64 = std::env::var("POLTER_AUDIO_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3);
    let packets: Captured = Arc::default();
    let sink_packets = packets.clone();
    let pipeline = AudioPipeline::new(
        false,
        Some(Box::new(move |data: &[u8], ts: u32| {
            sink_packets.lock().unwrap().push((data.to_vec(), ts));
            0
        })),
    );
    pipeline.enable_audio_pipeline();
    let weak = Arc::downgrade(&pipeline);
    let opened = Instant::now();
    let reads: Arc<Mutex<Vec<(Duration, usize)>>> = Arc::default();
    let reads_in = reads.clone();
    let capture = SystemAudioCapture::try_start(Box::new(move |pcm: &[i16]| {
        reads_in.lock().unwrap().push((opened.elapsed(), pcm.len()));
        if let Some(p) = weak.upgrade() {
            p.push_audio_pcm(pcm, 0);
        }
    }))
    .expect("capture");
    eprintln!("connected in {:?}", opened.elapsed());
    std::thread::sleep(Duration::from_secs(seconds));
    let stopping = Instant::now();
    capture.stop();
    let stop_took = stopping.elapsed();
    assert!(
        stop_took < Duration::from_millis(600),
        "stop took {stop_took:?}"
    );
    let packets = packets.lock().unwrap().clone();
    {
        let reads = reads.lock().unwrap();
        let frames: usize = reads.iter().map(|r| r.1 / 2).sum();
        eprintln!(
            "{} reads, {frames} frames, first at {:?}, last at {:?}",
            reads.len(),
            reads.first().map(|r| r.0),
            reads.last().map(|r| r.0)
        );
        let mut per_second = vec![0usize; seconds as usize + 1];
        for r in reads.iter() {
            per_second[(r.0.as_secs() as usize).min(seconds as usize)] += r.1 / 2;
        }
        eprintln!("frames per second: {per_second:?}");
        // Once flowing, capture keeps real time (the first second includes server start-up,
        // the last one is cut by stop).
        let flowing = per_second.iter().position(|n| *n > 0).unwrap_or(0) + 1;
        let full = &per_second[flowing.min(per_second.len())..per_second.len() - 1];
        // `POLTER_AUDIO_DISRUPTED` marks a run with a planned server outage.
        let disrupted = std::env::var_os("POLTER_AUDIO_DISRUPTED").is_some();
        assert!(
            disrupted || full.iter().all(|n| *n >= 45_600),
            "under real time: {per_second:?}"
        );
    }
    let expected = seconds as usize * 50;
    eprintln!(
        "{} packets (expected about {expected}), stop took {stop_took:?}",
        packets.len()
    );
    let disrupted = std::env::var_os("POLTER_AUDIO_DISRUPTED").is_some();
    assert!(
        disrupted || packets.len() * 2 >= expected,
        "{} packets",
        packets.len()
    );
    // Steps are 960 except after an outage (server restart, sink switch), which moves the
    // clock forward by the time lost.
    let jumps: Vec<u32> = packets
        .windows(2)
        .map(|w| w[1].1.wrapping_sub(w[0].1))
        .filter(|d| *d != 960)
        .collect();
    eprintln!("timestamp jumps: {jumps:?}");
    assert!(
        jumps.iter().all(|d| *d > 960 && *d < 48_000 * 10),
        "{jumps:?}"
    );
    let mut decoder = OpusDecoder::new();
    let pcm: Vec<i16> = packets
        .iter()
        .flat_map(|(p, _)| decoder.decode(p))
        .collect();
    let left: Vec<f64> = pcm
        .iter()
        .step_by(2)
        .map(|v| f64::from(*v) / 32768.0)
        .collect();
    let tail = &left[left.len().saturating_sub(9_600)..];
    let at_1k = goertzel_magnitude(tail, 1000.0, 48_000.0);
    let at_700 = goertzel_magnitude(tail, 700.0, 48_000.0);
    eprintln!("1 kHz {at_1k:.4}, 700 Hz {at_700:.4}");
    assert!(at_1k > 0.01 && at_1k > at_700 * 10.0);
    if let Ok(path) = std::env::var("POLTER_AUDIO_OUT") {
        std::fs::write(&path, ogg_opus(&packets)).expect("write ogg");
    }
}

/// Wraps Opus packets in a minimal Ogg Opus stream (RFC 7845), one packet per page.
fn ogg_opus(packets: &[(Vec<u8>, u32)]) -> Vec<u8> {
    let mut head = b"OpusHead".to_vec();
    head.extend_from_slice(&[1, 2]);
    head.extend_from_slice(&312u16.to_le_bytes()); // pre-skip
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&0u16.to_le_bytes());
    head.push(0);
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&4u32.to_le_bytes());
    tags.extend_from_slice(b"test");
    tags.extend_from_slice(&0u32.to_le_bytes());
    let mut out = Vec::new();
    let mut seq = 0u32;
    let mut page = |out: &mut Vec<u8>, data: &[u8], granule: u64, flags: u8| {
        let mut p = b"OggS".to_vec();
        p.push(0);
        p.push(flags);
        p.extend_from_slice(&granule.to_le_bytes());
        p.extend_from_slice(&0x504f_4c54u32.to_le_bytes());
        p.extend_from_slice(&seq.to_le_bytes());
        p.extend_from_slice(&0u32.to_le_bytes());
        let mut lacing: Vec<u8> = vec![255; data.len() / 255];
        lacing.push((data.len() % 255) as u8);
        p.push(lacing.len() as u8);
        p.extend_from_slice(&lacing);
        p.extend_from_slice(data);
        let crc = ogg_crc(&p);
        p[22..26].copy_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&p);
        seq += 1;
    };
    page(&mut out, &head, 0, 2);
    page(&mut out, &tags, 0, 0);
    for (i, (packet, _)) in packets.iter().enumerate() {
        let last = i + 1 == packets.len();
        page(
            &mut out,
            packet,
            (i as u64 + 1) * 960,
            if last { 4 } else { 0 },
        );
    }
    out
}

fn ogg_crc(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for byte in data {
        crc ^= u32::from(*byte) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04c1_1db7
            } else {
                crc << 1
            };
        }
    }
    crc
}
