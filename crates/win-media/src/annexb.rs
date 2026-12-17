//! H.264 / HEVC bitstream handling: Annex B parsing, length-prefixed (AVCC/HVCC) conversion,
//! and an access-unit normaliser that guarantees parameter sets in front of every IDR.
//!
//! Media Foundation encoders differ: most write Annex B with SPS/PPS only on the first IDR,
//! some put the parameter sets only in `MF_MT_MPEG_SEQUENCE_HEADER`, a few emit access unit
//! delimiters or filler. The viewer needs every IDR to be decodable on its own.

/// Video codec of a bitstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    /// H.264 / AVC.
    H264,
    /// H.265 / HEVC.
    Hevc,
}

/// Splits Annex B data into NAL units (without start codes). Bytes before the first start code
/// are ignored; trailing zero bytes of a NAL (part of the next 4-byte start code) are dropped.
pub fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (k, &s) in starts.iter().enumerate() {
        let mut end = if k + 1 < starts.len() {
            starts[k + 1] - 3
        } else {
            data.len()
        };
        while end > s && data[end - 1] == 0 {
            end -= 1;
        }
        if end > s {
            out.push(&data[s..end]);
        }
    }
    out
}

/// Whether `data` starts with an Annex B start code.
pub fn is_annexb(data: &[u8]) -> bool {
    data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])
}

/// Splits length-prefixed data (`len_size` bytes, big endian) into NAL units; `None` if the
/// lengths do not tile the buffer exactly.
pub fn length_prefixed_units(data: &[u8], len_size: usize) -> Option<Vec<&[u8]>> {
    if !(1..=4).contains(&len_size) {
        return None;
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        if i + len_size > data.len() {
            return None;
        }
        let len = data[i..i + len_size]
            .iter()
            .fold(0usize, |a, &b| (a << 8) | usize::from(b));
        i += len_size;
        if len == 0 || i + len > data.len() {
            return None;
        }
        out.push(&data[i..i + len]);
        i += len;
    }
    Some(out)
}

/// NAL unit type of a NAL (first header byte(s)).
pub fn nal_type(codec: Codec, nal: &[u8]) -> u8 {
    match (codec, nal.first()) {
        (_, None) => 0xff,
        (Codec::H264, Some(b)) => b & 0x1f,
        (Codec::Hevc, Some(b)) => (b >> 1) & 0x3f,
    }
}

/// Role of a NAL unit for access-unit assembly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NalKind {
    /// Video parameter set (HEVC).
    Vps,
    /// Sequence parameter set.
    Sps,
    /// Picture parameter set.
    Pps,
    /// Slice of an IDR (H.264) or IRAP (HEVC) picture.
    KeySlice,
    /// Any other slice.
    Slice,
    /// Access unit delimiter.
    Delimiter,
    /// Filler data.
    Filler,
    /// SEI and everything else.
    Other,
}

/// Classifies a NAL unit.
pub fn nal_kind(codec: Codec, nal: &[u8]) -> NalKind {
    let t = nal_type(codec, nal);
    match codec {
        Codec::H264 => match t {
            7 => NalKind::Sps,
            8 => NalKind::Pps,
            5 => NalKind::KeySlice,
            1..=4 => NalKind::Slice,
            9 => NalKind::Delimiter,
            12 => NalKind::Filler,
            _ => NalKind::Other,
        },
        Codec::Hevc => match t {
            32 => NalKind::Vps,
            33 => NalKind::Sps,
            34 => NalKind::Pps,
            16..=21 => NalKind::KeySlice,
            0..=9 => NalKind::Slice,
            35 => NalKind::Delimiter,
            38 => NalKind::Filler,
            _ => NalKind::Other,
        },
    }
}

/// Result of normalising one access unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AuInfo {
    /// Contains an IDR/IRAP slice.
    pub key: bool,
    /// Parameter sets were inserted from the cache.
    pub inserted_parameter_sets: bool,
    /// Contains at least one slice.
    pub has_picture: bool,
}

/// Remembers the latest parameter sets and writes access units that always carry them in
/// front of a key picture.
#[derive(Debug, Clone)]
pub struct AccessUnitWriter {
    codec: Codec,
    vps: Option<Vec<u8>>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
}

const START: [u8; 4] = [0, 0, 0, 1];

impl AccessUnitWriter {
    /// A writer for `codec` with no parameter sets yet.
    pub fn new(codec: Codec) -> AccessUnitWriter {
        AccessUnitWriter {
            codec,
            vps: None,
            sps: None,
            pps: None,
        }
    }

    /// Codec of this writer.
    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// Whether every parameter set the codec needs is known.
    pub fn has_parameter_sets(&self) -> bool {
        self.sps.is_some()
            && self.pps.is_some()
            && (self.codec == Codec::H264 || self.vps.is_some())
    }

    /// The cached SPS, if any.
    pub fn sps(&self) -> Option<&[u8]> {
        self.sps.as_deref()
    }

    fn remember(&mut self, kind: NalKind, nal: &[u8]) {
        let slot = match kind {
            NalKind::Vps => &mut self.vps,
            NalKind::Sps => &mut self.sps,
            NalKind::Pps => &mut self.pps,
            _ => return,
        };
        *slot = Some(nal.to_vec());
    }

    /// Learns parameter sets from a codec private blob (`MF_MT_MPEG_SEQUENCE_HEADER`) in
    /// Annex B or 4-byte length-prefixed form.
    pub fn learn(&mut self, blob: &[u8]) {
        let units = if is_annexb(blob) {
            nal_units(blob)
        } else {
            length_prefixed_units(blob, 4).unwrap_or_default()
        };
        for nal in units {
            let kind = nal_kind(self.codec, nal);
            self.remember(kind, nal);
        }
    }

    /// Normalises an encoder output buffer into `out` (cleared first) as Annex B with 4-byte
    /// start codes: delimiters and filler are dropped, parameter sets are remembered, and the
    /// cached ones are put in front of a key picture that lacks them.
    pub fn write(&mut self, data: &[u8], out: &mut Vec<u8>) -> AuInfo {
        out.clear();
        let units = if is_annexb(data) {
            nal_units(data)
        } else {
            length_prefixed_units(data, 4).unwrap_or_else(|| nal_units(data))
        };
        let mut info = AuInfo::default();
        let (mut has_vps, mut has_sps, mut has_pps) = (false, false, false);
        for nal in &units {
            match nal_kind(self.codec, nal) {
                NalKind::KeySlice => {
                    info.key = true;
                    info.has_picture = true;
                }
                NalKind::Slice => info.has_picture = true,
                NalKind::Vps => has_vps = true,
                NalKind::Sps => has_sps = true,
                NalKind::Pps => has_pps = true,
                _ => {}
            }
        }
        let need_vps = self.codec == Codec::Hevc;
        let missing = !has_sps || !has_pps || (need_vps && !has_vps);
        // The unit's own sets replace the cached ones before anything is written.
        for nal in &units {
            let kind = nal_kind(self.codec, nal);
            self.remember(kind, nal);
        }
        let rebuild = info.key && missing && self.has_parameter_sets();
        if rebuild {
            // All sets in VPS, SPS, PPS order, so each one's dependencies come first.
            let sets = [&self.vps, &self.sps, &self.pps];
            for nal in sets.into_iter().flatten() {
                out.extend_from_slice(&START);
                out.extend_from_slice(nal);
            }
            info.inserted_parameter_sets = true;
        }
        for nal in units {
            let kind = nal_kind(self.codec, nal);
            let skip = matches!(kind, NalKind::Delimiter | NalKind::Filler)
                || (rebuild && matches!(kind, NalKind::Vps | NalKind::Sps | NalKind::Pps));
            if skip {
                continue;
            }
            out.extend_from_slice(&START);
            out.extend_from_slice(nal);
        }
        info
    }
}

/// Removes emulation prevention bytes (`00 00 03` -> `00 00`).
pub fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

/// `profile_idc`, constraint flags and `level_idc` of an H.264 SPS: the three bytes of an SDP
/// `profile-level-id`.
pub fn h264_profile_level(sps: &[u8]) -> Option<[u8; 3]> {
    if sps.len() < 4 || nal_type(Codec::H264, sps) != 7 {
        return None;
    }
    let raw = unescape(&sps[1..4.min(sps.len())]);
    Some([raw[0], *raw.get(1)?, *raw.get(2)?])
}

/// `general_profile_idc` and `general_level_idc` of an HEVC SPS (`level-id` in SDP terms).
pub fn hevc_profile_level(sps: &[u8]) -> Option<(u8, u8)> {
    if sps.len() < 3 || nal_type(Codec::Hevc, sps) != 33 {
        return None;
    }
    let raw = unescape(&sps[2..]);
    // sps_video_parameter_set_id(4) max_sub_layers_minus1(3) temporal_id_nesting(1), then
    // profile_tier_level: profile_space(2) tier(1) profile_idc(5), 32 compat flags, 48 bits of
    // constraint flags, level_idc(8).
    let profile = raw.get(1)? & 0x1f;
    let level = *raw.get(12)?;
    Some((profile, level))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPS: [u8; 5] = [0x67, 0x64, 0x00, 0x1f, 0xac];
    const PPS: [u8; 3] = [0x68, 0xee, 0x3c];
    const IDR: [u8; 3] = [0x65, 0x88, 0x84];
    const P: [u8; 3] = [0x41, 0x9a, 0x02];

    fn annexb(nals: &[&[u8]]) -> Vec<u8> {
        let mut v = Vec::new();
        for (i, n) in nals.iter().enumerate() {
            if i % 2 == 0 {
                v.extend_from_slice(&[0, 0, 0, 1]);
            } else {
                v.extend_from_slice(&[0, 0, 1]);
            }
            v.extend_from_slice(n);
        }
        v
    }

    #[test]
    fn splits_mixed_start_codes() {
        let data = annexb(&[&SPS, &PPS, &IDR]);
        let units = nal_units(&data);
        assert_eq!(units, vec![&SPS[..], &PPS[..], &IDR[..]]);
        assert!(nal_units(&[0, 0]).is_empty());
        assert!(nal_units(&[1, 2, 3]).is_empty());
    }

    #[test]
    fn inserts_parameter_sets_in_later_idrs() {
        let mut w = AccessUnitWriter::new(Codec::H264);
        let mut out = Vec::new();
        let first = w.write(&annexb(&[&[0x09, 0x10], &SPS, &PPS, &IDR]), &mut out);
        assert!(first.key && !first.inserted_parameter_sets);
        assert_eq!(out, annexb4(&[&SPS, &PPS, &IDR]));
        let p = w.write(&annexb(&[&P]), &mut out);
        assert!(!p.key && p.has_picture);
        assert_eq!(out, annexb4(&[&P]));
        let idr = w.write(&annexb(&[&IDR, &[0x0c, 0xff, 0xff]]), &mut out);
        assert!(idr.key && idr.inserted_parameter_sets);
        assert_eq!(out, annexb4(&[&SPS, &PPS, &IDR]));
    }

    fn annexb4(nals: &[&[u8]]) -> Vec<u8> {
        nals.iter()
            .flat_map(|n| [&[0u8, 0, 0, 1][..], n].concat())
            .collect()
    }

    #[test]
    fn learns_from_sequence_header_and_length_prefixed_output() {
        let mut w = AccessUnitWriter::new(Codec::H264);
        w.learn(&annexb(&[&SPS, &PPS]));
        assert!(w.has_parameter_sets());
        let mut avcc = Vec::new();
        avcc.extend_from_slice(&(IDR.len() as u32).to_be_bytes());
        avcc.extend_from_slice(&IDR);
        let mut out = Vec::new();
        let info = w.write(&avcc, &mut out);
        assert!(info.key && info.inserted_parameter_sets);
        assert_eq!(out, annexb4(&[&SPS, &PPS, &IDR]));
        assert!(length_prefixed_units(&[0, 0, 0, 9, 1], 4).is_none());
    }

    #[test]
    fn hevc_needs_vps_too() {
        let vps = [0x40, 0x01, 0x0c];
        let sps = [
            0x42, 0x01, 0x01, 0x01, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 0x99,
        ];
        let pps = [0x44, 0x01, 0xc1];
        let idr = [0x26, 0x01, 0xaf]; // IDR_W_RADL
        let trail = [0x02, 0x01, 0xd0];
        let mut w = AccessUnitWriter::new(Codec::Hevc);
        let mut out = Vec::new();
        w.write(&annexb(&[&vps, &sps, &pps, &idr]), &mut out);
        assert!(w.has_parameter_sets());
        assert!(!w.write(&annexb(&[&trail]), &mut out).key);
        let info = w.write(&annexb(&[&sps, &idr]), &mut out);
        assert!(info.key && info.inserted_parameter_sets);
        // VPS and PPS were missing: all sets in dependency order, then the slice.
        assert_eq!(
            nal_units(&out),
            vec![&vps[..], &sps[..], &pps[..], &idr[..]]
        );
        assert_eq!(hevc_profile_level(&sps), Some((1, 0x99)));
    }

    #[test]
    fn profile_level_and_unescape() {
        assert_eq!(h264_profile_level(&SPS), Some([0x64, 0x00, 0x1f]));
        assert_eq!(unescape(&[0, 0, 3, 1, 0, 0, 3]), vec![0, 0, 1, 0, 0]);
        assert_eq!(h264_profile_level(&PPS), None);
    }
}
