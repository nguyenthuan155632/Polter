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
pub const MAX_SIDE: usize = VERSION_MAX * 4 + 17;
/// Length of a packed QR buffer.
pub const BUF_LEN: usize = (MAX_SIDE * MAX_SIDE).div_ceil(8) + 1;

/// Modules in the largest symbol.
const CELLS: usize = MAX_SIDE * MAX_SIDE;
/// Codewords (data plus parity) in a version 10 symbol.
const STREAM_BYTES: usize = 346;
/// Most parity codewords any block carries.
const PARITY_MAX: usize = 30;
/// Byte-mode indicator, written in four bits ahead of the length.
const BYTE_MODE: u32 = 0b0100;

/// Error-correction strength, weakest first.
#[derive(Clone, Copy)]
enum Level {
    L,
    M,
    Q,
    H,
}

impl Level {
    /// Stronger levels than L, strongest first.
    const UPGRADES: [Level; 3] = [Level::H, Level::Q, Level::M];

    /// Parity codewords per block, indexed by version - 1.
    fn parity_table(self) -> &'static [u8; VERSION_MAX] {
        match self {
            Level::L => &[7, 10, 15, 20, 26, 18, 20, 24, 30, 18],
            Level::M => &[10, 16, 26, 18, 24, 16, 18, 22, 22, 26],
            Level::Q => &[13, 22, 18, 26, 18, 24, 18, 22, 20, 24],
            Level::H => &[17, 28, 22, 16, 22, 28, 26, 26, 24, 28],
        }
    }

    /// Number of blocks, indexed by version - 1.
    fn block_table(self) -> &'static [u8; VERSION_MAX] {
        match self {
            Level::L => &[1, 1, 1, 1, 1, 2, 2, 2, 2, 4],
            Level::M => &[1, 1, 1, 2, 2, 4, 4, 4, 5, 5],
            Level::Q => &[1, 1, 2, 2, 4, 4, 6, 6, 8, 8],
            Level::H => &[1, 1, 2, 4, 4, 4, 5, 6, 8, 8],
        }
    }

    /// Two-bit level indicator carried in the format information.
    fn indicator(self) -> u32 {
        match self {
            Level::L => 1,
            Level::M => 0,
            Level::Q => 3,
            Level::H => 2,
        }
    }
}

/// Codewords (data and parity together) a symbol of `version` can hold.
fn codeword_total(version: usize) -> usize {
    let mut modules = (16 * version + 128) * version + 64;
    if version >= 2 {
        let aligners = version / 7 + 2;
        modules -= (25 * aligners - 10) * aligners - 55;
    }
    if version >= 7 {
        modules -= 36;
    }
    modules / 8
}

/// A version and level together with the block structure they imply.
#[derive(Clone, Copy)]
struct Layout {
    version: usize,
    level: Level,
    codewords: usize,
    parity: usize,
    blocks: usize,
}

impl Layout {
    fn new(version: usize, level: Level) -> Layout {
        Layout {
            version,
            level,
            codewords: codeword_total(version),
            parity: usize::from(level.parity_table()[version - 1]),
            blocks: usize::from(level.block_table()[version - 1]),
        }
    }

    /// Smallest version that holds `len` bytes at level L, upgraded to the
    /// strongest level the same version still has room for.
    fn pick(len: usize) -> Option<Layout> {
        let base = (1..=VERSION_MAX)
            .map(|version| Layout::new(version, Level::L))
            .find(|layout| layout.holds(len))?;
        let upgraded = Level::UPGRADES
            .into_iter()
            .map(|level| Layout::new(base.version, level))
            .find(|layout| layout.holds(len));
        Some(upgraded.unwrap_or(base))
    }

    fn side(&self) -> usize {
        self.version * 4 + 17
    }

    /// Codewords left for the data stream once parity is set aside.
    fn data_capacity(&self) -> usize {
        self.codewords - self.parity * self.blocks
    }

    /// Width in bits of the byte-count field.
    fn count_width(&self) -> u32 {
        if self.version <= 9 {
            8
        } else {
            16
        }
    }

    fn holds(&self, len: usize) -> bool {
        (4 + self.count_width() as usize + len * 8).div_ceil(8) <= self.data_capacity()
    }

    /// Builds the padded data stream and interleaves it, block by block,
    /// with its Reed-Solomon parity.
    fn codewords_for(&self, payload: &[u8]) -> [u8; STREAM_BYTES] {
        let mut stream = BitStream::new();
        stream.push(BYTE_MODE, 4);
        stream.push(payload.len() as u32, self.count_width());
        for &byte in payload {
            stream.push(u32::from(byte), 8);
        }
        stream.close(self.data_capacity());

        let coder = ParityCoder::new(self.parity);
        let data_capacity = self.data_capacity();
        let short_count = self.blocks - self.codewords % self.blocks;
        let short_len = self.codewords / self.blocks - self.parity;

        let mut interleaved = [0u8; STREAM_BYTES];
        let mut parity = [0u8; PARITY_MAX];
        let mut taken = 0;
        for block in 0..self.blocks {
            let len = short_len + usize::from(block >= short_count);
            let chunk = &stream.bytes[taken..taken + len];
            coder.remainder(chunk, &mut parity);
            for (i, &byte) in chunk.iter().enumerate() {
                // Long blocks carry one extra byte, placed after every
                // block's shared columns.
                let slot = if i < short_len {
                    i * self.blocks + block
                } else {
                    short_len * self.blocks + (block - short_count)
                };
                interleaved[slot] = byte;
            }
            for (i, &byte) in parity[..self.parity].iter().enumerate() {
                interleaved[data_capacity + i * self.blocks + block] = byte;
            }
            taken += len;
        }
        interleaved
    }
}

/// Most-significant-bit-first writer over a fixed codeword buffer.
struct BitStream {
    bytes: [u8; STREAM_BYTES],
    used: usize,
}

impl BitStream {
    fn new() -> BitStream {
        BitStream {
            bytes: [0; STREAM_BYTES],
            used: 0,
        }
    }

    fn push(&mut self, value: u32, width: u32) {
        for shift in (0..width).rev() {
            if (value >> shift) & 1 != 0 {
                self.bytes[self.used / 8] |= 0x80 >> (self.used % 8);
            }
            self.used += 1;
        }
    }

    /// Appends the terminator, aligns to a byte and fills the rest of the
    /// `capacity` bytes with the alternating pad codewords.
    fn close(&mut self, capacity: usize) {
        let terminator = (capacity * 8 - self.used).min(4);
        self.used = (self.used + terminator).next_multiple_of(8);
        for (filler, byte) in [0xEC, 0x11]
            .into_iter()
            .cycle()
            .zip(&mut self.bytes[self.used / 8..capacity])
        {
            *byte = filler;
        }
    }
}

/// Multiplies two elements of GF(2^8) modulo x^8 + x^4 + x^3 + x^2 + 1.
fn field_product(a: u8, b: u8) -> u8 {
    (0..8).rev().fold(0u8, |acc, bit| {
        let doubled = (acc << 1) ^ ((acc >> 7) * 0x1D);
        doubled ^ (((b >> bit) & 1) * a)
    })
}

/// Reed-Solomon parity generator for one block size.
struct ParityCoder {
    divisor: [u8; PARITY_MAX],
    degree: usize,
}

impl ParityCoder {
    fn new(degree: usize) -> ParityCoder {
        let mut divisor = [0u8; PARITY_MAX];
        divisor[degree - 1] = 1;
        let mut root = 1u8;
        for _ in 0..degree {
            for j in 0..degree {
                divisor[j] = field_product(divisor[j], root);
                if j + 1 < degree {
                    divisor[j] ^= divisor[j + 1];
                }
            }
            root = field_product(root, 2);
        }
        ParityCoder { divisor, degree }
    }

    /// Writes the parity of `block` into the first `degree` bytes of `out`.
    fn remainder(&self, block: &[u8], out: &mut [u8; PARITY_MAX]) {
        let out = &mut out[..self.degree];
        out.fill(0);
        for &byte in block {
            let factor = byte ^ out[0];
            out.rotate_left(1);
            out[self.degree - 1] = 0;
            for (cell, &coefficient) in out.iter_mut().zip(&self.divisor) {
                *cell ^= field_product(coefficient, factor);
            }
        }
    }
}

/// The eight data mask predicates of ISO/IEC 18004.
fn pattern_hits(pattern: u32, x: i32, y: i32) -> bool {
    let (sum, product) = (x + y, x * y);
    let residue = match pattern {
        0 => sum % 2,
        1 => y % 2,
        2 => x % 3,
        3 => sum % 3,
        4 => (x / 3 + y / 2) % 2,
        5 => product % 2 + product % 3,
        6 => (product % 2 + product % 3) % 2,
        _ => (sum % 2 + product % 3) % 2,
    };
    residue == 0
}

/// Where bit `index` of the format information goes: once around the
/// top-left finder and once split between the other two.
fn format_cells(index: i32, side: i32) -> [(i32, i32); 2] {
    let near = match index {
        0..=5 => (8, index),
        6 => (8, 7),
        7 => (8, 8),
        8 => (7, 8),
        _ => (14 - index, 8),
    };
    let far = if index < 8 {
        (side - 1 - index, 8)
    } else {
        (8, side - 15 + index)
    };
    [near, far]
}

/// Lengths of the most recent runs along one line, newest first, used to
/// spot the 1:1:3:1:1 finder-like pattern.
struct RunLog {
    runs: [i32; 7],
    side: i32,
}

impl RunLog {
    fn new(side: i32) -> RunLog {
        RunLog { runs: [0; 7], side }
    }

    /// Records a finished run; the first one is widened by the light border.
    fn record(&mut self, mut len: i32) {
        if self.runs[0] == 0 {
            len += self.side;
        }
        self.runs.copy_within(0..6, 1);
        self.runs[0] = len;
    }

    /// Finder-like patterns ending at the newest (light) run: 0, 1 or 2.
    fn finder_like(&self) -> i32 {
        let [after, unit, a, core, b, c, before] = self.runs;
        if unit <= 0 || a != unit || core != 3 * unit || b != unit || c != unit {
            return 0;
        }
        i32::from(after >= 4 * unit && before >= unit)
            + i32::from(before >= 4 * unit && after >= unit)
    }

    /// Ends the line, counting the light border after it as part of the
    /// final light run.
    fn finish(mut self, dark: bool, len: i32) -> i32 {
        let trailing = if dark {
            self.record(len);
            0
        } else {
            len
        };
        self.record(trailing + self.side);
        self.finder_like()
    }
}

/// Penalty rules N1 (long runs) and N3 (finder-like patterns) for one row
/// or column.
fn line_penalty(cells: impl Iterator<Item = bool>, side: i32) -> i32 {
    let mut log = RunLog::new(side);
    let mut penalty = 0;
    let mut dark = false;
    let mut len = 0;
    for cell in cells {
        if cell == dark {
            len += 1;
            penalty += match len {
                5 => 3,
                n if n > 5 => 1,
                _ => 0,
            };
            continue;
        }
        log.record(len);
        if !dark {
            penalty += 40 * log.finder_like();
        }
        dark = cell;
        len = 1;
    }
    penalty + 40 * log.finish(dark, len)
}

/// The module matrix while it is being drawn.
struct Symbol {
    side: i32,
    dark: [bool; CELLS],
    /// Modules that belong to function patterns and take no data or mask.
    fixed: [bool; CELLS],
}

impl Symbol {
    /// Draws everything that does not depend on the payload or the mask.
    fn blank(layout: &Layout) -> Symbol {
        let mut symbol = Symbol {
            side: layout.side() as i32,
            dark: [false; CELLS],
            fixed: [false; CELLS],
        };
        symbol.draw_timing();
        symbol.draw_finders();
        symbol.draw_alignment(layout.version);
        symbol.stamp_format(layout.level, 0);
        symbol.draw_version(layout.version);
        symbol
    }

    fn index(&self, x: i32, y: i32) -> usize {
        (y * self.side + x) as usize
    }

    fn fix(&mut self, x: i32, y: i32, dark: bool) {
        let at = self.index(x, y);
        self.dark[at] = dark;
        self.fixed[at] = true;
    }

    fn draw_timing(&mut self) {
        for i in 0..self.side {
            self.fix(6, i, i % 2 == 0);
            self.fix(i, 6, i % 2 == 0);
        }
    }

    /// Three finder patterns, each with its light separator ring.
    fn draw_finders(&mut self) {
        let far = self.side - 4;
        for (cx, cy) in [(3, 3), (far, 3), (3, far)] {
            for dy in -4..=4i32 {
                for dx in -4..=4i32 {
                    let (x, y) = (cx + dx, cy + dy);
                    if (0..self.side).contains(&x) && (0..self.side).contains(&y) {
                        let ring = dx.abs().max(dy.abs());
                        self.fix(x, y, ring != 2 && ring != 4);
                    }
                }
            }
        }
    }

    /// Alignment patterns on the centre grid, except where a finder sits.
    fn draw_alignment(&mut self, version: usize) {
        if version < 2 {
            return;
        }
        let (first, last) = (6, self.side - 7);
        let centres: &[i32] = if version < 7 {
            &[first, last]
        } else {
            &[first, (self.side - 13) / 2 + 6, last]
        };
        for &cx in centres {
            for &cy in centres {
                let on_finder = (cx == first && cy == first)
                    || (cx == first && cy == last)
                    || (cx == last && cy == first);
                if on_finder {
                    continue;
                }
                for dy in -2..=2i32 {
                    for dx in -2..=2i32 {
                        self.fix(cx + dx, cy + dy, dx.abs().max(dy.abs()) != 1);
                    }
                }
            }
        }
    }

    /// Writes both copies of the BCH-protected format information.
    fn stamp_format(&mut self, level: Level, pattern: u32) {
        let word = (level.indicator() << 3) | pattern;
        let check = (0..10).fold(word, |rem, _| (rem << 1) ^ ((rem >> 9) * 0x537));
        let bits = ((word << 10) | check) ^ 0x5412;
        for i in 0..15 {
            let dark = (bits >> i) & 1 != 0;
            for (x, y) in format_cells(i, self.side) {
                self.fix(x, y, dark);
            }
        }
        self.fix(8, self.side - 8, true);
    }

    /// Version information blocks, present from version 7 upward.
    fn draw_version(&mut self, version: usize) {
        if version < 7 {
            return;
        }
        let version = version as u32;
        let check = (0..12).fold(version, |rem, _| (rem << 1) ^ ((rem >> 11) * 0x1F25));
        let bits = (version << 12) | check;
        for i in 0..18 {
            let dark = (bits >> i) & 1 != 0;
            let (long, short) = (self.side - 11 + i % 3, i / 3);
            self.fix(long, short, dark);
            self.fix(short, long, dark);
        }
    }

    /// Lays the codeword bits along the two-column zigzag, skipping fixed
    /// modules; positions past the last codeword stay light.
    fn place_codewords(&mut self, codewords: &[u8]) {
        let mut cursor = 0usize;
        for lane in (1..self.side).rev().step_by(2) {
            // The vertical timing column is not part of any lane.
            let right = if lane <= 6 { lane - 1 } else { lane };
            let upward = (right + 1) & 2 == 0;
            for step in 0..self.side {
                let y = if upward { self.side - 1 - step } else { step };
                for x in [right, right - 1] {
                    let at = self.index(x, y);
                    if self.fixed[at] {
                        continue;
                    }
                    self.dark[at] = codewords
                        .get(cursor / 8)
                        .is_some_and(|byte| (byte >> (7 - cursor % 8)) & 1 != 0);
                    cursor += 1;
                }
            }
        }
    }

    /// XORs a mask pattern over the data modules; applying it twice undoes it.
    fn flip_pattern(&mut self, pattern: u32) {
        for y in 0..self.side {
            for x in 0..self.side {
                let at = self.index(x, y);
                if !self.fixed[at] && pattern_hits(pattern, x, y) {
                    self.dark[at] = !self.dark[at];
                }
            }
        }
    }

    /// Total of the four ISO/IEC 18004 penalty rules.
    fn penalty(&self) -> i32 {
        let side = self.side;
        let cell = |x: i32, y: i32| self.dark[self.index(x, y)];

        let mut penalty = 0;
        for a in 0..side {
            penalty += line_penalty((0..side).map(|b| cell(b, a)), side);
        }
        for a in 0..side {
            penalty += line_penalty((0..side).map(|b| cell(a, b)), side);
        }

        // N2: 2x2 blocks of one colour.
        for y in 0..side - 1 {
            for x in 0..side - 1 {
                let colour = cell(x, y);
                if colour == cell(x + 1, y)
                    && colour == cell(x, y + 1)
                    && colour == cell(x + 1, y + 1)
                {
                    penalty += 3;
                }
            }
        }

        // N4: distance of the dark share from one half, in 5% steps.
        let area = side * side;
        let dark = self.modules().filter(|&dark| dark).count() as i32;
        let imbalance = (dark * 20 - area * 10).abs();
        penalty + ((imbalance + area - 1) / area - 1) * 10
    }

    /// Applies the mask pattern with the lowest penalty; the first one wins a tie.
    fn apply_best_pattern(&mut self, level: Level) {
        let mut best = (i32::MAX, 0);
        for pattern in 0..8 {
            self.flip_pattern(pattern);
            self.stamp_format(level, pattern);
            best = best.min((self.penalty(), pattern));
            self.flip_pattern(pattern);
        }
        self.flip_pattern(best.1);
        self.stamp_format(level, best.1);
    }

    /// Modules in row-major order.
    fn modules(&self) -> impl Iterator<Item = bool> + '_ {
        self.dark[..(self.side * self.side) as usize]
            .iter()
            .copied()
    }

    fn pack(&self, out: &mut [u8; BUF_LEN]) {
        out.fill(0);
        out[0] = self.side as u8;
        for (n, _) in self.modules().enumerate().filter(|&(_, dark)| dark) {
            out[1 + n / 8] |= 1 << (n % 8);
        }
    }
}

/// Encodes `data` into `out`; returns false (with `out[0] = 0`) if it exceeds 271 bytes.
pub fn encode(data: &[u8], out: &mut [u8; BUF_LEN]) -> bool {
    out[0] = 0;
    if data.len() > MAX_DATA_LEN {
        return false;
    }
    let Some(layout) = Layout::pick(data.len()) else {
        return false;
    };
    let codewords = layout.codewords_for(data);

    let mut symbol = Symbol::blank(&layout);
    symbol.place_codewords(&codewords[..layout.codewords]);
    symbol.apply_best_pattern(layout.level);
    symbol.pack(out);
    true
}

/// Returns the side length in modules (21..=57), or 0 if the buffer holds no code.
pub fn get_size(buf: &[u8; BUF_LEN]) -> i32 {
    let side = i32::from(buf[0]);
    if (21..=MAX_SIDE as i32).contains(&side) {
        side
    } else {
        0
    }
}

/// Returns true if module (x, y) is dark; false if light or out of bounds.
pub fn get_module(buf: &[u8; BUF_LEN], x: i32, y: i32) -> bool {
    let side = get_size(buf);
    if !(0..side).contains(&x) || !(0..side).contains(&y) {
        return false;
    }
    let n = (y * side + x) as usize;
    (buf[1 + n / 8] >> (n % 8)) & 1 != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_prefers_small_versions_then_strong_levels() {
        let tiny = Layout::pick(1).unwrap();
        assert_eq!(tiny.version, 1);
        assert!(matches!(tiny.level, Level::H));
        // 17 bytes fill version 1 at level L exactly.
        let full = Layout::pick(17).unwrap();
        assert_eq!(full.version, 1);
        assert!(matches!(full.level, Level::L));
        assert_eq!(Layout::pick(18).unwrap().version, 2);
        let largest = Layout::pick(MAX_DATA_LEN).unwrap();
        assert_eq!(largest.version, VERSION_MAX);
        assert!(matches!(largest.level, Level::L));
    }

    #[test]
    fn codeword_totals_match_the_standard() {
        let totals: Vec<usize> = (1..=VERSION_MAX).map(codeword_total).collect();
        assert_eq!(totals, [26, 44, 70, 100, 134, 172, 196, 242, 292, 346]);
    }

    #[test]
    fn bit_stream_pads_with_alternating_fillers() {
        let mut stream = BitStream::new();
        stream.push(0b101, 3);
        stream.close(4);
        assert_eq!(stream.bytes[..4], [0b1010_0000, 0xEC, 0x11, 0xEC]);
    }

    #[test]
    fn mask_patterns_are_involutions() {
        let layout = Layout::pick(40).unwrap();
        let mut symbol = Symbol::blank(&layout);
        symbol.place_codewords(&layout.codewords_for(&[0x5A; 40])[..layout.codewords]);
        let before = symbol.dark;
        for pattern in 0..8 {
            symbol.flip_pattern(pattern);
            symbol.flip_pattern(pattern);
        }
        assert!(symbol.dark == before);
    }
}
