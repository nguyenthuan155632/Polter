//! The few SPA pods the capture stream sends and reads, written and parsed by hand (libspa's pod
//! builder and parser are inline C functions, so they are not in any library to load).
//!
//! A pod is a 32-bit size and type followed by the body, padded to 8 bytes. All values are in
//! native byte order.

// Basic pod types (spa/utils/type.h).
pub const TYPE_ID: u32 = 3;
pub const TYPE_INT: u32 = 4;
pub const TYPE_RECTANGLE: u32 = 10;
pub const TYPE_FRACTION: u32 = 11;
pub const TYPE_OBJECT: u32 = 15;
pub const TYPE_CHOICE: u32 = 19;

// Object types.
pub const OBJECT_FORMAT: u32 = 0x40003;
pub const OBJECT_PARAM_BUFFERS: u32 = 0x40004;
pub const OBJECT_PARAM_META: u32 = 0x40005;

// Param ids (spa/param/param.h).
pub const PARAM_ENUM_FORMAT: u32 = 3;
pub const PARAM_FORMAT: u32 = 4;
pub const PARAM_BUFFERS: u32 = 5;
pub const PARAM_META: u32 = 6;

// Format keys.
pub const FORMAT_MEDIA_TYPE: u32 = 1;
pub const FORMAT_MEDIA_SUBTYPE: u32 = 2;
pub const FORMAT_VIDEO_FORMAT: u32 = 0x20001;
pub const FORMAT_VIDEO_MODIFIER: u32 = 0x20002;
pub const FORMAT_VIDEO_SIZE: u32 = 0x20003;
pub const FORMAT_VIDEO_FRAMERATE: u32 = 0x20004;
pub const MEDIA_TYPE_VIDEO: u32 = 2;
pub const MEDIA_SUBTYPE_RAW: u32 = 1;

// Video formats (spa/param/video/raw.h).
pub const VIDEO_RGBX: u32 = 7;
pub const VIDEO_BGRX: u32 = 8;
pub const VIDEO_RGBA: u32 = 11;
pub const VIDEO_BGRA: u32 = 12;
pub const VIDEO_ARGB: u32 = 13;
pub const VIDEO_ABGR: u32 = 14;

// Buffers and meta keys.
pub const BUFFERS_BUFFERS: u32 = 1;
pub const BUFFERS_BLOCKS: u32 = 2;
pub const BUFFERS_DATA_TYPE: u32 = 6;
pub const META_TYPE: u32 = 1;
pub const META_SIZE: u32 = 2;

// Meta types (spa/buffer/meta.h) and data types (spa/buffer/buffer.h).
pub const META_HEADER: u32 = 1;
pub const META_VIDEO_CROP: u32 = 2;
pub const META_CURSOR: u32 = 5;
pub const DATA_MEM_PTR: u32 = 1;
pub const DATA_MEM_FD: u32 = 2;

const CHOICE_RANGE: u32 = 1;
const CHOICE_ENUM: u32 = 3;
const CHOICE_FLAGS: u32 = 4;

/// Sizes of the metadata structures (spa/buffer/meta.h).
pub const META_HEADER_SIZE: usize = 32;
pub const META_REGION_SIZE: usize = 16;
pub const META_CURSOR_SIZE: usize = 28;
pub const META_BITMAP_SIZE: usize = 20;

/// Bytes of cursor metadata for a cursor bitmap of the given size (32-bit pixels).
pub fn cursor_meta_size(w: u32, h: u32) -> i32 {
    (META_CURSOR_SIZE + META_BITMAP_SIZE + (w as usize) * (h as usize) * 4) as i32
}

/// Writes pods into a byte buffer that is kept 8-byte aligned for libpipewire.
#[derive(Default)]
pub struct Builder {
    words: Vec<u64>,
    len: usize,
}

impl Builder {
    fn push(&mut self, bytes: &[u8]) {
        let end = self.len + bytes.len();
        self.words.resize(end.div_ceil(8), 0);
        let buf = as_bytes_mut(&mut self.words);
        buf[self.len..end].copy_from_slice(bytes);
        self.len = end;
    }

    fn pad(&mut self) {
        let to = self.len.div_ceil(8) * 8;
        self.words.resize(to / 8, 0);
        self.len = to;
    }

    fn u32(&mut self, v: u32) {
        self.push(&v.to_ne_bytes());
    }

    fn header(&mut self, size: u32, ty: u32) {
        self.u32(size);
        self.u32(ty);
    }

    /// Starts a pod whose size is patched by `end`.
    fn begin(&mut self, ty: u32) -> usize {
        let at = self.len;
        self.header(0, ty);
        at
    }

    fn end(&mut self, at: usize) {
        let size = (self.len - at - 8) as u32;
        as_bytes_mut(&mut self.words)[at..at + 4].copy_from_slice(&size.to_ne_bytes());
    }

    pub fn id(&mut self, v: u32) {
        self.header(4, TYPE_ID);
        self.u32(v);
        self.pad();
    }

    pub fn int(&mut self, v: i32) {
        self.header(4, TYPE_INT);
        self.push(&v.to_ne_bytes());
        self.pad();
    }

    /// A choice pod: `kind` with values of one type, each `size` bytes, written by `values`.
    fn choice(&mut self, kind: u32, child_type: u32, child_size: u32, values: &[&[u8]]) {
        let at = self.begin(TYPE_CHOICE);
        self.u32(kind);
        self.u32(0);
        self.header(child_size, child_type);
        for v in values {
            self.push(v);
        }
        self.end(at);
        self.pad();
    }

    pub fn enum_ids(&mut self, default: u32, alternatives: &[u32]) {
        let mut vals: Vec<[u8; 4]> = vec![default.to_ne_bytes()];
        vals.extend(alternatives.iter().map(|v| v.to_ne_bytes()));
        let refs: Vec<&[u8]> = vals.iter().map(|v| &v[..]).collect();
        self.choice(CHOICE_ENUM, TYPE_ID, 4, &refs);
    }

    pub fn int_range(&mut self, default: i32, min: i32, max: i32) {
        let vals = [default.to_ne_bytes(), min.to_ne_bytes(), max.to_ne_bytes()];
        let refs: Vec<&[u8]> = vals.iter().map(|v| &v[..]).collect();
        self.choice(CHOICE_RANGE, TYPE_INT, 4, &refs);
    }

    pub fn int_flags(&mut self, flags: i32) {
        self.choice(CHOICE_FLAGS, TYPE_INT, 4, &[&flags.to_ne_bytes()]);
    }

    pub fn rect_range(&mut self, default: (u32, u32), min: (u32, u32), max: (u32, u32)) {
        let pair = |(a, b): (u32, u32)| {
            let mut v = [0u8; 8];
            v[..4].copy_from_slice(&a.to_ne_bytes());
            v[4..].copy_from_slice(&b.to_ne_bytes());
            v
        };
        let vals = [pair(default), pair(min), pair(max)];
        let refs: Vec<&[u8]> = vals.iter().map(|v| &v[..]).collect();
        self.choice(CHOICE_RANGE, TYPE_RECTANGLE, 8, &refs);
    }

    pub fn fraction_range(&mut self, default: (u32, u32), min: (u32, u32), max: (u32, u32)) {
        let pair = |(a, b): (u32, u32)| {
            let mut v = [0u8; 8];
            v[..4].copy_from_slice(&a.to_ne_bytes());
            v[4..].copy_from_slice(&b.to_ne_bytes());
            v
        };
        let vals = [pair(default), pair(min), pair(max)];
        let refs: Vec<&[u8]> = vals.iter().map(|v| &v[..]).collect();
        self.choice(CHOICE_RANGE, TYPE_FRACTION, 8, &refs);
    }

    /// Writes an object pod; `props` adds the properties with `prop`.
    pub fn object(&mut self, ty: u32, id: u32, props: impl FnOnce(&mut Props<'_>)) -> usize {
        let at = self.begin(TYPE_OBJECT);
        self.u32(ty);
        self.u32(id);
        props(&mut Props { b: self });
        self.end(at);
        at
    }

    /// The finished pods as 8-byte aligned memory, and their length in bytes.
    pub fn finish(self) -> (Vec<u64>, usize) {
        (self.words, self.len)
    }
}

/// Adds properties to an object being built.
pub struct Props<'a> {
    b: &'a mut Builder,
}

impl Props<'_> {
    pub fn prop(&mut self, key: u32, value: impl FnOnce(&mut Builder)) {
        self.b.u32(key);
        self.b.u32(0);
        value(self.b);
    }
}

fn as_bytes_mut(words: &mut [u64]) -> &mut [u8] {
    let len = std::mem::size_of_val(words);
    // SAFETY: u64 storage is valid as bytes; the slice covers exactly the same memory.
    unsafe { std::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), len) }
}

pub fn as_bytes(words: &[u64]) -> &[u8] {
    let len = std::mem::size_of_val(words);
    // SAFETY: u64 storage is valid as bytes; the slice covers exactly the same memory.
    unsafe { std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), len) }
}

/// The pods the stream offers when it connects: one EnumFormat per supported pixel format
/// order, shared memory only (no modifier, so producers do not pick DMA-BUF).
pub fn enum_formats() -> (Vec<u64>, Vec<usize>) {
    enum_formats_sized(None)
}

/// As [`enum_formats`], with the picture size fixed at `size` when given: the consumer of a
/// virtual monitor's stream (Mutter's `RecordVirtual`) chooses the monitor's size this way.
pub fn enum_formats_sized(size: Option<(u32, u32)>) -> (Vec<u64>, Vec<usize>) {
    let mut b = Builder::default();
    let at = b.object(OBJECT_FORMAT, PARAM_ENUM_FORMAT, |p| {
        p.prop(FORMAT_MEDIA_TYPE, |b| b.id(MEDIA_TYPE_VIDEO));
        p.prop(FORMAT_MEDIA_SUBTYPE, |b| b.id(MEDIA_SUBTYPE_RAW));
        p.prop(FORMAT_VIDEO_FORMAT, |b| {
            b.enum_ids(
                VIDEO_BGRX,
                &[VIDEO_BGRX, VIDEO_RGBX, VIDEO_BGRA, VIDEO_RGBA],
            )
        });
        p.prop(FORMAT_VIDEO_SIZE, |b| match size {
            Some(fixed) => b.rect_range(fixed, fixed, fixed),
            None => b.rect_range((1920, 1080), (1, 1), (16384, 16384)),
        });
        p.prop(FORMAT_VIDEO_FRAMERATE, |b| {
            b.fraction_range((60, 1), (0, 1), (1000, 1))
        });
    });
    let (words, _) = b.finish();
    (words, vec![at])
}

/// Buffer and metadata requirements sent once the format is known.
pub fn buffer_params(cursor: bool) -> (Vec<u64>, Vec<usize>) {
    let mut b = Builder::default();
    let mut offsets = vec![b.object(OBJECT_PARAM_BUFFERS, PARAM_BUFFERS, |p| {
        p.prop(BUFFERS_BUFFERS, |b| b.int_range(8, 2, 32));
        p.prop(BUFFERS_BLOCKS, |b| b.int(1));
        p.prop(BUFFERS_DATA_TYPE, |b| {
            b.int_flags((1 << DATA_MEM_PTR) | (1 << DATA_MEM_FD))
        });
    })];
    offsets.push(b.object(OBJECT_PARAM_META, PARAM_META, |p| {
        p.prop(META_TYPE, |b| b.id(META_HEADER));
        p.prop(META_SIZE, |b| b.int(META_HEADER_SIZE as i32));
    }));
    offsets.push(b.object(OBJECT_PARAM_META, PARAM_META, |p| {
        p.prop(META_TYPE, |b| b.id(META_VIDEO_CROP));
        p.prop(META_SIZE, |b| b.int(META_REGION_SIZE as i32));
    }));
    if cursor {
        offsets.push(b.object(OBJECT_PARAM_META, PARAM_META, |p| {
            p.prop(META_TYPE, |b| b.id(META_CURSOR));
            p.prop(META_SIZE, |b| {
                b.int_range(
                    cursor_meta_size(64, 64),
                    cursor_meta_size(1, 1),
                    cursor_meta_size(512, 512),
                )
            });
        }));
    }
    let (words, _) = b.finish();
    (words, offsets)
}

/// The negotiated video format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoFormat {
    pub format: u32,
    pub width: u32,
    pub height: u32,
    /// Whether a DRM modifier was negotiated (DMA-BUF), which this crate cannot read.
    pub modifier: bool,
}

/// A parsed value of a pod, enough for formats.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Parsed {
    Id(u32),
    Rect(u32, u32),
    Other,
}

fn read_u32(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_ne_bytes([s[0], s[1], s[2], s[3]]))
}

/// Reads the value of one pod (first value of a choice) from `b`, which starts at its header.
fn read_value(b: &[u8]) -> Option<Parsed> {
    let size = read_u32(b, 0)? as usize;
    let ty = read_u32(b, 4)?;
    let body = b.get(8..8usize.checked_add(size)?)?;
    Some(match ty {
        TYPE_ID if size >= 4 => Parsed::Id(read_u32(body, 0)?),
        TYPE_RECTANGLE if size >= 8 => Parsed::Rect(read_u32(body, 0)?, read_u32(body, 4)?),
        TYPE_CHOICE => {
            // body: choice type, flags, child pod header, values.
            let child_size = read_u32(body, 8)? as usize;
            let child_type = read_u32(body, 12)?;
            let first = body.get(16..16usize.checked_add(child_size)?)?;
            if read_u32(body, 0)? > CHOICE_FLAGS {
                return Some(Parsed::Other);
            }
            match child_type {
                TYPE_ID if child_size >= 4 => Parsed::Id(read_u32(first, 0)?),
                TYPE_RECTANGLE if child_size >= 8 => {
                    Parsed::Rect(read_u32(first, 0)?, read_u32(first, 4)?)
                }
                _ => Parsed::Other,
            }
        }
        _ => Parsed::Other,
    })
}

/// Parses a Format object. `None` if it is not a raw video format with a size.
pub fn parse_format(pod: &[u8]) -> Option<VideoFormat> {
    let size = read_u32(pod, 0)? as usize;
    if read_u32(pod, 4)? != TYPE_OBJECT || size < 8 {
        return None;
    }
    let body = pod.get(8..8 + size)?;
    let mut fmt = VideoFormat {
        format: 0,
        width: 0,
        height: 0,
        modifier: false,
    };
    let (mut media_type, mut subtype) = (0, 0);
    let mut at = 8; // after object type and id
    while at + 16 <= body.len() {
        let key = read_u32(body, at)?;
        let value = body.get(at + 8..)?;
        let vsize = read_u32(value, 0)? as usize;
        let parsed = read_value(value)?;
        match (key, parsed) {
            (FORMAT_MEDIA_TYPE, Parsed::Id(v)) => media_type = v,
            (FORMAT_MEDIA_SUBTYPE, Parsed::Id(v)) => subtype = v,
            (FORMAT_VIDEO_FORMAT, Parsed::Id(v)) => fmt.format = v,
            (FORMAT_VIDEO_SIZE, Parsed::Rect(w, h)) => (fmt.width, fmt.height) = (w, h),
            (FORMAT_VIDEO_MODIFIER, _) => fmt.modifier = true,
            _ => {}
        }
        at += 8 + (8 + vsize).div_ceil(8) * 8;
    }
    (media_type == MEDIA_TYPE_VIDEO
        && subtype == MEDIA_SUBTYPE_RAW
        && fmt.width > 0
        && fmt.height > 0)
        .then_some(fmt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enum_format_layout_matches_libspa() {
        let (words, offsets) = enum_formats();
        let bytes = as_bytes(&words);
        assert_eq!(offsets, vec![0]);
        assert_eq!(read_u32(bytes, 4), Some(TYPE_OBJECT));
        let size = read_u32(bytes, 0).unwrap() as usize;
        assert_eq!(size + 8, bytes.len());
        assert_eq!(read_u32(bytes, 8), Some(OBJECT_FORMAT));
        assert_eq!(read_u32(bytes, 12), Some(PARAM_ENUM_FORMAT));
        // First property: mediaType = Id video, laid out as libspa's builder does.
        assert_eq!(read_u32(bytes, 16), Some(FORMAT_MEDIA_TYPE));
        assert_eq!(read_u32(bytes, 20), Some(0));
        assert_eq!(read_u32(bytes, 24), Some(4));
        assert_eq!(read_u32(bytes, 28), Some(TYPE_ID));
        assert_eq!(read_u32(bytes, 32), Some(MEDIA_TYPE_VIDEO));
        // Format choice: enum of 5 ids, child size 4, body 16 + 20 bytes.
        let fmt_at = 16 + 24 + 24;
        assert_eq!(read_u32(bytes, fmt_at), Some(FORMAT_VIDEO_FORMAT));
        assert_eq!(read_u32(bytes, fmt_at + 8), Some(16 + 20));
        assert_eq!(read_u32(bytes, fmt_at + 12), Some(TYPE_CHOICE));
        assert_eq!(read_u32(bytes, fmt_at + 16), Some(CHOICE_ENUM));
        assert_eq!(read_u32(bytes, fmt_at + 24), Some(4));
        assert_eq!(read_u32(bytes, fmt_at + 28), Some(TYPE_ID));
        assert_eq!(read_u32(bytes, fmt_at + 32), Some(VIDEO_BGRX));
    }

    #[test]
    fn negotiated_format_parses() {
        let mut b = Builder::default();
        b.object(OBJECT_FORMAT, PARAM_FORMAT, |p| {
            p.prop(FORMAT_MEDIA_TYPE, |b| b.id(MEDIA_TYPE_VIDEO));
            p.prop(FORMAT_MEDIA_SUBTYPE, |b| b.id(MEDIA_SUBTYPE_RAW));
            p.prop(FORMAT_VIDEO_FORMAT, |b| b.id(VIDEO_RGBX));
            p.prop(FORMAT_VIDEO_SIZE, |b| {
                b.rect_range((2560, 1440), (2560, 1440), (2560, 1440))
            });
            p.prop(FORMAT_VIDEO_FRAMERATE, |b| {
                b.fraction_range((0, 1), (0, 1), (0, 1))
            });
        });
        let (words, len) = b.finish();
        let f = parse_format(&as_bytes(&words)[..len]).unwrap();
        assert_eq!(
            f,
            VideoFormat {
                format: VIDEO_RGBX,
                width: 2560,
                height: 1440,
                modifier: false
            }
        );
    }

    #[test]
    fn truncated_pods_do_not_panic() {
        let (words, _) = enum_formats();
        let bytes = as_bytes(&words);
        for cut in 0..bytes.len() {
            let _ = parse_format(&bytes[..cut]);
        }
        let mut bad = bytes.to_vec();
        for i in (0..bad.len()).step_by(4) {
            let saved = bad[i];
            bad[i] = 0xff;
            let _ = parse_format(&bad);
            bad[i] = saved;
        }
        assert!(
            parse_format(bytes).is_some(),
            "EnumFormat with a choice size still parses"
        );
    }

    #[test]
    fn sized_enum_format_fixes_the_size() {
        let (words, _) = enum_formats_sized(Some((1170, 2532)));
        let f = parse_format(as_bytes(&words)).unwrap();
        assert_eq!((f.width, f.height), (1170, 2532));
        let (words, _) = enum_formats();
        let f = parse_format(as_bytes(&words)).unwrap();
        assert_eq!((f.width, f.height), (1920, 1080));
    }

    #[test]
    fn buffer_params_have_cursor_meta_when_asked() {
        assert_eq!(buffer_params(false).1.len(), 3);
        let (words, offsets) = buffer_params(true);
        assert_eq!(offsets.len(), 4);
        let bytes = as_bytes(&words);
        for &at in &offsets {
            assert_eq!(read_u32(bytes, at + 4), Some(TYPE_OBJECT));
        }
        assert_eq!(read_u32(bytes, offsets[3] + 8), Some(OBJECT_PARAM_META));
    }
}
