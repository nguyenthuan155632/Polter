//! Helpers shared by the integration tests: TWCC packet builders and the chaos simulator.
#![allow(
    dead_code,
    clippy::manual_clamp,
    clippy::manual_div_ceil,
    clippy::needless_late_init
)]

pub mod sim;

/// Writes a big-endian u16.
pub fn wr_be16(p: &mut [u8], v: u16) {
    p[0] = ((v >> 8) & 0xFF) as u8;
    p[1] = (v & 0xFF) as u8;
}

/// Writes a big-endian u32.
pub fn wr_be32(p: &mut [u8], v: u32) {
    p[0] = ((v >> 24) & 0xFF) as u8;
    p[1] = ((v >> 16) & 0xFF) as u8;
    p[2] = ((v >> 8) & 0xFF) as u8;
    p[3] = (v & 0xFF) as u8;
}

/// Builds a TWCC feedback with one run-length chunk of small deltas, padded to 4 bytes.
pub fn build_twcc_rl_small(
    buf: &mut [u8],
    base_seq: u16,
    count: u16,
    ref_time_64ms: u32,
    fb_cnt: u8,
    deltas_250us: &[u8],
) -> usize {
    let mut pos = 0usize;
    buf[pos] = 0x8F;
    pos += 1;
    buf[pos] = 205;
    pos += 1;
    pos += 2;
    wr_be32(&mut buf[pos..], 0x1111_1111);
    pos += 4;
    wr_be32(&mut buf[pos..], 0x2222_2222);
    pos += 4;
    wr_be16(&mut buf[pos..], base_seq);
    pos += 2;
    wr_be16(&mut buf[pos..], count);
    pos += 2;
    buf[pos] = ((ref_time_64ms >> 16) & 0xFF) as u8;
    pos += 1;
    buf[pos] = ((ref_time_64ms >> 8) & 0xFF) as u8;
    pos += 1;
    buf[pos] = (ref_time_64ms & 0xFF) as u8;
    pos += 1;
    buf[pos] = fb_cnt;
    pos += 1;

    let chunk = ((1u32 << 13) | (count as u32 & 0x1FFF)) as u16;
    wr_be16(&mut buf[pos..], chunk);
    pos += 2;

    for &d in deltas_250us.iter().take(count as usize) {
        buf[pos] = d;
        pos += 1;
    }
    while (pos & 3) != 0 {
        buf[pos] = 0;
        pos += 1;
    }
    let words = ((pos / 4) - 1) as u16;
    wr_be16(&mut buf[2..], words);
    pos
}

/// Writes the 20-byte TWCC header and returns the write position.
pub fn build_twcc_header(
    buf: &mut [u8],
    base_seq: u16,
    count: u16,
    ref_time_64ms: u32,
    fb_cnt: u8,
) -> usize {
    let mut pos = 0usize;
    buf[pos] = 0x8F;
    pos += 1;
    buf[pos] = 205;
    pos += 1;
    pos += 2;
    wr_be32(&mut buf[pos..], 0x1111_1111);
    pos += 4;
    wr_be32(&mut buf[pos..], 0x2222_2222);
    pos += 4;
    wr_be16(&mut buf[pos..], base_seq);
    pos += 2;
    wr_be16(&mut buf[pos..], count);
    pos += 2;
    buf[pos] = ((ref_time_64ms >> 16) & 0xFF) as u8;
    pos += 1;
    buf[pos] = ((ref_time_64ms >> 8) & 0xFF) as u8;
    pos += 1;
    buf[pos] = (ref_time_64ms & 0xFF) as u8;
    pos += 1;
    buf[pos] = fb_cnt;
    pos += 1;
    pos
}

/// Pads to 4 bytes, writes the RTCP length field and returns the packet length.
pub fn finalize_twcc(buf: &mut [u8], mut pos: usize) -> usize {
    while (pos & 3) != 0 {
        buf[pos] = 0;
        pos += 1;
    }
    let words = ((pos / 4) - 1) as u16;
    wr_be16(&mut buf[2..], words);
    pos
}

/// Delta in 250 us units from `prev_r` to `recv_us`, clamped to 0..=255.
pub fn small_delta(recv_us: i64, prev_r: i64) -> u8 {
    let mut d = (recv_us - prev_r) / 250;
    if d < 0 {
        d = 0;
    }
    if d > 255 {
        d = 255;
    }
    d as u8
}
