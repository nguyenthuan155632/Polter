//! Colour formats a viewer can ask for beyond the default 8-bit, video-range 4:2:0, the pure
//! decisions that grant them, and what an encoded HEVC stream really holds (read from its
//! sequence parameter set).
//!
//! Every format is opt-in: a session that does not ask for one is encoded exactly as before, and
//! a format is only granted when the viewer's offer advertises a matching HEVC profile and the
//! host's encoder produced it in a hardware session. Anything else falls back to
//! [`ColourFormat::Standard`].

/// The picture format of a session's video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum ColourFormat {
    /// 8-bit 4:2:0, video range (16-235): what every session used before.
    #[default]
    Standard,
    /// 8-bit 4:2:0, full range (0-255): more code values, signalled in the stream's VUI.
    FullRange,
    /// HEVC Main10: 10-bit 4:2:0, video range. Never offered (see [`ColourFormat::OFFERED`]);
    /// kept so the encode bench can measure it.
    TenBit,
    /// HEVC Main 4:4:4 10: 10-bit, chroma at full resolution.
    Chroma444,
}

impl ColourFormat {
    /// Every format, the default first.
    pub const ALL: [ColourFormat; 4] = [
        ColourFormat::Standard,
        ColourFormat::FullRange,
        ColourFormat::TenBit,
        ColourFormat::Chroma444,
    ];

    /// The formats beyond the standard one a host may offer, when its encoder produces them.
    ///
    /// 10-bit 4:2:0 is left out. ScreenCaptureKit documents only 8-bit 4:2:0 and BGRA, and
    /// from either one the encode bench (1440p60, 2-8 Mbps) measured no gain over the standard
    /// format: within 1 dB on luma and gradients, 1.5 dB worse on chroma from BGRA, and it
    /// needs plain rate control. Only a 10-bit 4:2:0 source gained (0.6-1.6 dB on gradients).
    pub const OFFERED: [ColourFormat; 2] = [ColourFormat::FullRange, ColourFormat::Chroma444];

    /// The format a viewer names (`standard`, `full`, `10bit` or `444`); `None` for anything
    /// else.
    pub fn from_name(name: &str) -> Option<ColourFormat> {
        ColourFormat::ALL.into_iter().find(|f| f.name() == name)
    }

    /// The name the viewer and the session stats use.
    pub fn name(self) -> &'static str {
        match self {
            ColourFormat::Standard => "standard",
            ColourFormat::FullRange => "full",
            ColourFormat::TenBit => "10bit",
            ColourFormat::Chroma444 => "444",
        }
    }

    /// Whether only an HEVC stream can carry the format.
    pub fn needs_hevc(self) -> bool {
        matches!(self, ColourFormat::TenBit | ColourFormat::Chroma444)
    }

    /// HEVC `profile-id` (RFC 7798) of the payload type the viewer must offer for the format:
    /// 1 Main, 2 Main10, 4 format range extensions.
    pub fn hevc_profile_id(self) -> i64 {
        match self {
            ColourFormat::Standard | ColourFormat::FullRange => 1,
            ColourFormat::TenBit => 2,
            ColourFormat::Chroma444 => 4,
        }
    }

    /// What the encoded stream should hold.
    pub fn stream_format(self) -> StreamFormat {
        match self {
            ColourFormat::Standard => StreamFormat::new(8, 1, Some(false)),
            ColourFormat::FullRange => StreamFormat::new(8, 1, Some(true)),
            ColourFormat::TenBit => StreamFormat::new(10, 1, Some(false)),
            ColourFormat::Chroma444 => StreamFormat::new(10, 3, None),
        }
    }

    /// The pixel format to capture in: one ScreenCaptureKit documents and delivers itself.
    ///
    /// The hardware encoder takes 8-bit 4:2:0 as it is and encodes it in 8 bits whatever the
    /// profile, so 10-bit and 4:4:4 are captured in BGRA, which VideoToolbox converts to the
    /// profile's own format.
    pub fn capture_format(self) -> CaptureFormat {
        match self {
            ColourFormat::Standard => CaptureFormat::Video420,
            ColourFormat::FullRange => CaptureFormat::Full420,
            ColourFormat::TenBit | ColourFormat::Chroma444 => CaptureFormat::Bgra,
        }
    }

    /// Whether the session may use low-latency rate control. With it, 10-bit and 4:4:4
    /// sessions dropped most frames of a scrolling 1440p60 picture in the encode bench (and
    /// took 40 ms a frame); plain rate control kept every frame (11 ms mean, 15 ms p95).
    pub fn allows_low_latency_rate_control(self) -> bool {
        !self.needs_hevc()
    }

    /// VideoToolbox HEVC profile/level value for the formats that need their own profile.
    pub fn hevc_profile_name(self) -> Option<&'static str> {
        match self {
            ColourFormat::Standard | ColourFormat::FullRange => None,
            ColourFormat::TenBit => Some("HEVC_Main10_AutoLevel"),
            // Main 4:4:4 (8-bit) is listed too, but low-latency sessions given BGRA then encode
            // 4:2:0; Main 4:4:4 10 is honoured.
            ColourFormat::Chroma444 => Some("HEVC_Main44410_AutoLevel"),
        }
    }

    /// Whether an encoded stream of `format` delivers this colour format. The range of 4:4:4
    /// is the encoder's choice (both are signalled), so only depth and chroma count there.
    pub fn produced_by(self, format: &StreamFormat) -> bool {
        let want = self.stream_format();
        format.bit_depth == want.bit_depth
            && format.chroma_format_idc == want.chroma_format_idc
            && (want.full_range.is_none() || format.full_range == want.full_range)
    }
}

/// A pixel format the capture delivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureFormat {
    /// 8-bit 4:2:0, video range (`420v`).
    Video420,
    /// 8-bit 4:2:0, full range (`420f`).
    Full420,
    /// 8-bit BGRA (`BGRA`).
    Bgra,
}

impl CaptureFormat {
    /// CoreVideo pixel format code.
    pub fn fourcc(self) -> u32 {
        u32::from_be_bytes(*match self {
            CaptureFormat::Video420 => b"420v",
            CaptureFormat::Full420 => b"420f",
            CaptureFormat::Bgra => b"BGRA",
        })
    }
}

/// HEVC `profile-id` of an fmtp parameter list (`profile-id=2;level-id=153`); 1 (Main) when
/// absent, as RFC 7798 implies.
pub fn hevc_profile_id(fmtp: &str) -> i64 {
    fmtp.split(';')
        .filter_map(|part| part.trim().split_once('='))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("profile-id"))
        .and_then(|(_, value)| value.trim().parse().ok())
        .unwrap_or(1)
}

/// The format to encode a session in: the `requested` one when the host lists it in `offered`
/// (formats it encodes in hardware) and the negotiated stream can carry it, else
/// [`ColourFormat::Standard`].
///
/// Full range needs no negotiation (H.264 and HEVC signal it in the stream). 10-bit and 4:4:4
/// need HEVC with the chosen payload type's `profile-id` (from `hevc_fmtp`) naming the matching
/// profile, so the viewer's decoder was set up for it.
pub fn grant_colour(
    requested: ColourFormat,
    offered: &[ColourFormat],
    hevc: bool,
    hevc_fmtp: &str,
) -> ColourFormat {
    if requested == ColourFormat::Standard || !offered.contains(&requested) {
        return ColourFormat::Standard;
    }
    if !requested.needs_hevc() {
        return requested;
    }
    if hevc && hevc_profile_id(hevc_fmtp) == requested.hevc_profile_id() {
        requested
    } else {
        ColourFormat::Standard
    }
}

/// Bit depth, chroma sampling and range of an encoded stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamFormat {
    /// Luma bit depth.
    pub bit_depth: u32,
    /// `chroma_format_idc`: 0 monochrome, 1 4:2:0, 2 4:2:2, 3 4:4:4.
    pub chroma_format_idc: u32,
    /// `video_full_range_flag`, when the stream signals it.
    pub full_range: Option<bool>,
}

impl StreamFormat {
    /// A format from its parts.
    pub const fn new(bit_depth: u32, chroma_format_idc: u32, full_range: Option<bool>) -> Self {
        StreamFormat {
            bit_depth,
            chroma_format_idc,
            full_range,
        }
    }

    /// Text for the session stats, e.g. `10-bit 4:2:0, video range`.
    pub fn describe(&self) -> String {
        let chroma = match self.chroma_format_idc {
            0 => "4:0:0",
            1 => "4:2:0",
            2 => "4:2:2",
            _ => "4:4:4",
        };
        let range = match self.full_range {
            Some(true) => ", full range",
            Some(false) => ", video range",
            None => "",
        };
        format!("{}-bit {chroma}{range}", self.bit_depth)
    }
}

/// Reads bits of an RBSP (emulation prevention bytes removed).
struct Bits {
    data: Vec<u8>,
    at: usize,
}

impl Bits {
    /// The RBSP of a NAL unit payload (after its header), dropping `00 00 03` escapes.
    fn new(payload: &[u8]) -> Bits {
        let mut data = Vec::with_capacity(payload.len());
        let mut zeros = 0;
        for &byte in payload {
            if zeros >= 2 && byte == 3 {
                zeros = 0;
                continue;
            }
            zeros = if byte == 0 { zeros + 1 } else { 0 };
            data.push(byte);
        }
        Bits { data, at: 0 }
    }

    fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.at / 8)?;
        let bit = (byte >> (7 - self.at % 8)) & 1;
        self.at += 1;
        Some(u32::from(bit))
    }

    fn bits(&mut self, count: u32) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..count {
            value = (value << 1) | self.bit()?;
        }
        Some(value)
    }

    fn skip(&mut self, count: usize) -> Option<()> {
        self.at += count;
        (self.at <= self.data.len() * 8).then_some(())
    }

    fn flag(&mut self) -> Option<bool> {
        self.bit().map(|b| b == 1)
    }

    /// Unsigned Exp-Golomb.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.bits(zeros)?)
    }

    /// Signed Exp-Golomb.
    fn se(&mut self) -> Option<i64> {
        let code = i64::from(self.ue()?);
        Some(if code % 2 == 1 {
            (code + 1) / 2
        } else {
            -(code / 2)
        })
    }
}

fn skip_profile_tier_level(r: &mut Bits, max_sub_layers_minus1: u32) -> Option<()> {
    // General profile space, tier, profile, compatibility flags, constraint flags, level.
    r.skip(2 + 1 + 5 + 32 + 4 + 43 + 1 + 8)?;
    let mut profile_present = [false; 8];
    let mut level_present = [false; 8];
    for i in 0..max_sub_layers_minus1 as usize {
        profile_present[i] = r.flag()?;
        level_present[i] = r.flag()?;
    }
    if max_sub_layers_minus1 > 0 {
        r.skip(2 * (8 - max_sub_layers_minus1 as usize))?;
    }
    for i in 0..max_sub_layers_minus1 as usize {
        if profile_present[i] {
            r.skip(88)?;
        }
        if level_present[i] {
            r.skip(8)?;
        }
    }
    Some(())
}

fn skip_scaling_list_data(r: &mut Bits) -> Option<()> {
    for size_id in 0..4u32 {
        let step = if size_id == 3 { 3 } else { 1 };
        for _ in (0..6).step_by(step) {
            if !r.flag()? {
                r.ue()?;
            } else {
                let coefficients = 64.min(1 << (4 + (size_id << 1)));
                if size_id > 1 {
                    r.se()?;
                }
                for _ in 0..coefficients {
                    r.se()?;
                }
            }
        }
    }
    Some(())
}

/// Reads one `st_ref_pic_set` and returns its delta POCs (negative ones closest first, then
/// positive ones closest first); `sets` holds the earlier sets of the SPS.
fn read_short_term_set(
    r: &mut Bits,
    sets: &[(Vec<i64>, Vec<i64>)],
) -> Option<(Vec<i64>, Vec<i64>)> {
    let predicted = !sets.is_empty() && r.flag()?;
    if predicted {
        let sign = r.bit()?;
        let magnitude = i64::from(r.ue()?) + 1;
        let delta_rps = if sign == 1 { -magnitude } else { magnitude };
        // In an SPS the reference is always the set just before (delta_idx_minus1 is absent).
        let (ref_negative, ref_positive) = sets.last()?;
        let deltas: Vec<i64> = ref_negative.iter().chain(ref_positive).copied().collect();
        let mut negative = Vec::new();
        let mut positive = Vec::new();
        for j in 0..=deltas.len() {
            let used = r.flag()?;
            let kept = used || r.flag()?;
            if !kept {
                continue;
            }
            let poc = deltas.get(j).map_or(delta_rps, |d| d + delta_rps);
            match poc {
                p if p < 0 => negative.push(p),
                p if p > 0 => positive.push(p),
                _ => {}
            }
        }
        negative.sort_unstable_by(|a, b| b.cmp(a));
        positive.sort_unstable();
        return Some((negative, positive));
    }
    let negatives = r.ue()?;
    let positives = r.ue()?;
    if negatives > 16 || positives > 16 {
        return None;
    }
    let mut negative = Vec::new();
    let mut poc = 0i64;
    for _ in 0..negatives {
        poc -= i64::from(r.ue()?) + 1;
        r.flag()?;
        negative.push(poc);
    }
    let mut positive = Vec::new();
    poc = 0;
    for _ in 0..positives {
        poc += i64::from(r.ue()?) + 1;
        r.flag()?;
        positive.push(poc);
    }
    Some((negative, positive))
}

/// Bit depth, chroma sampling and signalled range of an HEVC sequence parameter set NAL unit
/// (with its two-byte header); `None` when it cannot be read.
pub fn hevc_sps_format(nal: &[u8]) -> Option<StreamFormat> {
    if nal.len() < 3 || (nal[0] >> 1) & 0x3F != 33 {
        return None;
    }
    let mut r = Bits::new(&nal[2..]);
    r.skip(4)?;
    let max_sub_layers_minus1 = r.bits(3)?;
    r.skip(1)?;
    skip_profile_tier_level(&mut r, max_sub_layers_minus1)?;
    r.ue()?;
    let chroma_format_idc = r.ue()?;
    if chroma_format_idc == 3 {
        r.skip(1)?;
    }
    r.ue()?;
    r.ue()?;
    if r.flag()? {
        for _ in 0..4 {
            r.ue()?;
        }
    }
    let bit_depth = r.ue()? + 8;
    r.ue()?;
    let mut format = StreamFormat::new(bit_depth, chroma_format_idc, None);
    let poc_lsb_bits = r.ue()? + 4;
    let ordering_for_all = r.flag()?;
    let first = if ordering_for_all {
        0
    } else {
        max_sub_layers_minus1
    };
    for _ in first..=max_sub_layers_minus1 {
        for _ in 0..3 {
            r.ue()?;
        }
    }
    for _ in 0..6 {
        r.ue()?;
    }
    if r.flag()? && r.flag()? {
        skip_scaling_list_data(&mut r)?;
    }
    r.skip(2)?;
    if r.flag()? {
        r.skip(8)?;
        r.ue()?;
        r.ue()?;
        r.skip(1)?;
    }
    let set_count = r.ue()?;
    if set_count > 64 {
        return None;
    }
    let mut sets = Vec::new();
    for _ in 0..set_count {
        let set = read_short_term_set(&mut r, &sets)?;
        sets.push(set);
    }
    if r.flag()? {
        let long_term = r.ue()?;
        for _ in 0..long_term {
            r.skip(poc_lsb_bits as usize + 1)?;
        }
    }
    r.skip(2)?;
    if !r.flag()? {
        return Some(format);
    }
    if r.flag()? && r.bits(8)? == 255 {
        r.skip(32)?;
    }
    if r.flag()? {
        r.skip(1)?;
    }
    if r.flag()? {
        r.skip(3)?;
        format.full_range = Some(r.flag()?);
    }
    Some(format)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ColourFormat::*;

    #[test]
    fn names_round_trip() {
        for format in ColourFormat::ALL {
            assert_eq!(ColourFormat::from_name(format.name()), Some(format));
        }
        assert_eq!(ColourFormat::from_name("Full"), None);
        assert_eq!(ColourFormat::from_name(""), None);
        assert_eq!(ColourFormat::default(), Standard);
        assert_eq!(ColourFormat::OFFERED, [FullRange, Chroma444]);
    }

    #[test]
    fn capture_formats_and_profiles() {
        assert_eq!(CaptureFormat::Video420.fourcc(), 0x3432_3076);
        assert_eq!(CaptureFormat::Full420.fourcc(), 0x3432_3066);
        assert_eq!(CaptureFormat::Bgra.fourcc(), 0x4247_5241);
        assert_eq!(Standard.capture_format(), CaptureFormat::Video420);
        assert_eq!(FullRange.capture_format(), CaptureFormat::Full420);
        assert_eq!(TenBit.capture_format(), CaptureFormat::Bgra);
        assert_eq!(Chroma444.capture_format(), CaptureFormat::Bgra);
        assert_eq!(Standard.hevc_profile_name(), None);
        assert_eq!(FullRange.hevc_profile_name(), None);
        assert_eq!(TenBit.hevc_profile_name(), Some("HEVC_Main10_AutoLevel"));
        assert_eq!(
            Chroma444.hevc_profile_name(),
            Some("HEVC_Main44410_AutoLevel")
        );
        for format in ColourFormat::ALL {
            assert!(format.produced_by(&format.stream_format()));
            assert_eq!(format.needs_hevc(), format.hevc_profile_id() != 1);
            assert_eq!(
                format.allows_low_latency_rate_control(),
                !format.needs_hevc()
            );
        }
    }

    #[test]
    fn profile_ids_of_fmtp_lines() {
        assert_eq!(hevc_profile_id(""), 1);
        assert_eq!(hevc_profile_id("level-id=153;tx-mode=SRST"), 1);
        assert_eq!(hevc_profile_id("level-id=153;profile-id=2;tx-mode=SRST"), 2);
        assert_eq!(hevc_profile_id(" Profile-ID = 4 ;level-id=180"), 4);
        assert_eq!(hevc_profile_id("profile-id=x"), 1);
    }

    #[test]
    fn grants_need_the_host_and_the_offer() {
        let all = [FullRange, TenBit, Chroma444];
        assert_eq!(grant_colour(Standard, &all, true, "profile-id=2"), Standard);
        // Full range needs no negotiation, on either codec.
        assert_eq!(grant_colour(FullRange, &all, false, ""), FullRange);
        assert_eq!(
            grant_colour(FullRange, &all, true, "profile-id=1"),
            FullRange
        );
        assert_eq!(grant_colour(FullRange, &[TenBit], true, ""), Standard);
        // 10-bit needs HEVC with a Main10 payload type.
        assert_eq!(
            grant_colour(TenBit, &all, true, "profile-id=2;level-id=153"),
            TenBit
        );
        assert_eq!(grant_colour(TenBit, &all, true, "level-id=153"), Standard);
        assert_eq!(grant_colour(TenBit, &all, true, "profile-id=4"), Standard);
        assert_eq!(grant_colour(TenBit, &all, false, "profile-id=2"), Standard);
        assert_eq!(
            grant_colour(TenBit, &[FullRange], true, "profile-id=2"),
            Standard
        );
        // 4:4:4 needs a range extensions payload type.
        assert_eq!(
            grant_colour(Chroma444, &all, true, "profile-id=4"),
            Chroma444
        );
        assert_eq!(
            grant_colour(Chroma444, &all, true, "profile-id=2"),
            Standard
        );
        assert_eq!(grant_colour(Chroma444, &[], true, "profile-id=4"), Standard);
    }

    #[test]
    fn produced_formats() {
        let ten = StreamFormat::new(10, 1, Some(false));
        assert!(TenBit.produced_by(&ten));
        assert!(!Standard.produced_by(&ten));
        assert!(Standard.produced_by(&StreamFormat::new(8, 1, Some(false))));
        assert!(!FullRange.produced_by(&StreamFormat::new(8, 1, Some(false))));
        assert!(FullRange.produced_by(&StreamFormat::new(8, 1, Some(true))));
        assert!(Chroma444.produced_by(&StreamFormat::new(10, 3, Some(true))));
        assert!(Chroma444.produced_by(&StreamFormat::new(10, 3, Some(false))));
        assert!(!Chroma444.produced_by(&StreamFormat::new(8, 1, Some(false))));
        assert!(!Chroma444.produced_by(&StreamFormat::new(8, 3, Some(false))));
    }

    #[test]
    fn descriptions() {
        assert_eq!(
            StreamFormat::new(10, 1, Some(false)).describe(),
            "10-bit 4:2:0, video range"
        );
        assert_eq!(
            StreamFormat::new(8, 3, Some(true)).describe(),
            "8-bit 4:4:4, full range"
        );
        assert_eq!(StreamFormat::new(8, 1, None).describe(), "8-bit 4:2:0");
    }

    #[test]
    fn exp_golomb() {
        // 1, 010, 011, 00100 -> 0, 1, 2, 3; then se 00101 -> -2.
        let mut r = Bits::new(&[0b1010_0110, 0b0100_0010, 0b1000_0000]);
        assert_eq!(r.ue(), Some(0));
        assert_eq!(r.ue(), Some(1));
        assert_eq!(r.ue(), Some(2));
        assert_eq!(r.ue(), Some(3));
        assert_eq!(r.se(), Some(-2));
        // Emulation prevention bytes are dropped.
        let mut r = Bits::new(&[0, 0, 3, 1]);
        assert_eq!(r.bits(24), Some(1));
    }

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn reads_videotoolbox_parameter_sets() {
        // Sequence parameter sets of hardware sessions on Apple silicon, low-latency ones (two
        // temporal layers, many reference picture sets) and plain ones.
        let cases = [
            ("420103016000000300b000000300000300960000a001402005a162033b914862e7e13d0bea1bd50feaa08f55413eaaa0af555417eaaaa0cf55554a6a02020207f08041", (8, 1, Some(false))),
            ("420103016000000300b000000300000300960000a001402005a162033b914862e7e13d0bea1bd50feaa08f55413eaaa0af555417eaaaa0cf55554a6e02020207f08041", (8, 1, Some(true))),
            ("420103022000000300b000000300000300960000a001402005a1362033b914862e7e13d0bea1bd50feaa08f55413eaaa0af555417eaaaa0cf55554a6a02020207f080410", (10, 1, Some(false))),
            ("420101022000000300b00000030000030096a001402005a136205ee45914bff2e7f13fa9b808080804", (10, 1, Some(true))),
            ("420103040800000300be0800000300009600009000280400b42c406772290c5cfc27a17d437aa1fd5411eaa827d55415eaaa82fd555419eaaaa94d40404040fe100820", (8, 3, Some(false))),
            ("420103040800000300bc0800000300009600009000280400b426c406772290c5cfc27a17d437aa1fd5411eaa827d55415eaaa82fd555419eaaaa94dc0404040fe10082", (10, 3, Some(true))),
            ("420101040800000300bc080000030000969000280400b426c40bdc8b2297fe5cfe27f5350101010080", (10, 3, Some(false))),
        ];
        for (sps, (depth, chroma, range)) in cases {
            assert_eq!(
                hevc_sps_format(&hex(sps)),
                Some(StreamFormat::new(depth, chroma, range)),
                "{sps}"
            );
        }
    }

    #[test]
    fn rejects_other_units_and_short_data() {
        assert_eq!(hevc_sps_format(&[]), None);
        assert_eq!(hevc_sps_format(&[0x40, 0x01, 0x0C]), None);
        assert_eq!(hevc_sps_format(&[0x42, 0x01, 0x01]), None);
    }
}
