//! Platform-independent tests: packet framing, encoder output and pipeline timing, run
//! against the real platform encoder. Each platform module provides `OpusDecoder`.

use std::sync::{Arc, Mutex};

use crate::sys::tests::OpusDecoder;
use crate::*;

// ---------------------------------------------------------------------------------------------
// Helpers

/// 48 kHz stereo generator: 440 Hz left, 660 Hz right, amplitude 12000 (10 ms chunks).
pub(crate) struct SyntheticAudioGenerator {
    sample_index: u64,
}

impl SyntheticAudioGenerator {
    const FRAMES_PER_CHUNK: usize = 480;

    pub(crate) fn new() -> Self {
        Self { sample_index: 0 }
    }

    pub(crate) fn fill_10ms_chunk(&mut self, pcm: &mut Vec<i16>) {
        let needed = Self::FRAMES_PER_CHUNK * 2;
        if pcm.len() != needed {
            *pcm = vec![0; needed];
        }
        let left_omega = 2.0 * std::f64::consts::PI * 440.0 / 48_000.0;
        let right_omega = 2.0 * std::f64::consts::PI * 660.0 / 48_000.0;
        for i in 0..Self::FRAMES_PER_CHUNK {
            let t = self.sample_index as f64;
            pcm[i * 2] = ((left_omega * t).sin() * 12_000.0) as i16;
            pcm[i * 2 + 1] = ((right_omega * t).sin() * 12_000.0) as i16;
            self.sample_index = self.sample_index.wrapping_add(1);
        }
    }
}

/// Hann-windowed Goertzel magnitude, normalised by the window length.
pub(crate) fn goertzel_magnitude(samples: &[f64], frequency: f64, sample_rate: f64) -> f64 {
    let n = samples.len();
    if n < 256 {
        return 0.0;
    }
    let omega = 2.0 * std::f64::consts::PI * frequency / sample_rate;
    let coeff = 2.0 * omega.cos();
    let inv_nm1 = 1.0 / (n - 1) as f64;
    let (mut s1, mut s2) = (0.0, 0.0);
    for (i, s) in samples.iter().enumerate() {
        let w = 0.5 * (1.0 - (2.0 * std::f64::consts::PI * i as f64 * inv_nm1).cos());
        let s0 = s * w + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
    power.max(0.0).sqrt() / n as f64
}

/// Frame duration in microseconds of one Opus frame, from the TOC config (RFC 6716 3.1).
pub(crate) fn opus_frame_duration_us(toc: u8) -> u32 {
    let config = toc >> 3;
    match config {
        0..=11 => [10_000, 20_000, 40_000, 60_000][(config % 4) as usize],
        12..=15 => [10_000, 20_000][(config % 2) as usize],
        _ => [2_500, 5_000, 10_000, 20_000][(config % 4) as usize],
    }
}

/// Total duration in microseconds of an Opus packet (frame duration x frame count).
pub(crate) fn opus_packet_duration_us(packet: &[u8]) -> u32 {
    let toc = packet[0];
    let frames = match toc & 0x03 {
        0 => 1,
        1 | 2 => 2,
        _ => u32::from(packet[1] & 0x3F),
    };
    opus_frame_duration_us(toc) * frames
}

pub(crate) fn encode_generated(seconds: usize) -> Vec<Vec<u8>> {
    let mut encoder = PacketEncoder::new().expect("encoder");
    let mut gen = SyntheticAudioGenerator::new();
    let mut pcm = Vec::new();
    let mut packets = Vec::new();
    for _ in 0..seconds * 100 {
        gen.fill_10ms_chunk(&mut pcm);
        encoder.feed(&pcm, |p| packets.push(p.to_vec()));
    }
    packets
}

pub(crate) type Sent = Arc<Mutex<Vec<(usize, u32)>>>;

pub(crate) fn recording_sink() -> (Sent, Box<dyn OpusPacketSink>) {
    let sent: Sent = Arc::new(Mutex::new(Vec::new()));
    let s = sent.clone();
    let sink = move |data: &[u8], ts: u32| -> i32 {
        s.lock().unwrap().push((data.len(), ts));
        0
    };
    (sent, Box::new(sink))
}

pub(crate) fn chunk() -> Vec<i16> {
    let mut gen = SyntheticAudioGenerator::new();
    let mut pcm = Vec::new();
    gen.fill_10ms_chunk(&mut pcm);
    pcm
}

pub(crate) const MS: u64 = 1_000_000;

/// Pushes 20 ms of the generated tone at `instant_ns`; returns the RTP timestamps sent by this push.
pub(crate) fn push_20ms(
    pipeline: &AudioPipeline,
    gen: &mut SyntheticAudioGenerator,
    sent: &Sent,
    instant_ns: u64,
) -> Vec<u32> {
    let before = sent.lock().unwrap().len();
    let (mut a, mut b) = (Vec::new(), Vec::new());
    gen.fill_10ms_chunk(&mut a);
    gen.fill_10ms_chunk(&mut b);
    let pcm: Vec<i16> = a.iter().chain(&b).copied().collect();
    pipeline.push_audio_pcm_at(&pcm, instant_ns);
    sent.lock().unwrap()[before..].iter().map(|s| s.1).collect()
}

#[test]
fn opus_settings() {
    assert_eq!(PACKET_FRAMES, 960);
    assert_eq!(CHANNELS, 2);
    assert_eq!(RATE_HZ, 48_000.0);
    assert_eq!(OPUS_BPS, 128_000);
    assert_eq!(OUTPUT_BUFFER_SIZE, 1275);
}

#[test]
fn samples_48k_conversion() {
    assert_eq!(ticks_48k(0), 0);
    assert_eq!(ticks_48k(MS), 48);
    assert_eq!(ticks_48k(20 * MS), 960);
    assert_eq!(ticks_48k(1_000_000_000), 48_000);
    assert_eq!(ticks_48k(20_833), 0);
    assert_eq!(ticks_48k(20_834), 1);
    assert_eq!(ticks_48k(100 * MS + 999_999), 4_847);
    // Truncated to 32 bits like UInt32(truncatingIfNeeded:): 4294967280 + 21 = 2^32 + 5.
    assert_eq!(ticks_48k(89_478_485 * MS), 4_294_967_280);
    assert_eq!(ticks_48k(89_478_485 * MS + 437_500), 5);
    assert_eq!(ticks_48k(u64::MAX), {
        let whole = (u64::MAX / MS).wrapping_mul(48);
        whole.wrapping_add((u64::MAX % MS) * 48 / MS) as u32
    });
}

// ---------------------------------------------------------------------------------------------
// Real AudioToolbox encoding and decoding

#[test]
fn encodes_one_packet_per_960_frames() {
    let packets = encode_generated(1);
    // 50 full frames go in and 50 packets come out: the output buffer holds the largest Opus
    // packet, so the start-up packet (over 600 bytes) is not held back.
    assert_eq!(packets.len(), 50);
    for p in &packets {
        assert!(
            !p.is_empty() && p.len() <= OUTPUT_BUFFER_SIZE,
            "size {}",
            p.len()
        );
        assert_eq!(opus_packet_duration_us(p), 20_000);
        // Stereo flag of the TOC byte.
        assert_eq!(p[0] & 0x04, 0x04);
    }
    // 128 kbps over 20 ms is 320 bytes; a pure two-tone signal needs about that or less.
    let total: usize = packets.iter().map(Vec::len).sum();
    let avg = total / packets.len();
    assert!((150..=400).contains(&avg), "average packet size {avg}");
}

#[test]
fn every_call_after_startup_yields_one_packet() {
    let mut encoder = PacketEncoder::new().expect("encoder");
    let mut gen = SyntheticAudioGenerator::new();
    let (mut a, mut b) = (Vec::new(), Vec::new());
    let mut per_call = Vec::new();
    for _ in 0..50 {
        gen.fill_10ms_chunk(&mut a);
        gen.fill_10ms_chunk(&mut b);
        let pcm: Vec<i16> = a.iter().chain(&b).copied().collect();
        let mut n = 0;
        encoder.feed(&pcm, |_| n += 1);
        per_call.push(n);
    }
    let first_emitting = per_call.iter().position(|n| *n == 1).expect("a packet");
    assert!(first_emitting <= 5, "{per_call:?}");
    assert!(
        per_call[first_emitting..].iter().all(|n| *n == 1),
        "{per_call:?}"
    );
}

#[test]
fn packets_never_exceed_the_output_buffer() {
    // Broadband input (pseudo-random noise at full scale) asks for large packets.
    let mut encoder = PacketEncoder::new().expect("encoder");
    let mut seed: u32 = 0x1234_5678;
    let mut packets = Vec::new();
    for _ in 0..100 {
        let pcm: Vec<i16> = (0..960)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 16) as i16
            })
            .collect();
        encoder.feed(&pcm, |p| packets.push(p.len()));
    }
    assert!(packets.len() <= 50);
    assert!(packets.iter().all(|n| *n > 0 && *n <= OUTPUT_BUFFER_SIZE));
}

#[test]
fn partial_frames_are_accumulated_across_calls() {
    let mut encoder = PacketEncoder::new().expect("encoder");
    let mut count = 0;
    let pcm = vec![0i16; 959 * 2];
    encoder.feed(&pcm, |_| count += 1);
    assert_eq!(count, 0);
    // An odd trailing sample is ignored (frames = len / 2).
    encoder.feed(&[0, 0, 7], |_| count += 1);
    assert_eq!(count, 1);
    encoder.feed(&[], |_| count += 1);
    encoder.feed(&[1], |_| count += 1);
    assert_eq!(count, 1);
    // One push spanning three packets.
    let pcm = vec![0i16; 960 * 3 * 2];
    encoder.feed(&pcm, |_| count += 1);
    assert_eq!(count, 4);
}

#[test]
fn decoded_packets_carry_the_tones() {
    let packets = encode_generated(1);
    let mut decoder = OpusDecoder::new();
    let mut pcm = Vec::new();
    for p in &packets {
        let frames = decoder.decode(p);
        assert!(frames.len() <= 960 * 2, "decoded {} samples", frames.len());
        pcm.extend_from_slice(&frames);
    }
    // Encoder plus decoder priming can hold back at most a few packets' worth of audio.
    let frames = pcm.len() / 2;
    assert!(frames >= 960 * 45, "decoded {frames} frames");
    // Analyse the last 9600 frames (200 ms), as the receiver-side check does.
    let window = 9_600.min(frames);
    let start = frames - window;
    let scale = 1.0 / 32768.0;
    let left: Vec<f64> = (start..frames)
        .map(|i| f64::from(pcm[i * 2]) * scale)
        .collect();
    let right: Vec<f64> = (start..frames)
        .map(|i| f64::from(pcm[i * 2 + 1]) * scale)
        .collect();
    let rms = |s: &[f64]| (s.iter().map(|v| v * v).sum::<f64>() / s.len() as f64).sqrt();
    assert!(
        rms(&left) > 0.1 && rms(&right) > 0.1,
        "decoded audio is silent"
    );
    let l440 = goertzel_magnitude(&left, 440.0, 48_000.0);
    let l660 = goertzel_magnitude(&left, 660.0, 48_000.0);
    let l1000 = goertzel_magnitude(&left, 1000.0, 48_000.0);
    let r440 = goertzel_magnitude(&right, 440.0, 48_000.0);
    let r660 = goertzel_magnitude(&right, 660.0, 48_000.0);
    let r1000 = goertzel_magnitude(&right, 1000.0, 48_000.0);
    let tones_separated = l440 > l660 * 2.0 && r660 > r440 * 2.0;
    let has_valid_tone =
        tones_separated && l440 > 0.02_f64.max(l1000 * 5.0) && r660 > 0.02_f64.max(r1000 * 5.0);
    assert!(
        has_valid_tone,
        "L440={l440} L660={l660} L1000={l1000} R440={r440} R660={r660} R1000={r1000}"
    );
}

// ---------------------------------------------------------------------------------------------
// Pipeline timing

#[test]
fn pipeline_timestamps_advance_by_960_per_packet() {
    let (sent, sink) = recording_sink();
    let pipeline = AudioPipeline::new(false, Some(sink));
    pipeline.enable_encoder_at(5 * MS);
    let mut gen = SyntheticAudioGenerator::new();
    let mut pcm = Vec::new();
    let t0 = 1_000 * MS;
    for i in 0..100u64 {
        gen.fill_10ms_chunk(&mut pcm);
        pipeline.push_audio_pcm_at(&pcm, t0 + i * 10 * MS);
    }
    let sent = sent.lock().unwrap().clone();
    assert!(sent.len() >= 45, "{} packets", sent.len());
    for (i, (len, ts)) in sent.iter().enumerate() {
        assert!(*len > 0 && *len <= OUTPUT_BUFFER_SIZE);
        assert_eq!(*ts, i as u32 * 960);
    }
    assert_eq!(pipeline.rtp_clock(), sent.len() as u32 * 960);
}

#[test]
fn pipeline_gap_over_100ms_advances_timestamp() {
    let (sent, sink) = recording_sink();
    let pipeline = AudioPipeline::new(false, Some(sink));
    pipeline.enable_encoder_at(0);
    let mut gen = SyntheticAudioGenerator::new();
    for k in 1..=50u64 {
        push_20ms(&pipeline, &mut gen, &sent, k * 20 * MS);
    }
    let last = sent.lock().unwrap().last().expect("packets").1;
    // Exactly 100 ms after the last packet: not over the threshold, no jump.
    assert_eq!(
        push_20ms(&pipeline, &mut gen, &sent, 1_100 * MS),
        [last + 960]
    );
    // 500 ms + 1 ns after the last packet: advanced by the elapsed 48 kHz ticks.
    let resume = 1_600 * MS + 1;
    let jump = ticks_48k(resume - 1_100 * MS);
    assert_eq!(jump, 24_000);
    assert_eq!(
        push_20ms(&pipeline, &mut gen, &sent, resume),
        [last + 1_920 + jump]
    );
    // Normal cadence again.
    assert_eq!(
        push_20ms(&pipeline, &mut gen, &sent, resume + 20 * MS),
        [last + 2_880 + jump]
    );
    // A clock that went backwards (or equal) never moves the timestamp.
    assert_eq!(
        push_20ms(&pipeline, &mut gen, &sent, resume),
        [last + 3_840 + jump]
    );
}

#[test]
fn pipeline_drops_without_sink_or_encoder() {
    let pipeline = AudioPipeline::new(false, None);
    pipeline.enable_encoder_at(0);
    let pcm = chunk();
    for i in 0..10 {
        pipeline.push_audio_pcm_at(&pcm, i * 10 * MS);
    }
    assert_eq!(pipeline.rtp_clock(), 0);

    let (sent, sink) = recording_sink();
    let pipeline = AudioPipeline::new(false, Some(sink));
    for i in 0..10 {
        pipeline.push_audio_pcm_at(&pcm, i * 10 * MS);
    }
    assert!(sent.lock().unwrap().is_empty());
    assert!(!pipeline.has_encoder());

    pipeline.enable_encoder_at(0);
    pipeline.set_sink(None);
    pipeline.push_audio_pcm_at(&pcm, MS);
    pipeline.push_audio_pcm_at(&pcm, 2 * MS);
    assert!(sent.lock().unwrap().is_empty());
}

#[test]
fn late_enable_and_reenable_keep_timestamps_continuous() {
    let (sent, sink) = recording_sink();
    let pipeline = AudioPipeline::new(false, Some(sink));
    assert!(!pipeline.has_audio());
    pipeline.enable_audio_pipeline();
    assert!(pipeline.has_audio());
    assert!(pipeline.has_encoder());
    let mut gen = SyntheticAudioGenerator::new();
    for k in 1..=10u64 {
        push_20ms(&pipeline, &mut gen, &sent, k * 20 * MS);
    }
    let n1 = sent.lock().unwrap().len() as u32;
    assert!(n1 >= 5);
    assert_eq!(pipeline.rtp_clock(), n1 * 960);

    // Renegotiated without audio: encoder dropped.
    pipeline.disable_audio_pipeline();
    assert!(!pipeline.has_audio());
    assert!(!pipeline.has_encoder());
    push_20ms(&pipeline, &mut gen, &sent, 220 * MS);
    assert_eq!(sent.lock().unwrap().len() as u32, n1);

    // Re-enabled 2 s after the last packet (at 200 ms): advanced by the elapsed time.
    pipeline.enable_encoder_at(2_200 * MS);
    assert_eq!(pipeline.rtp_clock(), n1 * 960 + 96_000);
    // Enabling again while an encoder exists changes nothing.
    pipeline.enable_encoder_at(5_000 * MS);
    assert_eq!(pipeline.rtp_clock(), n1 * 960 + 96_000);
    for k in 1..=10u64 {
        push_20ms(&pipeline, &mut gen, &sent, 2_200 * MS + k * 20 * MS);
    }
    let sent = sent.lock().unwrap().clone();
    assert!(sent.len() as u32 > n1);
    for (i, (_, ts)) in sent[n1 as usize..].iter().enumerate() {
        assert_eq!(*ts, n1 * 960 + 96_000 + i as u32 * 960);
    }
}

#[test]
fn first_enable_does_not_touch_timestamp() {
    let pipeline = AudioPipeline::new(false, None);
    pipeline.enable_encoder_at(123_456 * MS);
    assert_eq!(pipeline.rtp_clock(), 0);
}

#[test]
fn uptime_is_monotonic() {
    let a = uptime_ns();
    let b = uptime_ns();
    assert!(a > 0 && b >= a);
}
