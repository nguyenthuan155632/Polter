//! Conversion of a WASAPI mix format (any rate, channel layout and sample type) to 48 kHz
//! stereo Int16. Used when the audio engine does not convert for us.

/// Sample type of the captured stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleKind {
    /// IEEE float, 32 bits.
    F32,
    /// Signed integer of this many valid bits in a container of `bytes` bytes.
    Int {
        /// Container size in bytes (2, 3 or 4).
        bytes: u16,
    },
}

/// Layout of the captured stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputFormat {
    /// Samples per second per channel.
    pub rate: u32,
    /// Interleaved channels.
    pub channels: u16,
    /// Speaker mask (`SPEAKER_*`), 0 when unknown.
    pub mask: u32,
    /// Sample type.
    pub kind: SampleKind,
}

impl InputFormat {
    /// Bytes per interleaved frame.
    pub fn frame_bytes(&self) -> usize {
        let sample = match self.kind {
            SampleKind::F32 => 4,
            SampleKind::Int { bytes } => usize::from(bytes),
        };
        sample * usize::from(self.channels)
    }

    /// Reads a `WAVEFORMATEX` (or `WAVEFORMATEXTENSIBLE`) from its little-endian bytes, as
    /// `GetMixFormat` returns it. `None` for anything but integer PCM and 32-bit float.
    pub fn parse_wave_format(bytes: &[u8]) -> Option<InputFormat> {
        let u16_at = |i: usize| Some(u16::from_le_bytes(bytes.get(i..i + 2)?.try_into().ok()?));
        let u32_at = |i: usize| Some(u32::from_le_bytes(bytes.get(i..i + 4)?.try_into().ok()?));
        let tag = u16_at(0)?;
        let channels = u16_at(2)?;
        let rate = u32_at(4)?;
        let block_align = u16_at(12)?;
        let extra = u16_at(16)?;
        let (float, mask) = match tag {
            WAVE_FORMAT_PCM => (false, 0),
            WAVE_FORMAT_IEEE_FLOAT => (true, 0),
            WAVE_FORMAT_EXTENSIBLE if extra >= 22 => {
                let sub = bytes.get(24..40)?;
                if sub[4..] != GUID_TAIL {
                    return None;
                }
                let float = match u32::from_le_bytes(sub[..4].try_into().ok()?) {
                    1 => false,
                    3 => true,
                    _ => return None,
                };
                (float, u32_at(20)?)
            }
            _ => return None,
        };
        if channels == 0 || rate == 0 {
            return None;
        }
        let container = block_align / channels;
        let kind = match (float, container) {
            (true, 4) => SampleKind::F32,
            (false, 2..=4) => SampleKind::Int { bytes: container },
            _ => return None,
        };
        Some(InputFormat {
            rate,
            channels,
            mask,
            kind,
        })
    }

    /// Whether this is already 48 kHz stereo Int16.
    pub fn is_target(&self) -> bool {
        self.rate == 48_000 && self.channels == 2 && self.kind == SampleKind::Int { bytes: 2 }
    }
}

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xfffe;
/// Bytes 4..16 of `KSDATAFORMAT_SUBTYPE_PCM` and `_IEEE_FLOAT` (the GUIDs differ only in
/// their first field, the wave format tag): `-0000-0010-8000-00aa00389b71`.
const GUID_TAIL: [u8; 12] = [
    0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];

const FRONT_LEFT: u32 = 0x1;
const FRONT_RIGHT: u32 = 0x2;
const FRONT_CENTER: u32 = 0x4;
const LOW_FREQUENCY: u32 = 0x8;
const BACK_LEFT: u32 = 0x10;
const BACK_RIGHT: u32 = 0x20;
const SIDE_LEFT: u32 = 0x200;
const SIDE_RIGHT: u32 = 0x400;

/// Default speaker mask for a channel count when the format gives none.
fn default_mask(channels: u16) -> u32 {
    match channels {
        1 => FRONT_CENTER,
        2 => FRONT_LEFT | FRONT_RIGHT,
        4 => FRONT_LEFT | FRONT_RIGHT | BACK_LEFT | BACK_RIGHT,
        6 => FRONT_LEFT | FRONT_RIGHT | FRONT_CENTER | LOW_FREQUENCY | BACK_LEFT | BACK_RIGHT,
        8 => {
            FRONT_LEFT
                | FRONT_RIGHT
                | FRONT_CENTER
                | LOW_FREQUENCY
                | BACK_LEFT
                | BACK_RIGHT
                | SIDE_LEFT
                | SIDE_RIGHT
        }
        _ => 0,
    }
}

/// Left and right gains of each input channel for a stereo downmix.
fn downmix_gains(channels: u16, mask: u32) -> Vec<(f32, f32)> {
    const HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;
    let mask = if mask == 0 {
        default_mask(channels)
    } else {
        mask
    };
    if channels == 1 {
        return vec![(1.0, 1.0)];
    }
    let mut gains = Vec::with_capacity(usize::from(channels));
    let mut bit = 1u32;
    for index in 0..channels {
        // Channels beyond the mask (or with no mask) go left/right by parity of position.
        let speaker = loop {
            if bit == 0 || mask == 0 {
                break 0;
            }
            let b = bit;
            bit <<= 1;
            if mask & b != 0 {
                break b;
            }
        };
        let g = match speaker {
            FRONT_LEFT => (1.0, 0.0),
            FRONT_RIGHT => (0.0, 1.0),
            FRONT_CENTER => (HALF, HALF),
            LOW_FREQUENCY => (0.0, 0.0),
            BACK_LEFT | SIDE_LEFT | 0x40 => (HALF, 0.0),
            BACK_RIGHT | SIDE_RIGHT | 0x80 => (0.0, HALF),
            0 if index == 0 => (1.0, 0.0),
            0 if index == 1 => (0.0, 1.0),
            _ => (HALF * 0.5, HALF * 0.5),
        };
        gains.push(g);
    }
    gains
}

/// Streaming converter to 48 kHz stereo Int16 with a linear resampler.
pub struct Converter {
    format: InputFormat,
    gains: Vec<(f32, f32)>,
    /// Source frames advanced per output frame.
    step: f64,
    /// Position of the next output frame, in source frames after `prev`.
    pos: f64,
    /// Last source frame of the previous call, for interpolation across calls.
    prev: (f32, f32),
    primed: bool,
    stereo: Vec<(f32, f32)>,
}

impl Converter {
    /// A converter for `format`.
    pub fn new(format: InputFormat) -> Converter {
        Converter {
            format,
            gains: downmix_gains(format.channels.max(1), format.mask),
            step: f64::from(format.rate.max(1)) / 48_000.0,
            pos: 0.0,
            prev: (0.0, 0.0),
            primed: false,
            stereo: Vec::new(),
        }
    }

    /// Input format.
    pub fn format(&self) -> InputFormat {
        self.format
    }

    fn sample(&self, bytes: &[u8]) -> f32 {
        match self.format.kind {
            SampleKind::F32 => f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            SampleKind::Int { bytes: 2 } => {
                f32::from(i16::from_le_bytes([bytes[0], bytes[1]])) / 32768.0
            }
            SampleKind::Int { bytes: 3 } => {
                let v = i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]]) >> 8;
                v as f32 / 8_388_608.0
            }
            SampleKind::Int { .. } => {
                let v = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                v as f32 / 2_147_483_648.0
            }
        }
    }

    /// Converts `frames` interleaved frames from `data` (silent when `silent`) and appends
    /// 48 kHz stereo Int16 to `out`. Short input is converted as far as it goes.
    pub fn push(&mut self, data: &[u8], frames: usize, silent: bool, out: &mut Vec<i16>) {
        let fb = self.format.frame_bytes();
        let frames = if silent || fb == 0 {
            frames
        } else {
            frames.min(data.len() / fb)
        };
        let sample_bytes = if fb == 0 {
            0
        } else {
            fb / usize::from(self.format.channels.max(1))
        };
        self.stereo.clear();
        self.stereo.reserve(frames);
        for f in 0..frames {
            if silent || fb == 0 {
                self.stereo.push((0.0, 0.0));
                continue;
            }
            let frame = &data[f * fb..(f + 1) * fb];
            let (mut l, mut r) = (0.0f32, 0.0f32);
            for (c, (gl, gr)) in self.gains.iter().enumerate() {
                let s = self.sample(&frame[c * sample_bytes..(c + 1) * sample_bytes]);
                l += s * gl;
                r += s * gr;
            }
            self.stereo.push((l, r));
        }
        if self.stereo.is_empty() {
            return;
        }
        if !self.primed {
            self.prev = self.stereo[0];
            self.primed = true;
        }
        if self.format.rate == 48_000 {
            for &(l, r) in &self.stereo {
                out.push(to_i16(l));
                out.push(to_i16(r));
            }
            self.prev = *self.stereo.last().unwrap_or(&(0.0, 0.0));
            return;
        }
        // Frame k of this call sits at position k + 1 after `prev` (position 0).
        let n = self.stereo.len() as f64;
        while self.pos <= n {
            let i = self.pos.floor();
            let t = (self.pos - i) as f32;
            let i = i as usize;
            let a = if i == 0 {
                self.prev
            } else {
                self.stereo[i - 1]
            };
            let b = if i < self.stereo.len() {
                self.stereo[i]
            } else {
                a
            };
            if i >= self.stereo.len() && t > 0.0 {
                break;
            }
            out.push(to_i16(a.0 + (b.0 - a.0) * t));
            out.push(to_i16(a.1 + (b.1 - a.1) * t));
            self.pos += self.step;
        }
        self.pos -= n;
        self.prev = *self.stereo.last().unwrap_or(&(0.0, 0.0));
    }
}

fn to_i16(v: f32) -> i16 {
    let v = (v * 32768.0).round();
    v.clamp(-32768.0, 32767.0) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f32_bytes(v: &[f32]) -> Vec<u8> {
        v.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    #[test]
    fn stereo_float_48k_passes_through() {
        let fmt = InputFormat {
            rate: 48_000,
            channels: 2,
            mask: 3,
            kind: SampleKind::F32,
        };
        let mut c = Converter::new(fmt);
        let mut out = Vec::new();
        c.push(&f32_bytes(&[0.5, -0.5, 1.5, -2.0]), 2, false, &mut out);
        assert_eq!(out, vec![16384, -16384, 32767, -32768]);
    }

    #[test]
    fn surround_downmix_keeps_front_and_drops_lfe() {
        let fmt = InputFormat {
            rate: 48_000,
            channels: 6,
            mask: 0,
            kind: SampleKind::F32,
        };
        let mut c = Converter::new(fmt);
        let mut out = Vec::new();
        // FL, FR, C, LFE, BL, BR
        c.push(
            &f32_bytes(&[0.25, 0.0, 0.0, 1.0, 0.0, 0.0]),
            1,
            false,
            &mut out,
        );
        assert_eq!(out, vec![8192, 0]);
        out.clear();
        c.push(
            &f32_bytes(&[0.0, 0.0, 0.5, 0.0, 0.0, 0.0]),
            1,
            false,
            &mut out,
        );
        assert_eq!(out[0], out[1]);
        assert!((out[0] - 11585).abs() <= 1);
    }

    #[test]
    fn int24_and_mono() {
        let fmt = InputFormat {
            rate: 48_000,
            channels: 1,
            mask: 0,
            kind: SampleKind::Int { bytes: 3 },
        };
        let mut c = Converter::new(fmt);
        let mut out = Vec::new();
        // 0x400000 = half scale.
        c.push(&[0x00, 0x00, 0x40], 1, false, &mut out);
        assert_eq!(out, vec![16384, 16384]);
    }

    #[test]
    fn resampling_44100_yields_48000_per_second() {
        let fmt = InputFormat {
            rate: 44_100,
            channels: 2,
            mask: 3,
            kind: SampleKind::Int { bytes: 2 },
        };
        let mut c = Converter::new(fmt);
        let mut out = Vec::new();
        // One second in uneven chunks.
        let chunk: Vec<u8> = (0..441).flat_map(|_| [0u8, 0x10, 0, 0x10]).collect();
        for _ in 0..100 {
            c.push(&chunk, 441, false, &mut out);
        }
        let frames = out.len() / 2;
        assert!((47_995..=48_001).contains(&frames), "{frames}");
        assert!(out.iter().all(|&s| s == 0x1000));
    }

    #[test]
    fn silence_flag_and_short_buffers() {
        let fmt = InputFormat {
            rate: 48_000,
            channels: 2,
            mask: 3,
            kind: SampleKind::F32,
        };
        let mut c = Converter::new(fmt);
        let mut out = Vec::new();
        c.push(&[], 480, true, &mut out);
        assert_eq!(out.len(), 960);
        assert!(out.iter().all(|&s| s == 0));
        out.clear();
        // Fewer bytes than frames claims: converts what is there and does not panic.
        c.push(&[0u8; 12], 10, false, &mut out);
        assert_eq!(out.len(), 2);
    }

    fn wave_format(
        tag: u16,
        channels: u16,
        rate: u32,
        block: u16,
        bits: u16,
        extra: u16,
    ) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&tag.to_le_bytes());
        b.extend_from_slice(&channels.to_le_bytes());
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
        b.extend_from_slice(&block.to_le_bytes());
        b.extend_from_slice(&bits.to_le_bytes());
        b.extend_from_slice(&extra.to_le_bytes());
        b
    }

    fn extensible(channels: u16, block: u16, bits: u16, mask: u32, sub: u32) -> Vec<u8> {
        let mut b = wave_format(0xfffe, channels, 48_000, block, bits, 22);
        b.extend_from_slice(&bits.to_le_bytes());
        b.extend_from_slice(&mask.to_le_bytes());
        b.extend_from_slice(&sub.to_le_bytes());
        b.extend_from_slice(&GUID_TAIL);
        b
    }

    #[test]
    fn mix_format_parsing() {
        let f = InputFormat::parse_wave_format(&wave_format(3, 2, 44_100, 8, 32, 0)).unwrap();
        assert_eq!(
            (f.kind, f.rate, f.channels, f.mask),
            (SampleKind::F32, 44_100, 2, 0)
        );
        let f = InputFormat::parse_wave_format(&wave_format(1, 2, 48_000, 4, 16, 0)).unwrap();
        assert!(f.is_target());
        // The common shared-mode mix format: 32-bit float 5.1 in an extensible header.
        let f = InputFormat::parse_wave_format(&extensible(6, 24, 32, 0x3f, 3)).unwrap();
        assert_eq!((f.kind, f.channels, f.mask), (SampleKind::F32, 6, 0x3f));
        let f = InputFormat::parse_wave_format(&extensible(6, 18, 24, 0x3f, 1)).unwrap();
        assert_eq!(f.kind, SampleKind::Int { bytes: 3 });
        // Unknown subformat, truncated extension, zero channels, odd float size: refused.
        assert!(InputFormat::parse_wave_format(&extensible(2, 8, 32, 3, 2)).is_none());
        assert!(InputFormat::parse_wave_format(&extensible(2, 8, 32, 3, 3)[..30]).is_none());
        assert!(InputFormat::parse_wave_format(&wave_format(1, 0, 48_000, 4, 16, 0)).is_none());
        assert!(InputFormat::parse_wave_format(&wave_format(3, 2, 48_000, 16, 64, 0)).is_none());
        assert!(InputFormat::parse_wave_format(&[1, 0, 2]).is_none());
    }
}
