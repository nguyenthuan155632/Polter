use super::*;

/// Lowercase hex to bytes.
fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

/// A reader fed with the parameter sets `sets`.
fn reader(hevc: bool, sets: &[&str]) -> SliceQpReader {
    let mut reader = SliceQpReader::new();
    for set in sets {
        reader.parameter_set(hevc, &hex(set));
    }
    reader
}

/// VideoToolbox H.264 High, low-latency rate control (encode bench, drag scene, 1920×1080).
const VT_AVC_SPS: &str = "27640034ac13141001e0089f966a0202020f08042108";
const VT_AVC_PPS: &str = "28ee3cb0";
/// VideoToolbox HEVC Main, low-latency rate control (encode bench, drag scene, 1920×1080).
const VT_HEVC_SPS: &str = "420103016000000300b000000300000300780000a003c0801107cb881bb9148cb9f84f42fa86f54a6a02020207f08041";
const VT_HEVC_PPS: &str = "4401c072f05b24";
/// x264 with B-frames, weighted prediction and four slices per frame.
const X264_SPS: &str = "6764001eacd940a02ff970110000030001000003003c0f162d96";
const X264_PPS: &str = "68e938f2c8b0";
/// x265 with B-frames, weighted prediction and three slices per frame.
const X265_SPS: &str =
    "42010101600000030090000003000003003fa00502016965959a4932bc05a020000003002000000303c1";
const X265_PPS: &str = "4401c172b64240";

/// Slice headers (the first 40 bytes of the slice) and their QP as ffmpeg's `trace_headers`
/// reads them.
#[test]
fn reads_real_h264_slices() {
    let vt = reader(false, &[VT_AVC_SPS, VT_AVC_PPS]);
    let cases = [
        (
            "25b800400093ffd287a6ec7fe0a8b2e7d1fda4d14896d8e3dca8139dea0611160007476e8c495309",
            28,
        ),
        (
            "21e002001256758aff0099426b5c3a8c3d64645b949a863788f9d134201c53ae56529eb3629be83e",
            31,
        ),
        (
            "21e0c806410affcf1edb5cc71e448d42d4950e37d6fd75eebb53cbeff7da53dcc7c5eb15b1fc968a",
            16,
        ),
    ];
    for (slice, qp) in cases {
        assert_eq!(vt.slice(false, &hex(slice)), Some(qp), "{slice}");
    }
    let x264 = reader(false, &[X264_SPS, X264_PPS]);
    let cases = [
        (
            "658884017fd4576d7dda781513696a55bdaef8c8e59abd5409be08500608da0db08ce29d31d10e4a",
            24,
        ),
        (
            "4101e27905e215ff0f37287d78e4a2f95febcdc40096f1337bdc5fe2c031f86c788fd7cfcdb054b0",
            13,
        ),
        (
            "4100f09e4178857f02edfffd7a7f2ab373e007c971648778f83a7497cdb4007b8263d985b2199e0e",
            13,
        ),
    ];
    for (slice, qp) in cases {
        assert_eq!(x264.slice(false, &hex(slice)), Some(qp), "{slice}");
    }
}

#[test]
fn reads_real_hevc_slices() {
    let vt = reader(true, &[VT_HEVC_SPS, VT_HEVC_PPS]);
    let cases = [
        (
            "2801af258221c115034e14b072c0e4030824b83ac0c886221a2832a0db08880e90464bed35d98d53",
            28,
        ),
        (
            "0201d0018620ab044241005028300a060480c060701808040b01009965a4e0b578690da48fc890c0",
            31,
        ),
        (
            "0201d0640dea03018815b04424883d1fc8cd63f31930cc592b95cb4702d960be5a2df348840158e8",
            16,
        ),
    ];
    for (slice, qp) in cases {
        assert_eq!(vt.slice(true, &hex(slice)), Some(qp), "{slice}");
    }
    let x265 = reader(true, &[X265_SPS, X265_PPS]);
    let cases = [
        (
            "2801af0821793e63fb4d7681acf150b27f90cb9a615311ab52b4288c4802f267288a42823315f4ca",
            34,
        ),
        (
            "0001548092fe04306144223e2c925586e8000027b6de394d77970002c2a7afd1f44d02cf2ef6ed2e",
            36,
        ),
        (
            "0001688092fe043061442e12c02c925b116e63b63d8ac76633eae28f491a3d83558a8d4f551c2680",
            36,
        ),
        (
            "0201d029dd7d443061042f25c060e1a63412dc06d25107e5a381f50d8c8a3552a2bf8a5c43f2429a",
            34,
        ),
    ];
    for (slice, qp) in cases {
        assert_eq!(x265.slice(true, &hex(slice)), Some(qp), "{slice}");
    }
}

/// A frame as the encoder hands it over: 4-byte length-prefixed NAL units.
fn length_prefixed(units: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for unit in units {
        out.extend_from_slice(&(unit.len() as u32).to_be_bytes());
        out.extend_from_slice(unit);
    }
    out
}

#[test]
fn reads_the_first_slice_of_a_length_prefixed_frame() {
    let mut vt = reader(true, &[VT_HEVC_SPS, VT_HEVC_PPS]);
    let sei = hex("4e01050100");
    let frame = length_prefixed(&[
        sei,
        hex("0201d0018620ab044241005028300a060480c060701808040b01009965a4e0b578690da48fc890c0"),
    ]);
    assert_eq!(vt.frame_length_prefixed(true, &frame), Some(31));
    // A length running past the end reads nothing.
    let mut cut = frame.clone();
    cut.truncate(frame.len() - 1);
    cut[3] = 0xff;
    assert_eq!(vt.frame_length_prefixed(true, &cut), None);
}

#[test]
fn takes_in_band_parameter_sets() {
    let mut fresh = SliceQpReader::new();
    let frame = length_prefixed(&[
        hex(VT_AVC_SPS),
        hex(VT_AVC_PPS),
        hex("25b800400093ffd287a6ec7fe0a8b2e7d1fda4d14896d8e3dca8139dea0611160007476e8c495309"),
    ]);
    assert_eq!(fresh.frame_length_prefixed(false, &frame), Some(28));
}

#[test]
fn reads_nothing_without_parameter_sets_or_against_the_wrong_codec() {
    let slice =
        hex("21e002001256758aff0099426b5c3a8c3d64645b949a863788f9d134201c53ae56529eb3629be83e");
    assert_eq!(SliceQpReader::new().slice(false, &slice), None);
    let only_sps = reader(false, &[VT_AVC_SPS]);
    assert_eq!(only_sps.slice(false, &slice), None);
    let hevc = reader(true, &[VT_HEVC_SPS, VT_HEVC_PPS]);
    assert_eq!(hevc.slice(true, &slice), None);
}

#[test]
fn an_unreadable_parameter_set_drops_the_one_in_force() {
    let mut vt = reader(false, &[VT_AVC_SPS, VT_AVC_PPS]);
    let slice =
        hex("21e002001256758aff0099426b5c3a8c3d64645b949a863788f9d134201c53ae56529eb3629be83e");
    assert_eq!(vt.slice(false, &slice), Some(31));
    vt.parameter_set(false, &hex("28"));
    assert_eq!(vt.slice(false, &slice), None);
}

#[test]
fn removes_emulation_prevention_bytes() {
    let mut bits = Bits::new(&[0x00, 0x00, 0x03, 0x01, 0xff]);
    assert_eq!(bits.bits(24), Some(1));
    assert_eq!(bits.bits(8), Some(0xff));
    assert_eq!(bits.bit(), None);
}

#[test]
fn reads_exp_golomb_codes() {
    // 1 | 010 | 011 | 00100 | 00101 -> ue 0, 1, 2, 3, 4
    let mut bits = Bits::new(&[0b1010_0110, 0b0100_0010, 0b1000_0000]);
    assert_eq!(
        (0..5).map(|_| bits.ue().unwrap()).collect::<Vec<_>>(),
        [0, 1, 2, 3, 4]
    );
    // se: 1 -> 0, 010 -> 1, 011 -> -1, 00100 -> 2, 00101 -> -2
    let mut bits = Bits::new(&[0b1010_0110, 0b0100_0010, 0b1000_0000]);
    assert_eq!(
        (0..5).map(|_| bits.se().unwrap()).collect::<Vec<_>>(),
        [0, 1, -1, 2, -2]
    );
    // 32 leading zeros is no code.
    assert_eq!(Bits::new(&[0, 0, 0, 0, 0xff]).ue(), None);
    assert_eq!(ceil_log2(1), 0);
    assert_eq!(ceil_log2(2), 1);
    assert_eq!(ceil_log2(510), 9);
    assert_eq!(ceil_log2(512), 9);
    assert_eq!(ceil_log2(513), 10);
}

#[test]
fn keeps_qp_in_range() {
    assert_eq!(slice_qp(0, 25, 8), Some(51));
    assert_eq!(slice_qp(0, 26, 8), None);
    assert_eq!(slice_qp(0, -26, 8), Some(0));
    assert_eq!(slice_qp(0, -27, 8), None);
    assert_eq!(slice_qp(0, -38, 10), Some(-12));
    assert_eq!(slice_qp(0, -39, 10), None);
}

/// Small deterministic generator for the fuzz-style tests.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u8 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 56) as u8
    }
}

#[test]
fn truncated_input_reads_nothing_or_the_right_qp_and_never_panics() {
    let cases: [(bool, &[&str], &str, i32); 2] = [
        (
            false,
            &[VT_AVC_SPS, VT_AVC_PPS],
            "25b800400093ffd287a6ec7fe0a8b2e7d1fda4d14896d8e3dca8139dea0611160007476e8c495309",
            28,
        ),
        (
            true,
            &[X265_SPS, X265_PPS],
            "0001548092fe04306144223e2c925586e8000027b6de394d77970002c2a7afd1f44d02cf2ef6ed2e",
            36,
        ),
    ];
    for (hevc, sets, slice, qp) in cases {
        let full = reader(hevc, sets);
        let slice = hex(slice);
        for len in 0..slice.len() {
            let got = full.slice(hevc, &slice[..len]);
            assert!(got.is_none() || got == Some(qp), "{len}: {got:?}");
        }
        for set in sets {
            let set = hex(set);
            for len in 0..set.len() {
                let mut cut = SliceQpReader::new();
                for other in sets {
                    cut.parameter_set(hevc, &hex(other));
                }
                cut.parameter_set(hevc, &set[..len]);
                let _ = cut.slice(hevc, &slice);
            }
        }
    }
}

#[test]
fn random_input_never_panics() {
    let mut rng = Lcg(7);
    let sets = [
        (false, reader(false, &[VT_AVC_SPS, VT_AVC_PPS])),
        (true, reader(true, &[VT_HEVC_SPS, VT_HEVC_PPS])),
        (true, reader(true, &[X265_SPS, X265_PPS])),
    ];
    for round in 0..20_000 {
        let len = usize::from(rng.next() % 64);
        let mut bytes: Vec<u8> = (0..len).map(|_| rng.next()).collect();
        // Keep many of them looking like slices or parameter sets.
        if let Some(first) = bytes.first_mut() {
            *first = match round % 6 {
                0 => 0x65,
                1 => 0x41,
                2 => 0x67,
                3 => 0x02,
                4 => 0x42,
                _ => *first,
            };
        }
        for (hevc, reader) in &sets {
            let mut reader = reader.clone();
            if let Some(qp) = reader.slice(*hevc, &bytes) {
                assert!((-12..=51).contains(&qp));
            }
            reader.parameter_set(*hevc, &bytes);
            let _ = reader.slice(*hevc, &bytes);
            let _ = reader.frame_length_prefixed(*hevc, &bytes);
        }
    }
}

#[test]
fn splits_annex_b_streams() {
    let stream = hex("0000000167aa0000000168bb000001650102000000");
    assert_eq!(
        annex_b_units(&stream),
        [
            &[0x67, 0xaa][..],
            &[0x68, 0xbb][..],
            &[0x65, 0x01, 0x02][..]
        ]
    );
    assert!(annex_b_units(&[]).is_empty());
}
