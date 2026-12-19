//! RED encapsulation and the ULPFEC encoder, checked against the reference decoder in
//! `support/ulpfec_decoder.rs`: random frames and random loss patterns within the protection
//! capacity are recovered byte for byte, plus header fields and fixed wire digests.

#[path = "support/ulpfec_decoder.rs"]
mod ulpfec_decoder;

use std::collections::BTreeMap;

use polter_rtp::*;
use ulpfec_decoder::{read_protection, recover_all, FecPacket};

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

fn fnv(mut h: u64, p: &[u8]) -> u64 {
    for &b in p {
        h ^= b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

struct Lcg(u32);

impl Lcg {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(1_103_515_245).wrapping_add(12345);
        self.0 >> 8
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() as usize) % n
    }

    fn byte(&mut self) -> u8 {
        (self.next() >> 8) as u8
    }
}

fn put_avcc(f: &mut Vec<u8>, n: usize, hdr: u8, rng: &mut Lcg) {
    f.extend_from_slice(&(n as u32).to_be_bytes());
    f.push(hdr);
    for _ in 1..n {
        f.push(rng.byte());
    }
}

/// Collects every packet the packetizer submits.
struct VecSink {
    buf: [u8; 1500],
    packets: Vec<Vec<u8>>,
}

impl VecSink {
    fn new() -> Self {
        VecSink {
            buf: [0; 1500],
            packets: Vec::new(),
        }
    }
}

impl PacketSink for VecSink {
    fn reserve(&mut self) -> Option<&mut [u8]> {
        Some(&mut self.buf[..1468])
    }
    fn submit(&mut self, len: usize) -> Result<(), RtpError> {
        self.packets.push(self.buf[..len].to_vec());
        Ok(())
    }
}

/// A RED sender as the engine runs it: H.264 PT 102 in RED PT 116, playout delay and TWCC.
fn red_sender(ssrc: u32) -> OutboundStream {
    let mut s = OutboundStream::new(ssrc, 102, 1180);
    s.set_playout_delay(5);
    s.set_twcc(3);
    s.update_playout_delay(40.0);
    s.set_red(116);
    s
}

/// Plain packets of one random frame of about `packets` packets (RED stripped).
fn random_frame(s: &mut OutboundStream, rng: &mut Lcg, packets: usize, ts: u32) -> Vec<Vec<u8>> {
    let mut f = Vec::new();
    // A few small NAL units and fragments of varying size, so packet lengths differ.
    let mut remaining = packets.max(1);
    while remaining > 0 {
        let n = if remaining == 1 || rng.below(3) == 0 {
            1 + rng.below(1100)
        } else {
            let k = 2 + rng.below(remaining.min(6) - 1);
            k * 1160 - rng.below(900)
        };
        put_avcc(&mut f, n, 0x41, rng);
        remaining = remaining.saturating_sub(n.div_ceil(1160));
    }
    let mut sink = VecSink::new();
    let hl = s.header_len();
    packetize_h264(s, &f, true, ts, false, &[], &[], &mut sink).unwrap();
    sink.packets
        .iter()
        .map(|p| {
            let mut out = vec![0u8; p.len()];
            let n = strip_red(p, hl, &mut out).unwrap();
            out.truncate(n);
            out
        })
        .collect()
}

fn seq_of(p: &[u8]) -> u16 {
    u16::from_be_bytes([p[2], p[3]])
}

/// FEC packets for `media` (consecutive sequence numbers) with the interleaved masks.
fn protect(media: &[Vec<u8>], fec_count: usize, ssrc: u32) -> Vec<FecPacket> {
    let base = seq_of(&media[0]);
    (0..fec_count)
        .map(|j| {
            let mask = interleaved_mask(media.len(), j, fec_count);
            let chosen: Vec<&[u8]> = media
                .iter()
                .enumerate()
                .filter(|(i, _)| (mask & (1u64 << i)) != 0)
                .map(|(_, p)| p.as_slice())
                .collect();
            let mut out = vec![0u8; 1500];
            let n = write_ulpfec(&chosen, base, &mut out).unwrap();
            out.truncate(n);
            FecPacket { ssrc, payload: out }
        })
        .collect()
}

#[test]
fn red_wraps_the_plain_packet_and_strips_back() {
    let mut plain = OutboundStream::new(0x0102_0304, 102, 1180);
    plain.set_twcc(3);
    let mut red = OutboundStream::new(0x0102_0304, 102, 1180);
    red.set_twcc(3);
    red.set_red(116);
    assert_eq!(red.red_len(), 1);
    assert_eq!(red.payload_at(), red.header_len() + 1);

    let mut rng = Lcg(7);
    let mut f = Vec::new();
    for _ in 0..4 {
        put_avcc(&mut f, 1 + rng.below(1000), 0x41, &mut rng);
    }
    let mut a = VecSink::new();
    let mut b = VecSink::new();
    packetize_h264(&mut plain, &f, true, 900, false, &[], &[], &mut a).unwrap();
    packetize_h264(&mut red, &f, true, 900, false, &[], &[], &mut b).unwrap();
    assert_eq!(a.packets.len(), b.packets.len());
    let hl = red.header_len();
    for (p, r) in a.packets.iter().zip(&b.packets) {
        assert_eq!(r[1] & 0x7F, 116);
        assert_eq!(
            r[hl], 102,
            "RED block header: F=0 and the codec payload type"
        );
        assert_eq!(r.len(), p.len() + 1);
        let mut out = vec![0u8; 1500];
        let n = strip_red(r, hl, &mut out).unwrap();
        assert_eq!(&out[..n], p.as_slice());
    }
    // The SR octet count includes the RED header octet.
    assert_eq!(red.octet_count, plain.octet_count + a.packets.len() as u32);
    // RED is refused for the codec's own payload type and out-of-range values.
    red.set_red(102);
    assert_eq!(red.red_pt, 0);
    red.set_red(200);
    assert_eq!(red.red_pt, 0);
}

#[test]
fn red_fragments_fit_the_same_budget() {
    let mut red = red_sender(9);
    let mut rng = Lcg(3);
    let mut f = Vec::new();
    put_avcc(&mut f, 20_000, 0x65, &mut rng);
    let mut sink = VecSink::new();
    packetize_h264(&mut red, &f, true, 1, true, &[], &[], &mut sink).unwrap();
    // Payload budget 1180 includes the extension block (8) and now the RED octet.
    assert!(sink.packets.iter().all(|p| p.len() <= 12 + 1180));
    assert_eq!(sink.packets[0].len(), 12 + 1180);
}

#[test]
fn ulpfec_header_fields() {
    let mut s = red_sender(0xCAFE_F00D);
    let mut rng = Lcg(11);
    let media = random_frame(&mut s, &mut rng, 20, 3000);
    assert!(media.len() >= 17, "need a mask longer than 16");

    // Short mask over the first 16 packets, every other one.
    let fec = protect(&media[..16], 2, 0xCAFE_F00D);
    let p = read_protection(&fec[1].payload).unwrap();
    assert!(!p.long_mask);
    assert_eq!(p.header_len, 14);
    assert_eq!(p.seq_base, seq_of(&media[0]));
    let odd: Vec<u16> = (0..8).map(|i| seq_of(&media[2 * i + 1])).collect();
    assert_eq!(p.seqs, odd);
    let longest = (1..16)
        .step_by(2)
        .map(|i| media[i].len() - 12)
        .max()
        .unwrap();
    assert_eq!(p.protection_len, longest);
    assert_eq!(fec[1].payload.len(), 14 + longest);
    assert_eq!(&fec[1].payload[12..14], &[0x55, 0x55]);
    assert_eq!(fec[1].payload[0] & 0xC0, 0x00, "E=0, L=0");

    // Long mask once the span passes 16.
    let fec = protect(&media[..17], 1, 0xCAFE_F00D);
    let p = read_protection(&fec[0].payload).unwrap();
    assert!(p.long_mask);
    assert_eq!(fec[0].payload[0] & 0xC0, 0x40, "E=0, L=1");
    assert_eq!(&fec[0].payload[12..18], &[0xFF, 0xFF, 0x80, 0, 0, 0]);
    assert_eq!(p.seqs.len(), 17);

    // Invalid input.
    let mut out = [0u8; 1500];
    assert_eq!(write_ulpfec(&[], 1, &mut out), Err(RtpError::InvalidInput));
    let twice = [media[0].as_slice(), media[0].as_slice()];
    assert_eq!(
        write_ulpfec(&twice, seq_of(&media[0]), &mut out),
        Err(RtpError::InvalidInput)
    );
    let far = [media[0].as_slice()];
    assert_eq!(
        write_ulpfec(&far, seq_of(&media[0]).wrapping_sub(48), &mut out),
        Err(RtpError::InvalidInput)
    );
    assert_eq!(
        write_ulpfec(&far, seq_of(&media[0]), &mut out[..20]),
        Err(RtpError::NoBuffer)
    );
    assert_eq!(interleaved_mask(0, 0, 1), 0);
    assert_eq!(interleaved_mask(49, 0, 1), 0);
    assert_eq!(interleaved_mask(4, 2, 2), 0);
    assert_eq!(interleaved_mask(5, 1, 2), 0b01010);
    assert_eq!(interleaved_mask(48, 0, 1), (1u64 << 48) - 1);
}

#[test]
fn random_losses_within_capacity_are_recovered_byte_exact() {
    let mut rng = Lcg(0x5EED);
    let mut s = red_sender(0x1357_9BDF);
    let mut ts = 0u32;
    let mut cases = 0;
    let mut recovered_total = 0;
    for _ in 0..600 {
        ts = ts.wrapping_add(3000);
        let wanted = 1 + rng.below(48);
        let mut media = random_frame(&mut s, &mut rng, wanted, ts);
        media.truncate(ULPFEC_MAX_MEDIA);
        let k = media.len();
        let n = 1 + rng.below(k.min(16));
        let fec = protect(&media, n, 0x1357_9BDF);

        // Each FEC packet j and the media it protects form a group; losing at most one
        // packet of each group is within capacity. Either a random pick per group, or a
        // burst of up to n consecutive media packets.
        let mut lost_media = vec![false; k];
        let mut lost_fec = vec![false; n];
        if rng.below(2) == 0 {
            for (j, fec_lost) in lost_fec.iter_mut().enumerate() {
                let members: Vec<usize> = (j..k).step_by(n).collect();
                match rng.below(members.len() + 2) {
                    x if x < members.len() => lost_media[members[x]] = true,
                    x if x == members.len() => *fec_lost = true,
                    _ => {}
                }
            }
        } else {
            let len = 1 + rng.below(n);
            let start = rng.below(k);
            for l in lost_media.iter_mut().skip(start).take(len) {
                *l = true;
            }
        }

        let mut received: BTreeMap<u16, Vec<u8>> = media
            .iter()
            .enumerate()
            .filter(|(i, _)| !lost_media[*i])
            .map(|(_, p)| (seq_of(p), p.clone()))
            .collect();
        let arrived_fec: Vec<FecPacket> = fec
            .iter()
            .enumerate()
            .filter(|(j, _)| !lost_fec[*j])
            .map(|(_, f)| f.clone())
            .collect();
        let recovered = recover_all(&mut received, &arrived_fec);
        assert_eq!(recovered.len(), lost_media.iter().filter(|l| **l).count());
        for p in &media {
            assert_eq!(
                received.get(&seq_of(p)),
                Some(p),
                "packet {} differs",
                seq_of(p)
            );
        }
        recovered_total += recovered.len();
        cases += 1;
    }
    assert_eq!(cases, 600);
    assert!(
        recovered_total > 600,
        "only {recovered_total} packets recovered"
    );
}

#[test]
fn losses_beyond_capacity_never_yield_wrong_packets() {
    let mut rng = Lcg(0xBAD);
    let mut s = red_sender(0x2468_ACE0);
    for round in 0..300u32 {
        let wanted = 2 + rng.below(40);
        let mut media = random_frame(&mut s, &mut rng, wanted, round * 3000);
        media.truncate(ULPFEC_MAX_MEDIA);
        let k = media.len();
        let n = 1 + rng.below(k.min(8));
        let fec = protect(&media, n, 0x2468_ACE0);
        let mut received: BTreeMap<u16, Vec<u8>> = BTreeMap::new();
        for p in &media {
            if rng.below(3) != 0 {
                received.insert(seq_of(p), p.clone());
            }
        }
        let arrived: Vec<FecPacket> = fec.into_iter().filter(|_| rng.below(4) != 0).collect();
        for seq in recover_all(&mut received, &arrived) {
            let original = media.iter().find(|p| seq_of(p) == seq).unwrap();
            assert_eq!(received.get(&seq), Some(original));
        }
    }
}

#[test]
fn red_and_ulpfec_match_known_digests() {
    let mut rng = Lcg(42);
    let mut s = red_sender(0x0A0B_0C0D);
    // A keyframe with parameter sets, RED-wrapped.
    let sps = [0x67, 0x42, 0xE0, 0x1F, 0xDA, 0x01, 0x40, 0x16, 0xE8];
    let pps = [0x68, 0xCE, 0x3C, 0x80];
    let mut f = Vec::new();
    put_avcc(&mut f, 5000, 0x65, &mut rng);
    put_avcc(&mut f, 120, 0x41, &mut rng);
    let mut sink = VecSink::new();
    packetize_h264(&mut s, &f, true, 3000, true, &sps, &pps, &mut sink).unwrap();
    let mut h = FNV_OFFSET;
    for p in &sink.packets {
        h = fnv(h, &(p.len() as u16).to_be_bytes());
        h = fnv(h, p);
    }
    assert_eq!((sink.packets.len(), h), (7, 0x44f886040da9b512));

    // Three FEC packets over those seven, wrapped in RED with ULPFEC PT 118.
    let hl = s.header_len();
    let plain: Vec<Vec<u8>> = sink
        .packets
        .iter()
        .map(|p| {
            let mut o = vec![0u8; 1500];
            let n = strip_red(p, hl, &mut o).unwrap();
            o.truncate(n);
            o
        })
        .collect();
    let mut h = FNV_OFFSET;
    for f in protect(&plain, 3, 0x0A0B_0C0D) {
        let mut wire = [0u8; 1500];
        let at = s.write_red_block_header(&mut wire, 3000, 118).unwrap();
        assert_eq!(wire[1], 116, "M=0, RED payload type");
        assert_eq!(wire[at - 1], 118);
        wire[at..at + f.payload.len()].copy_from_slice(&f.payload);
        let len = at + f.payload.len();
        h = fnv(h, &(len as u16).to_be_bytes());
        h = fnv(h, &wire[..len]);
    }
    assert_eq!(h, 0x6ee34f70c4c0e940);
}
