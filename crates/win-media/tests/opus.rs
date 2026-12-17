//! The Opus path end to end (Windows only, where libopus is built): packet sizes, bit rate,
//! and the signal coming back through the decoder. With `POLTER_OPUS_OUT=<dir>` set, the packets are also written as an
//! Ogg Opus file there, for an independent decoder (ffmpeg) to check.
#![cfg(target_os = "windows")]

use polter_win_media::audio::{OpusDecoder, PacketEncoder, OUTPUT_BUFFER_SIZE, PACKET_FRAMES};

/// Interleaved stereo test signal: a different tone mix in each channel, `seconds` long.
fn signal(seconds: usize) -> Vec<i16> {
    let tone = |i: usize, hz: f64| (i as f64 * 2.0 * std::f64::consts::PI * hz / 48_000.0).sin();
    (0..48_000 * seconds)
        .flat_map(|i| {
            let l =
                9_000.0 * tone(i, 440.0) + 4_000.0 * tone(i, 1_760.0) + 1_500.0 * tone(i, 7_040.0);
            let r = 12_000.0 * tone(i, 1_000.0) + 2_000.0 * tone(i, 5_000.0);
            [l as i16, r as i16]
        })
        .collect()
}

fn encode(pcm: &[i16]) -> Vec<Vec<u8>> {
    let mut enc = PacketEncoder::new().unwrap();
    let mut packets = Vec::new();
    // Uneven chunks, as capture delivers them.
    for chunk in pcm.chunks(441 * 2) {
        enc.feed(chunk, |p| packets.push(p.to_vec()));
    }
    assert_eq!(enc.failures(), 0);
    packets
}

/// SNR in dB of `decoded` against `pcm`, at the codec delay that fits best.
fn snr_db(pcm: &[i16], decoded: &[i16]) -> (f64, usize) {
    let steady = 9_600..pcm.len() - 19_200;
    let measure = |delay: usize| {
        let (mut sig, mut noise) = (0f64, 0f64);
        for i in steady.clone() {
            let a = f64::from(pcm[i]);
            let b = f64::from(decoded[i + delay * 2]);
            sig += a * a;
            noise += (a - b) * (a - b);
        }
        10.0 * (sig / noise.max(1.0)).log10()
    };
    (0..1_000)
        .map(|d| (measure(d), d))
        .fold((f64::MIN, 0), |best, x| if x.0 > best.0 { x } else { best })
}

#[test]
fn packets_fit_and_the_signal_comes_back() {
    let pcm = signal(3);
    let packets = encode(&pcm);
    assert_eq!(packets.len(), 150);
    assert!(packets
        .iter()
        .all(|p| !p.is_empty() && p.len() <= OUTPUT_BUFFER_SIZE));
    // TOC byte: CELT-only full band (configs 28..=31), 20 ms (config 31), stereo flag set.
    assert!(
        packets.iter().all(|p| p[0] >> 3 == 31 && p[0] & 0x04 != 0),
        "toc {:#04x}",
        packets[0][0]
    );
    let bytes: usize = packets.iter().map(|p| p.len()).sum();
    let kbps = bytes as f64 * 8.0 / 3.0 / 1000.0;
    let largest = packets.iter().map(|p| p.len()).max().unwrap();
    eprintln!(
        "{} packets, {kbps:.1} kbps average, largest {largest} B",
        packets.len()
    );
    assert!((100.0..=160.0).contains(&kbps), "{kbps}");

    let mut dec = OpusDecoder::new().unwrap();
    let mut decoded = Vec::new();
    for p in &packets {
        let pcm = dec.decode(p).unwrap();
        assert_eq!(pcm.len(), PACKET_FRAMES * 2);
        decoded.extend(pcm);
    }
    let (snr, delay) = snr_db(&pcm, &decoded);
    eprintln!("round trip SNR {snr:.1} dB at a delay of {delay} samples");
    assert!(snr > 25.0, "{snr}");
    assert!(delay <= 480, "codec delay {delay}");

    if let Some(dir) = std::env::var_os("POLTER_OPUS_OUT") {
        let dir = std::path::PathBuf::from(dir);
        std::fs::write(dir.join("ours.opus"), ogg_opus(&packets, delay as u16)).unwrap();
        let raw: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
        std::fs::write(dir.join("source.s16"), raw).unwrap();
    }
}

#[test]
fn silence_stays_small() {
    // 2 s of stereo silence.
    let packets = encode(&vec![0i16; 48_000 * 2 * 2]);
    assert_eq!(packets.len(), 100);
    let largest = packets.iter().map(|p| p.len()).max().unwrap();
    eprintln!("silence: largest packet {largest} B");
    assert!(largest <= 16, "{largest}");
}

#[test]
fn decoder_refuses_garbage_without_panicking() {
    let mut dec = OpusDecoder::new().unwrap();
    for junk in [&[0xffu8; 3][..], &[0x00], &[0xfc, 0xff, 0xff, 0xff, 0xff]] {
        let _ = dec.decode(junk);
    }
}

fn crc32_ogg(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &b in data {
        crc ^= u32::from(b) << 24;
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

fn ogg_page(out: &mut Vec<u8>, flags: u8, granule: u64, seq: u32, packets: &[&[u8]]) {
    let mut lacing = Vec::new();
    for p in packets {
        let mut n = p.len();
        while n >= 255 {
            lacing.push(255u8);
            n -= 255;
        }
        lacing.push(n as u8);
    }
    let start = out.len();
    out.extend_from_slice(b"OggS");
    out.push(0);
    out.push(flags);
    out.extend_from_slice(&granule.to_le_bytes());
    out.extend_from_slice(&0x504f_4c54u32.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.push(lacing.len() as u8);
    out.extend_from_slice(&lacing);
    for p in packets {
        out.extend_from_slice(p);
    }
    let crc = crc32_ogg(&out[start..]);
    out[start + 22..start + 26].copy_from_slice(&crc.to_le_bytes());
}

fn ogg_opus(packets: &[Vec<u8>], pre_skip: u16) -> Vec<u8> {
    let mut head = b"OpusHead".to_vec();
    head.extend_from_slice(&[1, 2]);
    head.extend_from_slice(&pre_skip.to_le_bytes());
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&[0, 0, 0]);
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&4u32.to_le_bytes());
    tags.extend_from_slice(b"test");
    tags.extend_from_slice(&0u32.to_le_bytes());
    let mut out = Vec::new();
    ogg_page(&mut out, 2, 0, 0, &[&head]);
    ogg_page(&mut out, 0, 0, 1, &[&tags]);
    let mut granule = 0u64;
    for (i, p) in packets.iter().enumerate() {
        granule += 960;
        let last = i + 1 == packets.len();
        ogg_page(
            &mut out,
            if last { 4 } else { 0 },
            granule,
            2 + i as u32,
            &[p],
        );
    }
    out
}
