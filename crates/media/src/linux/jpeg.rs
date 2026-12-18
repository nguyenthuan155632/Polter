//! A small baseline JPEG encoder for window stills: JFIF, YCbCr 4:2:0, the standard
//! quantization tables scaled for a quality and the standard Huffman tables of the JPEG
//! specification (Annex K). Stills are small, so a plain floating-point DCT is fast enough.

use crate::pixel::PixelBuffer;

/// The natural (row-major) index of each coefficient in zigzag order.
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Luminance quantization table of Annex K, in natural order.
const LUMA_QUANT: [u16; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113,
    92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];

/// Chrominance quantization table of Annex K, in natural order.
const CHROMA_QUANT: [u16; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

const DC_LUMA_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_CHROMA_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_VALUES: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const AC_LUMA_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
const AC_LUMA_VALUES: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
    0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
    0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
    0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

const AC_CHROMA_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
const AC_CHROMA_VALUES: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0,
    0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26,
    0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
    0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
    0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda,
    0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

/// Canonical Huffman codes of a table: (code, length) per symbol value.
struct Huffman {
    codes: [(u16, u8); 256],
}

impl Huffman {
    fn new(bits: &[u8; 16], values: &[u8]) -> Huffman {
        let mut codes = [(0u16, 0u8); 256];
        let mut code: u16 = 0;
        let mut at = 0;
        for (length, &count) in bits.iter().enumerate() {
            for _ in 0..count {
                codes[usize::from(values[at])] = (code, length as u8 + 1);
                at += 1;
                code += 1;
            }
            code <<= 1;
        }
        Huffman { codes }
    }
}

/// Writes entropy-coded bits, stuffing a zero byte after each 0xFF.
struct BitWriter {
    out: Vec<u8>,
    bits: u32,
    count: u32,
}

impl BitWriter {
    fn put(&mut self, value: u16, length: u8) {
        if length == 0 {
            return;
        }
        let length = u32::from(length);
        self.bits = (self.bits << length) | (u32::from(value) & ((1 << length) - 1));
        self.count += length;
        while self.count >= 8 {
            let byte = (self.bits >> (self.count - 8)) as u8;
            self.out.push(byte);
            if byte == 0xFF {
                self.out.push(0);
            }
            self.count -= 8;
        }
        self.bits &= (1 << self.count) - 1;
    }

    /// Pads the last byte with one bits.
    fn finish(&mut self) {
        if self.count > 0 {
            let pad = 8 - self.count as u8;
            self.put((1 << pad) - 1, pad);
        }
    }
}

/// A quantization table for `quality` (1 to 100), the way the IJG library scales them.
fn scaled_table(base: &[u16; 64], quality: u8) -> [u16; 64] {
    let quality = u32::from(quality.clamp(1, 100));
    let scale = if quality < 50 {
        5000 / quality
    } else {
        200 - quality * 2
    };
    let mut table = [0u16; 64];
    for (out, &value) in table.iter_mut().zip(base) {
        *out = ((u32::from(value) * scale + 50) / 100).clamp(1, 255) as u16;
    }
    table
}

/// `cos((2x + 1) u pi / 16)` with the DCT normalization folded in, indexed `[u][x]`.
fn dct_basis() -> [[f32; 8]; 8] {
    let mut basis = [[0f32; 8]; 8];
    for (u, row) in basis.iter_mut().enumerate() {
        let scale = if u == 0 {
            std::f32::consts::FRAC_1_SQRT_2 / 2.0
        } else {
            0.5
        };
        for (x, value) in row.iter_mut().enumerate() {
            *value =
                scale * (((2 * x + 1) as f32) * (u as f32) * std::f32::consts::PI / 16.0).cos();
        }
    }
    basis
}

/// Number of bits of the magnitude of `value` (its JPEG size category).
fn category(value: i32) -> u8 {
    (32 - value.unsigned_abs().leading_zeros()) as u8
}

/// The bits written after a size category: the value, or its one's complement when negative.
fn magnitude_bits(value: i32, size: u8) -> u16 {
    let bits = if value < 0 { value - 1 } else { value };
    (bits as u32 & ((1u32 << size) - 1)) as u16
}

struct Component<'a> {
    quant: &'a [u16; 64],
    dc: &'a Huffman,
    ac: &'a Huffman,
    previous_dc: i32,
}

/// Transforms, quantizes and writes one 8x8 block of level-shifted samples.
fn write_block(
    samples: &[f32; 64],
    basis: &[[f32; 8]; 8],
    component: &mut Component<'_>,
    writer: &mut BitWriter,
) {
    // Rows, then columns.
    let mut rows = [0f32; 64];
    for y in 0..8 {
        for u in 0..8 {
            let mut sum = 0.0;
            for x in 0..8 {
                sum += basis[u][x] * samples[y * 8 + x];
            }
            rows[y * 8 + u] = sum;
        }
    }
    let mut coefficients = [0i32; 64];
    for u in 0..8 {
        for (v, row) in basis.iter().enumerate() {
            let mut sum = 0.0;
            for (y, &b) in row.iter().enumerate() {
                sum += b * rows[y * 8 + u];
            }
            let at = v * 8 + u;
            coefficients[at] = (sum / f32::from(component.quant[at])).round() as i32;
        }
    }
    let dc = coefficients[0];
    let diff = dc - component.previous_dc;
    component.previous_dc = dc;
    let size = category(diff);
    let (code, length) = component.dc.codes[usize::from(size)];
    writer.put(code, length);
    writer.put(magnitude_bits(diff, size), size);
    let mut run = 0u8;
    for &natural in &ZIGZAG[1..] {
        let value = coefficients[natural];
        if value == 0 {
            run += 1;
            continue;
        }
        while run > 15 {
            let (code, length) = component.ac.codes[0xF0];
            writer.put(code, length);
            run -= 16;
        }
        // Baseline AC values have at most 10 bits of magnitude.
        let value = value.clamp(-1023, 1023);
        let size = category(value);
        let (code, length) = component.ac.codes[usize::from((run << 4) | size)];
        writer.put(code, length);
        writer.put(magnitude_bits(value, size), size);
        run = 0;
    }
    if run > 0 {
        let (code, length) = component.ac.codes[0x00];
        writer.put(code, length);
    }
}

fn segment(out: &mut Vec<u8>, marker: u8, body: &[u8]) {
    out.extend_from_slice(&[0xFF, marker]);
    out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(body);
}

/// Encodes a BGRX picture as a baseline JFIF JPEG at `quality` (1 to 100). Pictures larger
/// than 65535 pixels on a side cannot be written; `None` for those and for empty pictures.
pub(crate) fn encode(image: &PixelBuffer, quality: u8) -> Option<Vec<u8>> {
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 || width > 0xFFFF || height > 0xFFFF {
        return None;
    }
    // Planes padded to whole 16x16 units by repeating the last column and row.
    let (padded_w, padded_h) = (width.div_ceil(16) * 16, height.div_ceil(16) * 16);
    let mut luma = vec![0f32; padded_w * padded_h];
    let mut blue = vec![0f32; padded_w * padded_h];
    let mut red = vec![0f32; padded_w * padded_h];
    let bytes = image.bytes();
    let stride = image.stride();
    for y in 0..padded_h {
        let row = &bytes[y.min(height - 1) * stride..];
        for x in 0..padded_w {
            let p = &row[x.min(width - 1) * 4..];
            let (b, g, r) = (f32::from(p[0]), f32::from(p[1]), f32::from(p[2]));
            let at = y * padded_w + x;
            luma[at] = 0.299 * r + 0.587 * g + 0.114 * b - 128.0;
            blue[at] = -0.168_736 * r - 0.331_264 * g + 0.5 * b;
            red[at] = 0.5 * r - 0.418_688 * g - 0.081_312 * b;
        }
    }
    let luma_quant = scaled_table(&LUMA_QUANT, quality);
    let chroma_quant = scaled_table(&CHROMA_QUANT, quality);
    let dc_luma = Huffman::new(&DC_LUMA_BITS, &DC_VALUES);
    let ac_luma = Huffman::new(&AC_LUMA_BITS, &AC_LUMA_VALUES);
    let dc_chroma = Huffman::new(&DC_CHROMA_BITS, &DC_VALUES);
    let ac_chroma = Huffman::new(&AC_CHROMA_BITS, &AC_CHROMA_VALUES);

    let mut out = Vec::with_capacity(width * height / 4 + 1024);
    out.extend_from_slice(&[0xFF, 0xD8]);
    segment(
        &mut out,
        0xE0,
        &[b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0, 1, 0, 0],
    );
    let mut tables = Vec::with_capacity(130);
    for (id, table) in [(0u8, &luma_quant), (1, &chroma_quant)] {
        tables.push(id);
        tables.extend(ZIGZAG.iter().map(|&n| table[n] as u8));
    }
    segment(&mut out, 0xDB, &tables);
    let (w16, h16) = ((width as u16).to_be_bytes(), (height as u16).to_be_bytes());
    segment(
        &mut out,
        0xC0,
        &[
            8, h16[0], h16[1], w16[0], w16[1], 3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1,
        ],
    );
    let mut huffman = Vec::with_capacity(420);
    for (class, bits, values) in [
        (0x00u8, &DC_LUMA_BITS, &DC_VALUES[..]),
        (0x10, &AC_LUMA_BITS, &AC_LUMA_VALUES[..]),
        (0x01, &DC_CHROMA_BITS, &DC_VALUES[..]),
        (0x11, &AC_CHROMA_BITS, &AC_CHROMA_VALUES[..]),
    ] {
        huffman.push(class);
        huffman.extend_from_slice(bits);
        huffman.extend_from_slice(values);
    }
    segment(&mut out, 0xC4, &huffman);
    segment(&mut out, 0xDA, &[3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);

    let basis = dct_basis();
    let mut writer = BitWriter {
        out,
        bits: 0,
        count: 0,
    };
    let mut y_component = Component {
        quant: &luma_quant,
        dc: &dc_luma,
        ac: &ac_luma,
        previous_dc: 0,
    };
    let mut cb_component = Component {
        quant: &chroma_quant,
        dc: &dc_chroma,
        ac: &ac_chroma,
        previous_dc: 0,
    };
    let mut cr_component = Component {
        quant: &chroma_quant,
        dc: &dc_chroma,
        ac: &ac_chroma,
        previous_dc: 0,
    };
    let mut block = [0f32; 64];
    for unit_y in (0..padded_h).step_by(16) {
        for unit_x in (0..padded_w).step_by(16) {
            for (dx, dy) in [(0, 0), (8, 0), (0, 8), (8, 8)] {
                for y in 0..8 {
                    let at = (unit_y + dy + y) * padded_w + unit_x + dx;
                    block[y * 8..y * 8 + 8].copy_from_slice(&luma[at..at + 8]);
                }
                write_block(&block, &basis, &mut y_component, &mut writer);
            }
            for (plane, component) in [(&blue, &mut cb_component), (&red, &mut cr_component)] {
                // Each chroma sample is the mean of a 2x2 square.
                for y in 0..8 {
                    for x in 0..8 {
                        let at = (unit_y + 2 * y) * padded_w + unit_x + 2 * x;
                        block[y * 8 + x] = (plane[at]
                            + plane[at + 1]
                            + plane[at + padded_w]
                            + plane[at + padded_w + 1])
                            / 4.0;
                    }
                }
                write_block(&block, &basis, component, &mut writer);
            }
        }
    }
    writer.finish();
    let mut out = writer.out;
    out.extend_from_slice(&[0xFF, 0xD9]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn picture(
        width: usize,
        height: usize,
        paint: impl Fn(usize, usize) -> [u8; 3],
    ) -> PixelBuffer {
        let mut bytes = vec![0u8; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                let [r, g, b] = paint(x, y);
                let at = (y * width + x) * 4;
                bytes[at..at + 4].copy_from_slice(&[b, g, r, 0xFF]);
            }
        }
        PixelBuffer::from_bgrx(width, height, width * 4, Arc::new(bytes))
    }

    /// A light page with dark, text-like strokes and a coloured band.
    fn page(x: usize, y: usize) -> [u8; 3] {
        if y % 40 < 6 {
            return [200, 60, 30];
        }
        let ink = (y % 14 < 9) && ((x * 7 + y * 3) % 11 < 5) && x % 60 < 52;
        let v = if ink { 40 } else { 235 };
        [v, v, v]
    }

    #[test]
    fn the_standard_tables_are_complete() {
        let count = |bits: &[u8; 16]| bits.iter().map(|&b| usize::from(b)).sum::<usize>();
        assert_eq!(count(&DC_LUMA_BITS), DC_VALUES.len());
        assert_eq!(count(&DC_CHROMA_BITS), DC_VALUES.len());
        assert_eq!(count(&AC_LUMA_BITS), AC_LUMA_VALUES.len());
        assert_eq!(count(&AC_CHROMA_BITS), AC_CHROMA_VALUES.len());
        let mut seen = [false; 64];
        for &n in &ZIGZAG {
            assert!(!seen[n]);
            seen[n] = true;
        }
        // Every symbol the encoder can ask for has a code.
        let ac = Huffman::new(&AC_LUMA_BITS, &AC_LUMA_VALUES);
        for run in 0..16u8 {
            for size in 1..=10u8 {
                assert_ne!(ac.codes[usize::from((run << 4) | size)].1, 0);
            }
        }
        assert_ne!(ac.codes[0xF0].1, 0);
        assert_ne!(ac.codes[0].1, 0);
    }

    #[test]
    fn categories_and_magnitudes() {
        assert_eq!(category(0), 0);
        assert_eq!(category(1), 1);
        assert_eq!(category(-1), 1);
        assert_eq!(category(-3), 2);
        assert_eq!(category(1023), 10);
        assert_eq!(magnitude_bits(5, 3), 0b101);
        assert_eq!(magnitude_bits(-5, 3), 0b010);
        assert_eq!(magnitude_bits(-1, 1), 0);
    }

    #[test]
    fn quality_scales_the_tables() {
        assert_eq!(scaled_table(&LUMA_QUANT, 50), LUMA_QUANT);
        assert!(scaled_table(&LUMA_QUANT, 100).iter().all(|&q| q == 1));
        assert_eq!(scaled_table(&LUMA_QUANT, 70)[0], 10);
        assert!(scaled_table(&CHROMA_QUANT, 1).iter().all(|&q| q == 255));
    }

    #[test]
    fn stuffing_follows_every_ff_byte() {
        let mut writer = BitWriter {
            out: Vec::new(),
            bits: 0,
            count: 0,
        };
        writer.put(0xFF, 8);
        writer.put(0b1, 1);
        writer.finish();
        assert_eq!(writer.out, vec![0xFF, 0x00, 0xFF, 0x00]);
    }

    #[test]
    fn output_has_the_jfif_structure() {
        let data = encode(&picture(37, 21, page), 70).unwrap();
        assert_eq!(&data[..4], &[0xFF, 0xD8, 0xFF, 0xE0]);
        assert_eq!(&data[6..11], b"JFIF\0");
        assert_eq!(&data[data.len() - 2..], &[0xFF, 0xD9]);
        let sof = data.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        assert_eq!(&data[sof + 5..sof + 9], &[0, 21, 0, 37]);
        assert!(encode(&picture(1, 1, |_, _| [9, 9, 9]), 70).is_some());
        let empty = PixelBuffer::from_bgrx(0, 0, 0, Arc::new(Vec::new()));
        assert!(encode(&empty, 70).is_none());
    }

    /// Decodes with ffmpeg when it is installed (the Linux development container has it) and
    /// compares with the source picture.
    #[test]
    fn ffmpeg_decodes_what_was_encoded() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        if Command::new("ffmpeg").arg("-version").output().is_err() {
            eprintln!("ffmpeg not installed: decode check skipped");
            return;
        }
        // Grey strokes only: 4:2:0 chroma loses nothing, so a high quality is near exact.
        let ink = |x: usize, y: usize| if y < 6 { [235; 3] } else { page(x, y) };
        let smooth = |x: usize, y: usize| [(x * 3 % 256) as u8, (y * 2 % 256) as u8, 128];
        // Size, picture, quality and the largest mean error per channel allowed.
        type Paint<'a> = &'a dyn Fn(usize, usize) -> [u8; 3];
        let cases: [(usize, usize, Paint, u8, f64); 6] = [
            (360, 240, &page, 70, 12.0),
            (37, 21, &page, 70, 14.0),
            (17, 16, &ink, 95, 3.0),
            (85, 77, &smooth, 70, 3.0),
            (1, 1, &smooth, 70, 3.0),
            (
                64,
                48,
                &|x, y| {
                    if (x / 8 + y / 8) % 2 == 0 {
                        [250, 20, 20]
                    } else {
                        [20, 20, 250]
                    }
                },
                90,
                6.0,
            ),
        ];
        for (width, height, paint, quality, most) in cases {
            let source = picture(width, height, paint);
            let data = encode(&source, quality).unwrap();
            let mut child = Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-f",
                    "image2pipe",
                    "-c:v",
                    "mjpeg",
                    "-i",
                    "-",
                ])
                .args(["-f", "rawvideo", "-pix_fmt", "bgr0", "-"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(&data).unwrap();
            let decoded = child.wait_with_output().unwrap();
            assert!(
                decoded.status.success(),
                "{}",
                String::from_utf8_lossy(&decoded.stderr)
            );
            assert_eq!(decoded.stdout.len(), width * height * 4, "{width}x{height}");
            // ffmpeg's colour conversion leaves the last column of an odd width black.
            let compared = if width > 1 { width / 2 * 2 } else { width };
            let mut total = 0u64;
            for y in 0..height {
                for x in 0..compared {
                    let at = (y * width + x) * 4;
                    for c in 0..3 {
                        let (d, s) = (decoded.stdout[at + c], source.bytes()[at + c]);
                        total += u64::from(d.abs_diff(s));
                    }
                }
            }
            let mean = total as f64 / (compared * height * 3) as f64;
            assert!(
                mean < most,
                "{width}x{height} q{quality}: mean error {mean:.2}"
            );
            if (width, height, quality) == (360, 240, 70) {
                assert!(data.len() < 60_000, "{} bytes", data.len());
            }
        }
    }
}
