//! Byte-exact packet scenarios: each one hashes every emitted packet (2-byte big-endian
//! length, then the bytes) with FNV-1a 64 and compares with fixed digests.

use polter_rtp::*;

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
    fn next(&mut self) -> u8 {
        self.0 = self.0.wrapping_mul(1_103_515_245).wrapping_add(12345);
        (self.0 >> 16) as u8
    }
}

fn fill(p: &mut [u8], seed: u32) {
    let mut l = Lcg(seed);
    for b in p {
        *b = l.next();
    }
}

fn put_avcc(f: &mut Vec<u8>, n: usize, hdr: u8, seed: u32) {
    f.extend_from_slice(&(n as u32).to_be_bytes());
    let start = f.len();
    f.resize(start + n, 0);
    fill(&mut f[start..], seed);
    f[start] = hdr;
}

struct HashSink {
    buf: [u8; 1500],
    h: u64,
    n: usize,
}

impl HashSink {
    fn new() -> Self {
        HashSink {
            buf: [0; 1500],
            h: FNV_OFFSET,
            n: 0,
        }
    }
}

impl PacketSink for HashSink {
    fn reserve(&mut self) -> Option<&mut [u8]> {
        Some(&mut self.buf[..1468])
    }
    fn submit(&mut self, len: usize) -> Result<(), RtpError> {
        self.h = fnv(self.h, &(len as u16).to_be_bytes());
        self.h = fnv(self.h, &self.buf[..len]);
        self.n += 1;
        Ok(())
    }
}

fn filled(n: usize, seed: u32) -> Vec<u8> {
    let mut v = vec![0u8; n];
    fill(&mut v, seed);
    v
}

#[test]
fn packets_match_known_digests() {
    let mut sps = filled(20, 1);
    sps[0] = 0x67;
    let mut pps = filled(6, 2);
    pps[0] = 0x68;
    let mut vps = filled(24, 3);
    vps[..2].copy_from_slice(&[0x40, 0x01]);
    let mut hsps = filled(40, 4);
    hsps[..2].copy_from_slice(&[0x42, 0x02]);
    let mut hpps = filled(9, 5);
    hpps[..2].copy_from_slice(&[0x44, 0x03]);
    let mut bsps = filled(700, 6);
    bsps[0] = 0x27;
    let mut bpps = filled(600, 7);
    bpps[0] = 0x48;

    // S1: H.264 AVCC keyframe, STAP-A + FU-A + single NAL, no extensions.
    let mut a = OutboundStream::new(0x1122_3344, 96, 1180);
    let mut f = Vec::new();
    put_avcc(&mut f, 5000, 0x65, 10);
    put_avcc(&mut f, 100, 0x41, 11);
    let mut s = HashSink::new();
    let r = packetize_h264(&mut a, &f, true, 3000, true, &sps, &pps, &mut s);
    assert_eq!((r, s.n, s.h), (Ok(7), 7, 0xfa9d0ceb47e19094));

    // S2: Annex B with mixed start codes, leading junk, trailing zeros, playout-delay + TWCC.
    a.set_playout_delay(2);
    a.set_twcc(4);
    a.update_playout_delay(10.0);
    let mut f = filled(4000, 12);
    f[..5].copy_from_slice(&[0x11, 0, 0, 1, 0x41]);
    f[1000..1005].copy_from_slice(&[0, 0, 0, 1, 0x01]);
    f[3500..3504].copy_from_slice(&[0, 0, 1, 0x21]);
    f[3996..4000].copy_from_slice(&[0, 0, 0, 0]);
    let mut s = HashSink::new();
    let r = packetize_h264(&mut a, &f, false, 6000, false, &[], &[], &mut s);
    assert_eq!((r, s.n, s.h), (Ok(5), 5, 0x0dfb89aecaac8127));

    // S7: RTX of a whole packet with the TWCC stamp.
    let mut sm = Vec::new();
    put_avcc(&mut sm, 50, 0x41, 13);
    let mut one = HashSink::new();
    packetize_h264(&mut a, &sm, true, 6100, false, &[], &[], &mut one).unwrap();
    let hl = a.header_len();
    let last = one.buf[..hl + 50].to_vec();
    let mut rtx = [0u8; 1500];
    let r = write_repair_packet(
        &last,
        hl,
        50,
        97,
        0x9988_7766,
        7,
        a.transport_cc_at(),
        0xBEEF,
        &mut rtx,
    );
    assert_eq!(r, Ok(76));
    assert_eq!(fnv(FNV_OFFSET, &rtx[..76]), 0x8ed38a84f34a9914);

    // SR at 90 kHz and at 48 kHz.
    a.last_ticks_millis = 5000;
    let mut sr = [0u8; 28];
    assert_eq!(
        write_sender_report(&a, 1_712_345_678_123_456, 5333, &mut sr),
        Ok(28)
    );
    assert_eq!(fnv(FNV_OFFSET, &sr), 0x0fe5c75d60898d08);
    assert_eq!(
        write_sender_report_at_rate(&a, 48000, 1_712_345_678_999_999, 7777, &mut sr),
        Ok(28)
    );
    assert_eq!(fnv(FNV_OFFSET, &sr), 0x667f13e3675dbff2);

    // S3: HEVC Annex B keyframe, AP + FU, playout-delay 100 ms.
    let mut b = OutboundStream::new(0x5566_7788, 98, 1200);
    b.set_playout_delay(7);
    b.update_playout_delay(25.0);
    let mut f = filled(4010, 20);
    f[..5].copy_from_slice(&[0, 0, 1, 0x26, 0x01]);
    let mut s = HashSink::new();
    let r = packetize_h265(&mut b, &f, false, 9000, true, &vps, &hsps, &hpps, &mut s);
    assert_eq!((r, s.n, s.h), (Ok(5), 5, 0x1ed446b55312ceaf));

    // S4: HEVC HVCC, max_payload 300, TWCC only, 700 / 50 / 1-byte NALs.
    let mut c = OutboundStream::new(0x0102_0304, 100, 300);
    c.set_twcc(1);
    let mut f = Vec::new();
    put_avcc(&mut f, 700, 0x02, 21);
    f[5] = 0x01;
    put_avcc(&mut f, 50, 0x02, 22);
    put_avcc(&mut f, 1, 0x02, 23);
    let mut s = HashSink::new();
    let r = packetize_h265(&mut c, &f, true, 12000, false, &[], &[], &[], &mut s);
    assert_eq!((r, s.n, s.h), (Ok(5), 5, 0xc09bfe35fb69b2fb));

    // S5: max_payload 100 becomes 1180; oversized SPS / PPS fall back from STAP-A.
    let mut d = OutboundStream::new(0xA0B0_C0D0, 102, 100);
    let mut f = filled(1504, 30);
    f[..5].copy_from_slice(&[0, 0, 0, 1, 0x65]);
    let mut s = HashSink::new();
    let r = packetize_h264(&mut d, &f, false, 15000, true, &bsps, &bpps, &mut s);
    assert_eq!((r, s.n, s.h), (Ok(4), 4, 0x64c4a5354a00e8cd));

    // S6: max_payload 270 with both extensions (ids 14 and 13), playout delay 0.
    let mut e = OutboundStream::new(0x0BAD_F00D, 104, 270);
    e.set_playout_delay(14);
    e.set_twcc(13);
    e.update_playout_delay(1.0);
    let mut f = Vec::new();
    put_avcc(&mut f, 1000, 0x41, 31);
    let mut s = HashSink::new();
    let r = packetize_h264(&mut e, &f, true, 18000, false, &[], &[], &mut s);
    assert_eq!((r, s.n, s.h), (Ok(4), 4, 0x8c54289b621e2d1c));
    let mut f = Vec::new();
    put_avcc(&mut f, 1000, 0x40, 32);
    f[5] = 0x01;
    let mut s = HashSink::new();
    let r = packetize_h265(&mut e, &f, true, 18100, true, &vps, &hsps, &hpps, &mut s);
    assert_eq!((r, s.n, s.h), (Ok(5), 5, 0xb7aa74b2fb6f7c70));
}

#[test]
fn rtcp_compound_known_answer() {
    let now = 1_712_345_678_123_456u64;
    let sec = now / 1_000_000 + NTP_EPOCH_OFFSET;
    let usec = now % 1_000_000;
    let mid = (((sec & 0xFFFF) << 16) | (((usec << 16) / 1_000_000) & 0xFFFF)) as u32;
    let lsr = mid.wrapping_sub(0x0003_0000);
    let dlsr = 0x0002_0000u32 + 1234;
    let mut cp = [0u8; 92];
    cp[0] = 0x82;
    cp[1] = 201;
    cp[3] = 13;
    cp[7] = 9;
    cp[8..12].copy_from_slice(&[0x55, 0x66, 0x77, 0x88]);
    cp[24..28].copy_from_slice(&lsr.to_be_bytes());
    cp[28..32].copy_from_slice(&dlsr.to_be_bytes());
    cp[32] = 1;
    cp[56] = 0x8F;
    cp[57] = 205;
    cp[59] = 4;
    cp[63] = 9;
    cp[64..68].copy_from_slice(&[0x55, 0x66, 0x77, 0x88]);
    cp[70] = 0xAB;
    cp[76] = 0x81;
    cp[77] = 205;
    cp[79] = 3;
    cp[84..92].copy_from_slice(&[0x55, 0x66, 0x77, 0x88, 0x12, 0x34, 0x80, 0x01]);

    let ev = read_compound(&cp, 0x5566_7788, now, None);
    assert!(ev.saw_report && ev.saw_nack && ev.saw_transport_cc);
    assert!(!ev.saw_pli && !ev.saw_fir);
    let twcc = ev.transport_cc.expect("twcc");
    assert_eq!(twcc.as_ptr() as usize - cp.as_ptr() as usize, 56);
    assert_eq!(twcc.len(), 20);
    assert_eq!(format!("{:.9}", ev.round_trip_millis), "981.170654297");
    assert_eq!(ev.nacks(), &[4660, 4661, 4676]);
}
