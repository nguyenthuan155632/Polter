//! Byte-mode QR code generator for versions 1 to 10.
//!
//! The payload is encoded in Byte mode at the smallest version that fits with
//! ECC level L, the ECC level is then raised as far as the chosen version
//! allows, and the mask with the lowest ISO/IEC 18004 penalty is applied.
//! The result is a packed buffer: byte 0 holds the side length, the following
//! bytes hold one bit per module in row-major order, least significant bit first.

#![deny(unsafe_op_in_unsafe_fn)]
#![forbid(unsafe_code)]

/// Highest QR version produced.
pub const VERSION_MAX: usize = 10;
/// Largest payload in bytes (Version 10, ECC level L).
pub const MAX_DATA_LEN: usize = 271;
/// Largest side length in modules (Version 10).
pub const MAX_SIZE: usize = VERSION_MAX * 4 + 17;
/// Length of a packed QR buffer.
pub const BUF_LEN: usize = (MAX_SIZE * MAX_SIZE).div_ceil(8) + 1;

const NUM_ECL: usize = 4;

const ECC_PER_BLOCK: [[u8; VERSION_MAX]; NUM_ECL] = [
    [7, 10, 15, 20, 26, 18, 20, 24, 30, 18],  // L
    [10, 16, 26, 18, 24, 16, 18, 22, 22, 26], // M
    [13, 22, 18, 26, 18, 24, 18, 22, 20, 24], // Q
    [17, 28, 22, 16, 22, 28, 26, 26, 24, 28], // H
];

const NUM_BLOCKS: [[u8; VERSION_MAX]; NUM_ECL] = [
    [1, 1, 1, 1, 1, 2, 2, 2, 2, 4], // L
    [1, 1, 1, 2, 2, 4, 4, 4, 5, 5], // M
    [1, 1, 2, 2, 4, 4, 6, 6, 8, 8], // Q
    [1, 1, 2, 4, 4, 4, 5, 6, 8, 8], // H
];

const ECL_FORMAT_BITS: [i32; NUM_ECL] = [1, 0, 3, 2];

fn raw_codewords(ver: i32) -> i32 {
    let mut bits = (16 * ver + 128) * ver + 64;
    if ver >= 2 {
        let na = ver / 7 + 2;
        bits -= (25 * na - 10) * na - 55;
        if ver >= 7 {
            bits -= 36;
        }
    }
    bits >> 3
}

fn gf_mul(x: u8, y: u8) -> u8 {
    let mut z: u8 = 0;
    for i in (0..8).rev() {
        z = (z << 1) ^ ((z >> 7) * 0x1D);
        z ^= ((y >> i) & 1) * x;
    }
    z
}

fn rs_divisor(deg: usize, gen: &mut [u8]) {
    gen[..deg].fill(0);
    gen[deg - 1] = 1;
    let mut root: u8 = 1;
    for _ in 0..deg {
        for j in 0..deg {
            gen[j] = gf_mul(gen[j], root);
            if j + 1 < deg {
                gen[j] ^= gen[j + 1];
            }
        }
        root = gf_mul(root, 0x02);
    }
}

fn rs_remainder(data: &[u8], gen: &[u8], deg: usize, rem: &mut [u8]) {
    rem[..deg].fill(0);
    for &d in data {
        let factor = d ^ rem[0];
        rem.copy_within(1..deg, 0);
        rem[deg - 1] = 0;
        for j in 0..deg {
            rem[j] ^= gf_mul(gen[j], factor);
        }
    }
}

struct Grid {
    size: i32,
    grid: [u8; MAX_SIZE * MAX_SIZE],
    is_func: [u8; MAX_SIZE * MAX_SIZE],
}

impl Grid {
    fn set_func(&mut self, x: i32, y: i32, dark: bool) {
        let idx = (y * self.size + x) as usize;
        self.grid[idx] = dark as u8;
        self.is_func[idx] = 1;
    }

    fn draw_format(&mut self, ecl_fmt: i32, mask: i32) {
        let size = self.size;
        let data = (ecl_fmt << 3) | mask;
        let mut rem = data;
        for _ in 0..10 {
            rem = (rem << 1) ^ ((rem >> 9) * 0x537);
        }
        let bits = ((data << 10) | rem) ^ 0x5412;
        let bit = |i: i32| ((bits >> i) & 1) != 0;

        for i in 0..=5 {
            self.set_func(8, i, bit(i));
        }
        self.set_func(8, 7, bit(6));
        self.set_func(8, 8, bit(7));
        self.set_func(7, 8, bit(8));
        for i in 9..15 {
            self.set_func(14 - i, 8, bit(i));
        }

        for i in 0..8 {
            self.set_func(size - 1 - i, 8, bit(i));
        }
        for i in 8..15 {
            self.set_func(8, size - 15 + i, bit(i));
        }
        self.set_func(8, size - 8, true);
    }

    fn toggle_mask(&mut self, mask: i32) {
        let size = self.size;
        for y in 0..size {
            for x in 0..size {
                let idx = (y * size + x) as usize;
                if self.is_func[idx] == 0 && mask_bit(mask, x, y) {
                    self.grid[idx] ^= 1;
                }
            }
        }
    }
}

fn mask_bit(mask: i32, x: i32, y: i32) -> bool {
    match mask {
        0 => ((x + y) & 1) == 0,
        1 => (y & 1) == 0,
        2 => (x % 3) == 0,
        3 => ((x + y) % 3) == 0,
        4 => (((x / 3) + (y / 2)) & 1) == 0,
        5 => ((x * y) % 2 + (x * y) % 3) == 0,
        6 => (((x * y) % 2 + (x * y) % 3) & 1) == 0,
        _ => (((x + y) % 2 + (x * y) % 3) & 1) == 0,
    }
}

fn add_run_history(mut len: i32, hist: &mut [i32; 7], size: i32) {
    if hist[0] == 0 {
        len += size;
    }
    hist.copy_within(0..6, 1);
    hist[0] = len;
}

fn count_finder_pattern(h: &[i32; 7]) -> i32 {
    let n = h[1];
    if n <= 0 {
        return 0;
    }
    let core = h[2] == n && h[3] == 3 * n && h[4] == n && h[5] == n;
    if !core {
        return 0;
    }
    (h[0] >= 4 * n && h[6] >= n) as i32 + (h[6] >= 4 * n && h[0] >= n) as i32
}

fn terminate_run(color: bool, mut run_len: i32, hist: &mut [i32; 7], size: i32) -> i32 {
    if color {
        add_run_history(run_len, hist, size);
        run_len = 0;
    }
    run_len += size;
    add_run_history(run_len, hist, size);
    count_finder_pattern(hist)
}

fn penalty_score(grid: &[u8], size: i32) -> i32 {
    let mut score = 0;
    let mut dark = 0;
    let at = |x: i32, y: i32| grid[(y * size + x) as usize];

    // N1 + N3 (rows and columns)
    for pass in 0..2 {
        for a in 0..size {
            let mut hist = [0i32; 7];
            let mut run_color = false;
            let mut run_len = 0;
            for b in 0..size {
                let c = if pass == 0 {
                    at(b, a) != 0
                } else {
                    at(a, b) != 0
                };
                if pass == 0 && c {
                    dark += 1;
                }
                if c == run_color {
                    run_len += 1;
                    if run_len == 5 {
                        score += 3;
                    } else if run_len > 5 {
                        score += 1;
                    }
                } else {
                    add_run_history(run_len, &mut hist, size);
                    if !run_color {
                        score += count_finder_pattern(&hist) * 40;
                    }
                    run_color = c;
                    run_len = 1;
                }
            }
            score += terminate_run(run_color, run_len, &mut hist, size) * 40;
        }
    }

    // N2: 2x2 blocks
    for y in 0..size - 1 {
        for x in 0..size - 1 {
            let c = at(x, y);
            if c == at(x + 1, y) && c == at(x, y + 1) && c == at(x + 1, y + 1) {
                score += 3;
            }
        }
    }

    // N4: dark/light balance
    let total = size * size;
    let diff = (dark * 20 - total * 10).abs();
    let k = (diff + total - 1) / total - 1;
    score += k * 10;
    score
}

/// Encodes `data` into `out`; returns false (with `out[0] = 0`) if it exceeds 271 bytes.
pub fn encode(data: &[u8], out: &mut [u8; BUF_LEN]) -> bool {
    out[0] = 0;
    let len = data.len();
    if len > MAX_DATA_LEN {
        return false;
    }

    // Smallest version 1..10 at ECC-L.
    let mut ver: i32 = 0;
    for v in 1..=VERSION_MAX as i32 {
        let vi = (v - 1) as usize;
        let raw = raw_codewords(v);
        let data_cap = raw - ECC_PER_BLOCK[0][vi] as i32 * NUM_BLOCKS[0][vi] as i32;
        let header_bits = 4 + if v <= 9 { 8 } else { 16 };
        let needed_bytes = (header_bits + len * 8).div_ceil(8);
        if needed_bytes <= data_cap as usize {
            ver = v;
            break;
        }
    }
    if ver == 0 {
        return false;
    }
    let vi = (ver - 1) as usize;

    // Boost the ECC level within the same version while the payload still fits.
    let raw_cw = raw_codewords(ver);
    let hdr_bits = 4 + if ver <= 9 { 8 } else { 16 };
    let need_bytes = (hdr_bits + len * 8).div_ceil(8);
    let mut ecl = 0;
    for e in 1..NUM_ECL {
        let cap = raw_cw - ECC_PER_BLOCK[e][vi] as i32 * NUM_BLOCKS[e][vi] as i32;
        if need_bytes <= cap as usize {
            ecl = e;
        }
    }

    let ecc_len = ECC_PER_BLOCK[ecl][vi] as usize;
    let n_blocks = NUM_BLOCKS[ecl][vi] as i32;
    let ecl_fmt = ECL_FORMAT_BITS[ecl];
    let data_cap = raw_cw - ecc_len as i32 * n_blocks;

    // Data bit stream.
    let mut bb = [0u8; 346];
    let mut bit_pos: i32 = 0;
    let mut append_bits = |val: u32, nbits: i32, bb: &mut [u8; 346]| {
        for b in (0..nbits).rev() {
            if (val >> b) & 1 != 0 {
                bb[(bit_pos >> 3) as usize] |= 1u8 << (7 - (bit_pos & 7));
            }
            bit_pos += 1;
        }
    };
    append_bits(0x4, 4, &mut bb); // Byte mode
    append_bits(len as u32, if ver <= 9 { 8 } else { 16 }, &mut bb);
    for &d in data {
        append_bits(d as u32, 8, &mut bb);
    }

    // Terminator (up to 4 zero bits) and pad to a byte boundary.
    let cap_bits = data_cap * 8;
    let term = (cap_bits - bit_pos).min(4);
    bit_pos += term;
    bit_pos = (bit_pos + 7) & !7;

    // Pad bytes 0xEC, 0x11.
    let mut pad: u8 = 0xEC;
    for idx in (bit_pos >> 3)..data_cap {
        bb[idx as usize] = pad;
        pad ^= 0xEC ^ 0x11;
    }

    // Reed-Solomon ECC and block interleaving.
    let mut gen = [0u8; 30];
    let mut ecc = [0u8; 30];
    let mut all_cw = [0u8; 346];
    rs_divisor(ecc_len, &mut gen);

    let num_short = n_blocks - (raw_cw % n_blocks);
    let short_block_len = raw_cw / n_blocks;
    let short_data_len = short_block_len - ecc_len as i32;
    let mut data_off: i32 = 0;

    for b in 0..n_blocks {
        let b_data_len = short_data_len + if b >= num_short { 1 } else { 0 };
        let start = data_off as usize;
        rs_remainder(
            &bb[start..start + b_data_len as usize],
            &gen,
            ecc_len,
            &mut ecc,
        );
        for i in 0..b_data_len {
            let dst = if i < short_data_len {
                i * n_blocks + b
            } else {
                short_data_len * n_blocks + (b - num_short)
            };
            all_cw[dst as usize] = bb[(data_off + i) as usize];
        }
        for (i, &e) in ecc[..ecc_len].iter().enumerate() {
            all_cw[(data_cap + i as i32 * n_blocks + b) as usize] = e;
        }
        data_off += b_data_len;
    }

    // Function patterns.
    let size = ver * 4 + 17;
    let mut g = Grid {
        size,
        grid: [0u8; MAX_SIZE * MAX_SIZE],
        is_func: [0u8; MAX_SIZE * MAX_SIZE],
    };

    // Timing patterns.
    for i in 0..size {
        g.set_func(6, i, (i & 1) == 0);
        g.set_func(i, 6, (i & 1) == 0);
    }

    // Three finder patterns with separators.
    let fx = [3, size - 4, 3];
    let fy = [3, 3, size - 4];
    for f in 0..3 {
        for dy in -4..=4i32 {
            for dx in -4..=4i32 {
                let x = fx[f] + dx;
                let y = fy[f] + dy;
                if x >= 0 && x < size && y >= 0 && y < size {
                    let d = dx.abs().max(dy.abs());
                    g.set_func(x, y, d != 2 && d != 4);
                }
            }
        }
    }

    // Alignment patterns (versions 2..10).
    if ver >= 2 {
        let mut pos = [0i32; 3];
        let n_pos: usize = if ver < 7 {
            pos[0] = 6;
            pos[1] = size - 7;
            2
        } else {
            pos[0] = 6;
            pos[1] = (size - 13) / 2 + 6;
            pos[2] = size - 7;
            3
        };
        for i in 0..n_pos {
            for j in 0..n_pos {
                if (i == 0 && j == 0) || (i == 0 && j == n_pos - 1) || (i == n_pos - 1 && j == 0) {
                    continue;
                }
                for dy in -2..=2i32 {
                    for dx in -2..=2i32 {
                        let d = dx.abs().max(dy.abs());
                        g.set_func(pos[i] + dx, pos[j] + dy, d != 1);
                    }
                }
            }
        }
    }

    // Reserve format bits (dummy mask 0).
    g.draw_format(ecl_fmt, 0);

    // Version information (versions 7..10).
    if ver >= 7 {
        let mut rem = ver;
        for _ in 0..12 {
            rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
        }
        let bits = (ver << 12) | rem;
        for i in 0..18 {
            let bit = ((bits >> i) & 1) != 0;
            let a = size - 11 + (i % 3);
            let b = i / 3;
            g.set_func(a, b, bit);
            g.set_func(b, a, bit);
        }
    }

    // Codewords in zigzag order.
    let mut cw_bit: i32 = 0;
    let total_bits = raw_cw * 8;
    let mut right = size - 1;
    while right >= 1 {
        if right == 6 {
            right = 5;
        }
        for vert in 0..size {
            let y = if ((right + 1) & 2) == 0 {
                size - 1 - vert
            } else {
                vert
            };
            for j in 0..2 {
                let x = right - j;
                let idx = (y * size + x) as usize;
                if g.is_func[idx] == 0 {
                    let mut bit = false;
                    if cw_bit < total_bits {
                        bit = ((all_cw[(cw_bit >> 3) as usize] >> (7 - (cw_bit & 7))) & 1) != 0;
                    }
                    g.grid[idx] = bit as u8;
                    cw_bit += 1;
                }
            }
        }
        right -= 2;
    }

    // Evaluate all 8 masks and keep the lowest penalty.
    let mut best_mask = 0;
    let mut best_penalty = i32::MAX;
    for m in 0..8 {
        g.toggle_mask(m);
        g.draw_format(ecl_fmt, m);
        let pen = penalty_score(&g.grid, size);
        if pen < best_penalty {
            best_penalty = pen;
            best_mask = m;
        }
        g.toggle_mask(m);
    }

    g.toggle_mask(best_mask);
    g.draw_format(ecl_fmt, best_mask);

    // Pack: out[0] = size, then one bit per module.
    out.fill(0);
    out[0] = size as u8;
    for k in 0..(size * size) as usize {
        if g.grid[k] != 0 {
            out[1 + (k >> 3)] |= 1u8 << (k & 7);
        }
    }
    true
}

/// Returns the side length in modules (21..=57), or 0 if the buffer holds no code.
pub fn get_size(buf: &[u8; BUF_LEN]) -> i32 {
    let size = buf[0] as i32;
    if (21..=MAX_SIZE as i32).contains(&size) {
        size
    } else {
        0
    }
}

/// Returns true if module (x, y) is dark; false if light or out of bounds.
pub fn get_module(buf: &[u8; BUF_LEN], x: i32, y: i32) -> bool {
    let size = get_size(buf);
    if size == 0 || x < 0 || y < 0 || x >= size || y >= size {
        return false;
    }
    let k = (y * size + x) as usize;
    ((buf[1 + (k >> 3)] >> (k & 7)) & 1) != 0
}
