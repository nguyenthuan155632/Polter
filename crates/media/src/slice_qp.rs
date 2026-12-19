//! The quantizer (QP) of encoded frames, read from the bitstream: the slice QP of the first slice
//! of each H.264 or H.265 frame.
//!
//! The slice QP is where the slice starts; rate control may move QP from block to block inside a
//! frame, so it stands for the frame's QP only as an approximation. It is read by walking the
//! slice header up to `slice_qp_delta` with the help of the parameter sets in force, and is
//! `26 + pic_init_qp_minus26 + slice_qp_delta` (H.264) or `26 + init_qp_minus26 +
//! slice_qp_delta` (H.265).
//!
//! The reader is pure safe code: every read is bounds-checked, and anything it does not
//! understand (slice groups, multi-layer or screen-content extensions, a parameter set it has not
//! seen, a value out of range) yields `None` rather than a guess.

#![forbid(unsafe_code)]

/// Most short-term reference picture sets an H.265 SPS may hold (`num_short_term_ref_pic_sets`).
const MAX_ST_RPS: usize = 64;
/// Most long-term reference pictures an H.265 SPS may list (`num_long_term_ref_pics_sps`).
const MAX_LT_SPS: usize = 32;
/// Most pictures one side of a reference picture set may hold.
const MAX_DELTA_POCS: u32 = 16;
/// Most reference indices of one list.
const MAX_REF_IDX: u32 = 32;
/// Most memory management operations walked in one H.264 slice header.
const MAX_MMCO: usize = 66;

/// Big-endian bit reader over an RBSP held in a NAL unit payload: emulation prevention bytes
/// (`00 00 03`) are skipped as they are met.
struct Bits<'a> {
    data: &'a [u8],
    next: usize,
    zeros: u8,
    current: u8,
    left: u8,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Bits<'a> {
        Bits {
            data,
            next: 0,
            zeros: 0,
            current: 0,
            left: 0,
        }
    }

    fn byte(&mut self) -> Option<u8> {
        loop {
            let byte = *self.data.get(self.next)?;
            self.next += 1;
            if self.zeros >= 2 && byte == 3 {
                self.zeros = 0;
                continue;
            }
            self.zeros = if byte == 0 {
                self.zeros.saturating_add(1)
            } else {
                0
            };
            return Some(byte);
        }
    }

    fn bit(&mut self) -> Option<u32> {
        if self.left == 0 {
            self.current = self.byte()?;
            self.left = 8;
        }
        self.left -= 1;
        Some(u32::from((self.current >> self.left) & 1))
    }

    fn flag(&mut self) -> Option<bool> {
        Some(self.bit()? == 1)
    }

    /// `u(n)`, `n` up to 32.
    fn bits(&mut self, n: u32) -> Option<u32> {
        if n > 32 {
            return None;
        }
        let mut value: u64 = 0;
        for _ in 0..n {
            value = (value << 1) | u64::from(self.bit()?);
        }
        u32::try_from(value).ok()
    }

    fn skip(&mut self, n: u32) -> Option<()> {
        for _ in 0..n {
            self.bit()?;
        }
        Some(())
    }

    /// `ue(v)`, up to 2^32 - 2.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let rest = u64::from(self.bits(zeros)?);
        u32::try_from((1u64 << zeros) - 1 + rest).ok()
    }

    /// `ue(v)` that must not exceed `max`.
    fn ue_max(&mut self, max: u32) -> Option<u32> {
        self.ue().filter(|&v| v <= max)
    }

    /// `se(v)`.
    fn se(&mut self) -> Option<i32> {
        let code = i64::from(self.ue()?);
        let value = if code % 2 == 1 {
            (code + 1) / 2
        } else {
            -(code / 2)
        };
        i32::try_from(value).ok()
    }
}

/// Bits needed to code values below `n`: Ceil(Log2(n)).
fn ceil_log2(n: u32) -> u32 {
    if n <= 1 {
        0
    } else {
        32 - (n - 1).leading_zeros()
    }
}

/// The QP a slice starts at, kept only when it lies in the range the bit depth allows.
fn slice_qp(init_minus26: i32, delta: i32, bit_depth: u32) -> Option<i32> {
    let qp = 26 + init_minus26 + delta;
    let lowest = -6 * (bit_depth as i32 - 8);
    (lowest..=51).contains(&qp).then_some(qp)
}

// ---------------------------------------------------------------------------------------------
// H.264

/// What an H.264 slice header needs from the SPS.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AvcSps {
    id: u32,
    chroma_array_type: u32,
    separate_colour_plane: bool,
    bit_depth: u32,
    log2_max_frame_num: u32,
    poc_type: u32,
    log2_max_poc_lsb: u32,
    delta_pic_order_always_zero: bool,
    frame_mbs_only: bool,
}

/// What an H.264 slice header needs from the PPS.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AvcPps {
    id: u32,
    sps_id: u32,
    cabac: bool,
    bottom_field_pic_order_present: bool,
    num_ref_idx_default: [u32; 2],
    weighted_pred: bool,
    weighted_bipred_idc: u32,
    pic_init_qp_minus26: i32,
    redundant_pic_cnt_present: bool,
}

fn avc_scaling_list(r: &mut Bits, size: usize) -> Option<()> {
    let (mut last, mut next) = (8i32, 8i32);
    for _ in 0..size {
        if next != 0 {
            let delta = r.se()?;
            if !(-128..=127).contains(&delta) {
                return None;
            }
            next = (last + delta + 256) % 256;
        }
        if next != 0 {
            last = next;
        }
    }
    Some(())
}

/// Parses an H.264 SPS NAL unit (header byte included).
fn parse_avc_sps(nal: &[u8]) -> Option<AvcSps> {
    let mut r = Bits::new(nal.get(1..)?);
    let profile = r.bits(8)?;
    r.skip(16)?; // constraint flags, reserved bits, level_idc
    let id = r.ue_max(31)?;
    let mut chroma_format_idc = 1;
    let mut separate_colour_plane = false;
    let mut bit_depth = 8;
    if matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma_format_idc = r.ue_max(3)?;
        if chroma_format_idc == 3 {
            separate_colour_plane = r.flag()?;
        }
        bit_depth = 8 + r.ue_max(6)?;
        r.ue_max(6)?; // bit_depth_chroma_minus8
        r.skip(1)?; // qpprime_y_zero_transform_bypass_flag
        if r.flag()? {
            let lists = if chroma_format_idc == 3 { 12 } else { 8 };
            for i in 0..lists {
                if r.flag()? {
                    avc_scaling_list(&mut r, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    let log2_max_frame_num = 4 + r.ue_max(12)?;
    let poc_type = r.ue_max(2)?;
    let mut log2_max_poc_lsb = 0;
    let mut delta_pic_order_always_zero = false;
    match poc_type {
        0 => log2_max_poc_lsb = 4 + r.ue_max(12)?,
        1 => {
            delta_pic_order_always_zero = r.flag()?;
            r.se()?; // offset_for_non_ref_pic
            r.se()?; // offset_for_top_to_bottom_field
            for _ in 0..r.ue_max(255)? {
                r.se()?;
            }
        }
        _ => {}
    }
    r.ue_max(16)?; // max_num_ref_frames
    r.skip(1)?; // gaps_in_frame_num_value_allowed_flag
    r.ue()?; // pic_width_in_mbs_minus1
    r.ue()?; // pic_height_in_map_units_minus1
    let frame_mbs_only = r.flag()?;
    Some(AvcSps {
        id,
        chroma_array_type: if separate_colour_plane {
            0
        } else {
            chroma_format_idc
        },
        separate_colour_plane,
        bit_depth,
        log2_max_frame_num,
        poc_type,
        log2_max_poc_lsb,
        delta_pic_order_always_zero,
        frame_mbs_only,
    })
}

/// Parses an H.264 PPS NAL unit (header byte included). Slice groups are not supported.
fn parse_avc_pps(nal: &[u8]) -> Option<AvcPps> {
    let mut r = Bits::new(nal.get(1..)?);
    let id = r.ue_max(255)?;
    let sps_id = r.ue_max(31)?;
    let cabac = r.flag()?;
    let bottom_field_pic_order_present = r.flag()?;
    if r.ue()? != 0 {
        return None; // num_slice_groups_minus1
    }
    let l0 = r.ue_max(MAX_REF_IDX - 1)?;
    let l1 = r.ue_max(MAX_REF_IDX - 1)?;
    let weighted_pred = r.flag()?;
    let weighted_bipred_idc = r.bits(2)?;
    let pic_init_qp_minus26 = r.se()?;
    if !(-26 - 48..=25).contains(&pic_init_qp_minus26) {
        return None;
    }
    r.se()?; // pic_init_qs_minus26
    r.se()?; // chroma_qp_index_offset
    r.skip(2)?; // deblocking_filter_control_present_flag, constrained_intra_pred_flag
    let redundant_pic_cnt_present = r.flag()?;
    Some(AvcPps {
        id,
        sps_id,
        cabac,
        bottom_field_pic_order_present,
        num_ref_idx_default: [l0, l1],
        weighted_pred,
        weighted_bipred_idc,
        pic_init_qp_minus26,
        redundant_pic_cnt_present,
    })
}

fn avc_ref_pic_list_modification(r: &mut Bits) -> Option<()> {
    if !r.flag()? {
        return Some(());
    }
    for _ in 0..=MAX_REF_IDX {
        match r.ue_max(5)? {
            0..=2 => {
                r.ue()?;
            }
            3 => return Some(()),
            _ => return None,
        }
    }
    None
}

fn avc_pred_weight_table(r: &mut Bits, sps: &AvcSps, lists: &[u32]) -> Option<()> {
    r.ue_max(7)?; // luma_log2_weight_denom
    if sps.chroma_array_type != 0 {
        r.ue_max(7)?; // chroma_log2_weight_denom
    }
    for &active in lists {
        for _ in 0..active {
            if r.flag()? {
                r.se()?;
                r.se()?;
            }
            if sps.chroma_array_type != 0 && r.flag()? {
                for _ in 0..4 {
                    r.se()?;
                }
            }
        }
    }
    Some(())
}

fn avc_dec_ref_pic_marking(r: &mut Bits, idr: bool) -> Option<()> {
    if idr {
        return r.skip(2);
    }
    if !r.flag()? {
        return Some(());
    }
    for _ in 0..MAX_MMCO {
        match r.ue_max(6)? {
            0 => return Some(()),
            3 => {
                r.ue()?; // difference_of_pic_nums_minus1
                r.ue()?; // long_term_frame_idx
            }
            5 => {}
            _ => {
                r.ue()?;
            }
        }
    }
    None
}

/// The slice QP of an H.264 slice NAL unit (header byte included).
fn avc_slice_qp(nal: &[u8], sps: &AvcSps, pps: &AvcPps) -> Option<i32> {
    let header = *nal.first()?;
    let nal_ref_idc = (header >> 5) & 3;
    let idr = header & 0x1f == 5;
    let mut r = Bits::new(nal.get(1..)?);
    r.ue()?; // first_mb_in_slice
    let slice_type = r.ue_max(9)? % 5;
    if r.ue()? != pps.id || pps.sps_id != sps.id {
        return None;
    }
    if sps.separate_colour_plane {
        r.skip(2)?;
    }
    r.skip(sps.log2_max_frame_num)?;
    let mut field_pic = false;
    if !sps.frame_mbs_only {
        field_pic = r.flag()?;
        if field_pic {
            r.skip(1)?;
        }
    }
    if idr {
        r.ue()?; // idr_pic_id
    }
    if sps.poc_type == 0 {
        r.skip(sps.log2_max_poc_lsb)?;
        if pps.bottom_field_pic_order_present && !field_pic {
            r.se()?;
        }
    }
    if sps.poc_type == 1 && !sps.delta_pic_order_always_zero {
        r.se()?;
        if pps.bottom_field_pic_order_present && !field_pic {
            r.se()?;
        }
    }
    if pps.redundant_pic_cnt_present {
        r.ue()?;
    }
    // 0 P, 1 B, 2 I, 3 SP, 4 SI.
    let (p, b) = (slice_type == 0 || slice_type == 3, slice_type == 1);
    if b {
        r.skip(1)?; // direct_spatial_mv_pred_flag
    }
    let mut active = [
        pps.num_ref_idx_default[0] + 1,
        pps.num_ref_idx_default[1] + 1,
    ];
    if (p || b) && r.flag()? {
        active[0] = r.ue_max(MAX_REF_IDX - 1)? + 1;
        if b {
            active[1] = r.ue_max(MAX_REF_IDX - 1)? + 1;
        }
    }
    if p || b {
        avc_ref_pic_list_modification(&mut r)?;
    }
    if b {
        avc_ref_pic_list_modification(&mut r)?;
    }
    if pps.weighted_pred && p {
        avc_pred_weight_table(&mut r, sps, &active[..1])?;
    } else if pps.weighted_bipred_idc == 1 && b {
        avc_pred_weight_table(&mut r, sps, &active)?;
    }
    if nal_ref_idc != 0 {
        avc_dec_ref_pic_marking(&mut r, idr)?;
    }
    if pps.cabac && (p || b) {
        r.ue_max(2)?; // cabac_init_idc
    }
    let delta = r.se()?;
    slice_qp(pps.pic_init_qp_minus26, delta, sps.bit_depth)
}

// ---------------------------------------------------------------------------------------------
// H.265

/// The size of a short-term reference picture set: its pictures, and those the current picture
/// uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct StRps {
    pictures: u32,
    used: u32,
}

/// What an H.265 slice segment header needs from the SPS.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HevcSps {
    id: u32,
    chroma_array_type: u32,
    separate_colour_plane: bool,
    bit_depth: u32,
    log2_max_poc_lsb: u32,
    pic_size_in_ctbs: u32,
    st_rps: Vec<StRps>,
    long_term_present: bool,
    lt_used_sps: Vec<bool>,
    temporal_mvp: bool,
    sao: bool,
}

/// What an H.265 slice segment header needs from the PPS.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HevcPps {
    id: u32,
    sps_id: u32,
    dependent_slice_segments: bool,
    output_flag_present: bool,
    num_extra_slice_header_bits: u32,
    cabac_init_present: bool,
    num_ref_idx_default: [u32; 2],
    init_qp_minus26: i32,
    weighted_pred: bool,
    weighted_bipred: bool,
    lists_modification_present: bool,
}

fn hevc_profile_tier_level(r: &mut Bits, max_sub_layers_minus1: u32) -> Option<u32> {
    r.skip(3)?; // general_profile_space, general_tier_flag
    let profile = r.bits(5)?;
    r.skip(32 + 4 + 43 + 1 + 8)?;
    let mut sub_profile = [false; 8];
    let mut sub_level = [false; 8];
    for i in 0..max_sub_layers_minus1 as usize {
        sub_profile[i] = r.flag()?;
        sub_level[i] = r.flag()?;
    }
    if max_sub_layers_minus1 > 0 {
        r.skip(2 * (8 - max_sub_layers_minus1))?;
    }
    for i in 0..max_sub_layers_minus1 as usize {
        if sub_profile[i] {
            r.skip(88)?;
        }
        if sub_level[i] {
            r.skip(8)?;
        }
    }
    Some(profile)
}

fn hevc_scaling_list_data(r: &mut Bits) -> Option<()> {
    for size_id in 0..4u32 {
        let step = if size_id == 3 { 3 } else { 1 };
        for _ in (0..6).step_by(step) {
            if !r.flag()? {
                r.ue_max(5)?; // scaling_list_pred_matrix_id_delta
            } else {
                let coefs = 64.min(1 << (4 + (size_id << 1)));
                if size_id > 1 {
                    r.se()?;
                }
                for _ in 0..coefs {
                    r.se()?;
                }
            }
        }
    }
    Some(())
}

/// `st_ref_pic_set(idx)`: `sets` are the SPS's sets parsed so far; `idx == sets.len()` both
/// inside the SPS (the next set) and in a slice header (`num_short_term_ref_pic_sets`).
fn hevc_st_ref_pic_set(r: &mut Bits, idx: usize, sets: &[StRps], in_slice: bool) -> Option<StRps> {
    if idx != 0 && r.flag()? {
        let delta_idx = if in_slice { r.ue()? as usize + 1 } else { 1 };
        let reference = *sets.get(idx.checked_sub(delta_idx)?)?;
        r.skip(1)?; // delta_rps_sign
        r.ue_max(1 << 15)?; // abs_delta_rps_minus1
        let mut set = StRps::default();
        for _ in 0..=reference.pictures {
            let used = r.flag()?;
            let use_delta = used || r.flag()?;
            if use_delta {
                set.pictures += 1;
                set.used += u32::from(used);
            }
        }
        if set.pictures > 2 * MAX_DELTA_POCS {
            return None;
        }
        return Some(set);
    }
    let negative = r.ue_max(MAX_DELTA_POCS)?;
    let positive = r.ue_max(MAX_DELTA_POCS)?;
    let mut set = StRps {
        pictures: negative + positive,
        used: 0,
    };
    for _ in 0..set.pictures {
        r.ue_max(1 << 15)?; // delta_poc_minus1
        set.used += r.bit()?;
    }
    Some(set)
}

/// Parses an H.265 SPS NAL unit (2-byte header included).
fn parse_hevc_sps(nal: &[u8]) -> Option<HevcSps> {
    if *nal.get(1)? >> 3 != 0 {
        return None; // nuh_layer_id: multi-layer streams are not read
    }
    let mut r = Bits::new(nal.get(2..)?);
    r.skip(4)?; // sps_video_parameter_set_id
    let max_sub_layers_minus1 = r.bits(3)?;
    if max_sub_layers_minus1 > 6 {
        return None;
    }
    r.skip(1)?;
    let profile = hevc_profile_tier_level(&mut r, max_sub_layers_minus1)?;
    // Main, Main 10, Main Still Picture and the range extensions; screen content and the
    // multi-layer profiles add slice header fields this reader does not walk.
    if !(1..=4).contains(&profile) {
        return None;
    }
    let id = r.ue_max(15)?;
    let chroma_format_idc = r.ue_max(3)?;
    let mut separate_colour_plane = false;
    if chroma_format_idc == 3 {
        separate_colour_plane = r.flag()?;
    }
    let width = r.ue()?;
    let height = r.ue()?;
    if r.flag()? {
        for _ in 0..4 {
            r.ue()?;
        }
    }
    let bit_depth = 8 + r.ue_max(8)?;
    r.ue_max(8)?; // bit_depth_chroma_minus8
    let log2_max_poc_lsb = 4 + r.ue_max(12)?;
    let all_sub_layers = r.flag()?;
    let first = if all_sub_layers {
        0
    } else {
        max_sub_layers_minus1
    };
    for _ in first..=max_sub_layers_minus1 {
        r.ue()?;
        r.ue()?;
        r.ue()?;
    }
    let log2_min_cb = 3 + r.ue_max(3)?;
    let log2_ctb = log2_min_cb + r.ue_max(3)?;
    if !(4..=6).contains(&log2_ctb) || width == 0 || height == 0 {
        return None;
    }
    r.ue()?; // log2_min_luma_transform_block_size_minus2
    r.ue()?; // log2_diff_max_min_luma_transform_block_size
    r.ue()?; // max_transform_hierarchy_depth_inter
    r.ue()?; // max_transform_hierarchy_depth_intra
    if r.flag()? && r.flag()? {
        hevc_scaling_list_data(&mut r)?;
    }
    r.skip(1)?; // amp_enabled_flag
    let sao = r.flag()?;
    if r.flag()? {
        r.skip(8)?; // pcm sample bit depths
        r.ue()?;
        r.ue()?;
        r.skip(1)?;
    }
    let num_st_rps = r.ue_max(MAX_ST_RPS as u32)? as usize;
    let mut st_rps = Vec::with_capacity(num_st_rps);
    for idx in 0..num_st_rps {
        let set = hevc_st_ref_pic_set(&mut r, idx, &st_rps, false)?;
        st_rps.push(set);
    }
    let long_term_present = r.flag()?;
    let mut lt_used_sps = Vec::new();
    if long_term_present {
        let count = r.ue_max(MAX_LT_SPS as u32)?;
        for _ in 0..count {
            r.skip(log2_max_poc_lsb)?;
            lt_used_sps.push(r.flag()?);
        }
    }
    let temporal_mvp = r.flag()?;
    let ctb = 1u32 << log2_ctb;
    let pic_size_in_ctbs = width.div_ceil(ctb).checked_mul(height.div_ceil(ctb))?;
    Some(HevcSps {
        id,
        chroma_array_type: if separate_colour_plane {
            0
        } else {
            chroma_format_idc
        },
        separate_colour_plane,
        bit_depth,
        log2_max_poc_lsb,
        pic_size_in_ctbs,
        st_rps,
        long_term_present,
        lt_used_sps,
        temporal_mvp,
        sao,
    })
}

/// Parses an H.265 PPS NAL unit (2-byte header included).
fn parse_hevc_pps(nal: &[u8]) -> Option<HevcPps> {
    if *nal.get(1)? >> 3 != 0 {
        return None;
    }
    let mut r = Bits::new(nal.get(2..)?);
    let id = r.ue_max(63)?;
    let sps_id = r.ue_max(15)?;
    let dependent_slice_segments = r.flag()?;
    let output_flag_present = r.flag()?;
    let num_extra_slice_header_bits = r.bits(3)?;
    r.skip(1)?; // sign_data_hiding_enabled_flag
    let cabac_init_present = r.flag()?;
    let l0 = r.ue_max(14)?;
    let l1 = r.ue_max(14)?;
    let init_qp_minus26 = r.se()?;
    if !(-26 - 48..=25).contains(&init_qp_minus26) {
        return None;
    }
    r.skip(2)?; // constrained_intra_pred_flag, transform_skip_enabled_flag
    if r.flag()? {
        r.ue()?; // diff_cu_qp_delta_depth
    }
    r.se()?; // pps_cb_qp_offset
    r.se()?; // pps_cr_qp_offset
    r.skip(1)?; // pps_slice_chroma_qp_offsets_present_flag
    let weighted_pred = r.flag()?;
    let weighted_bipred = r.flag()?;
    r.skip(1)?; // transquant_bypass_enabled_flag
    let tiles = r.flag()?;
    r.skip(1)?; // entropy_coding_sync_enabled_flag
    if tiles {
        let columns = r.ue_max(255)?;
        let rows = r.ue_max(255)?;
        if !r.flag()? {
            for _ in 0..columns + rows {
                r.ue()?;
            }
        }
        r.skip(1)?;
    }
    r.skip(1)?; // pps_loop_filter_across_slices_enabled_flag
    if r.flag()? {
        r.skip(1)?; // deblocking_filter_override_enabled_flag
        if !r.flag()? {
            r.se()?;
            r.se()?;
        }
    }
    if r.flag()? {
        hevc_scaling_list_data(&mut r)?;
    }
    let lists_modification_present = r.flag()?;
    r.ue()?; // log2_parallel_merge_level_minus2
    r.skip(1)?; // slice_segment_header_extension_present_flag
    if r.flag()? {
        r.skip(1)?; // pps_range_extension_flag
                    // Multi-layer, 3D and screen content extensions change the slice header.
        if r.bits(3)? != 0 {
            return None;
        }
    }
    Some(HevcPps {
        id,
        sps_id,
        dependent_slice_segments,
        output_flag_present,
        num_extra_slice_header_bits,
        cabac_init_present,
        num_ref_idx_default: [l0, l1],
        init_qp_minus26,
        weighted_pred,
        weighted_bipred,
        lists_modification_present,
    })
}

fn hevc_pred_weight_table(r: &mut Bits, sps: &HevcSps, lists: &[u32]) -> Option<()> {
    r.ue_max(7)?; // luma_log2_weight_denom
    if sps.chroma_array_type != 0 {
        r.se()?; // delta_chroma_log2_weight_denom
    }
    for &active in lists {
        let mut luma = [false; MAX_REF_IDX as usize];
        let mut chroma = [false; MAX_REF_IDX as usize];
        for flag in luma.iter_mut().take(active as usize) {
            *flag = r.flag()?;
        }
        if sps.chroma_array_type != 0 {
            for flag in chroma.iter_mut().take(active as usize) {
                *flag = r.flag()?;
            }
        }
        for i in 0..active as usize {
            if luma[i] {
                r.se()?;
                r.se()?;
            }
            if chroma[i] {
                for _ in 0..4 {
                    r.se()?;
                }
            }
        }
    }
    Some(())
}

/// The slice QP of an H.265 slice segment NAL unit (2-byte header included).
fn hevc_slice_qp(nal: &[u8], sps: &HevcSps, pps: &HevcPps) -> Option<i32> {
    let nal_type = (*nal.first()? >> 1) & 0x3f;
    if *nal.get(1)? >> 3 != 0 {
        return None;
    }
    let mut r = Bits::new(nal.get(2..)?);
    let first_in_pic = r.flag()?;
    if (16..=23).contains(&nal_type) {
        r.skip(1)?; // no_output_of_prior_pics_flag
    }
    if r.ue()? != pps.id || pps.sps_id != sps.id {
        return None;
    }
    if !first_in_pic {
        if pps.dependent_slice_segments && r.flag()? {
            return None; // a dependent segment carries no QP of its own
        }
        r.skip(ceil_log2(sps.pic_size_in_ctbs))?;
    }
    r.skip(pps.num_extra_slice_header_bits)?;
    // 0 B, 1 P, 2 I.
    let slice_type = r.ue_max(2)?;
    let (p, b) = (slice_type == 1, slice_type == 0);
    if pps.output_flag_present {
        r.skip(1)?;
    }
    if sps.separate_colour_plane {
        r.skip(2)?;
    }
    let mut temporal_mvp = false;
    let mut total_curr = 0;
    if nal_type != 19 && nal_type != 20 {
        r.skip(sps.log2_max_poc_lsb)?;
        let rps = if !r.flag()? {
            hevc_st_ref_pic_set(&mut r, sps.st_rps.len(), &sps.st_rps, true)?
        } else {
            let bits = ceil_log2(sps.st_rps.len() as u32);
            *sps.st_rps.get(r.bits(bits)? as usize)?
        };
        total_curr += rps.used;
        if sps.long_term_present {
            let lt_sps = sps.lt_used_sps.len() as u32;
            let from_sps = if lt_sps > 0 { r.ue_max(lt_sps)? } else { 0 };
            let own = r.ue_max(MAX_DELTA_POCS)?;
            for i in 0..from_sps + own {
                if i < from_sps {
                    let idx = if lt_sps > 1 {
                        r.bits(ceil_log2(lt_sps))?
                    } else {
                        0
                    };
                    total_curr += u32::from(*sps.lt_used_sps.get(idx as usize)?);
                } else {
                    r.skip(sps.log2_max_poc_lsb)?;
                    total_curr += r.bit()?;
                }
                if r.flag()? {
                    r.ue()?; // delta_poc_msb_cycle_lt
                }
            }
        }
        if sps.temporal_mvp {
            temporal_mvp = r.flag()?;
        }
    }
    if sps.sao {
        r.skip(1)?;
        if sps.chroma_array_type != 0 {
            r.skip(1)?;
        }
    }
    if p || b {
        let mut active = [
            pps.num_ref_idx_default[0] + 1,
            pps.num_ref_idx_default[1] + 1,
        ];
        if r.flag()? {
            active[0] = r.ue_max(14)? + 1;
            if b {
                active[1] = r.ue_max(14)? + 1;
            }
        }
        if pps.lists_modification_present && total_curr > 1 {
            let bits = ceil_log2(total_curr);
            if r.flag()? {
                r.skip(bits * active[0])?;
            }
            if b && r.flag()? {
                r.skip(bits * active[1])?;
            }
        }
        if b {
            r.skip(1)?; // mvd_l1_zero_flag
        }
        if pps.cabac_init_present {
            r.skip(1)?;
        }
        if temporal_mvp {
            let from_l0 = if b { r.flag()? } else { true };
            if (from_l0 && active[0] > 1) || (!from_l0 && active[1] > 1) {
                r.ue()?; // collocated_ref_idx
            }
        }
        if pps.weighted_pred && p {
            hevc_pred_weight_table(&mut r, sps, &active[..1])?;
        } else if pps.weighted_bipred && b {
            hevc_pred_weight_table(&mut r, sps, &active)?;
        }
        r.ue_max(4)?; // five_minus_max_num_merge_cand
    }
    let delta = r.se()?;
    slice_qp(pps.init_qp_minus26, delta, sps.bit_depth)
}

// ---------------------------------------------------------------------------------------------

/// Reads the slice QP of each frame of one H.264 or H.265 stream, keeping the parameter sets in
/// force as they arrive (out of band with key frames, or in band in a frame).
#[derive(Debug, Clone, Default)]
pub struct SliceQpReader {
    avc: (Option<AvcSps>, Option<AvcPps>),
    hevc: (Option<HevcSps>, Option<HevcPps>),
}

impl SliceQpReader {
    /// A reader that has seen no parameter set yet.
    pub fn new() -> SliceQpReader {
        SliceQpReader::default()
    }

    /// Takes in one parameter set NAL unit (header included, no start code or length prefix);
    /// other NAL units are ignored. A set that cannot be read replaces the one in force with
    /// nothing, so no slice is read against stale parameters.
    pub fn parameter_set(&mut self, hevc: bool, nal: &[u8]) {
        let Some(&first) = nal.first() else {
            return;
        };
        if hevc {
            match (first >> 1) & 0x3f {
                33 => self.hevc.0 = parse_hevc_sps(nal),
                34 => self.hevc.1 = parse_hevc_pps(nal),
                _ => {}
            }
        } else {
            match first & 0x1f {
                7 => self.avc.0 = parse_avc_sps(nal),
                8 => self.avc.1 = parse_avc_pps(nal),
                _ => {}
            }
        }
    }

    /// The slice QP of one slice NAL unit, or `None` when it is not a slice or cannot be read.
    pub fn slice(&self, hevc: bool, nal: &[u8]) -> Option<i32> {
        let &first = nal.first()?;
        if hevc {
            let (Some(sps), Some(pps)) = (&self.hevc.0, &self.hevc.1) else {
                return None;
            };
            let nal_type = (first >> 1) & 0x3f;
            // VCL types: trailing, sub-layer, leading pictures (0..=9) and IRAP pictures (16..=21).
            if nal_type <= 9 || (16..=21).contains(&nal_type) {
                return hevc_slice_qp(nal, sps, pps);
            }
            None
        } else {
            let (Some(sps), Some(pps)) = (&self.avc.0, &self.avc.1) else {
                return None;
            };
            match first & 0x1f {
                1 | 5 => avc_slice_qp(nal, sps, pps),
                _ => None,
            }
        }
    }

    /// The slice QP of the first slice of a frame given as 4-byte length-prefixed NAL units
    /// (AVCC / HVCC); parameter sets met on the way are taken in first.
    pub fn frame_length_prefixed(&mut self, hevc: bool, data: &[u8]) -> Option<i32> {
        let mut rest = data;
        while rest.len() >= 4 {
            let len = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
            let nal = rest.get(4..4usize.checked_add(len)?)?;
            rest = &rest[4 + len..];
            if self.is_parameter_set(hevc, nal) {
                self.parameter_set(hevc, nal);
                continue;
            }
            if self.is_slice(hevc, nal) {
                return self.slice(hevc, nal);
            }
        }
        None
    }

    fn is_parameter_set(&self, hevc: bool, nal: &[u8]) -> bool {
        match (hevc, nal.first()) {
            (true, Some(&b)) => matches!((b >> 1) & 0x3f, 33 | 34),
            (false, Some(&b)) => matches!(b & 0x1f, 7 | 8),
            _ => false,
        }
    }

    fn is_slice(&self, hevc: bool, nal: &[u8]) -> bool {
        match (hevc, nal.first()) {
            (true, Some(&b)) => {
                let t = (b >> 1) & 0x3f;
                t <= 9 || (16..=21).contains(&t)
            }
            (false, Some(&b)) => matches!(b & 0x1f, 1 | 5),
            _ => false,
        }
    }
}

/// The NAL units of an Annex B byte stream (start codes removed, trailing zero bytes kept off).
pub fn annex_b_units(stream: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= stream.len() {
        if stream[i] == 0 && stream[i + 1] == 0 && stream[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut units = Vec::with_capacity(starts.len());
    for (n, &start) in starts.iter().enumerate() {
        let mut end = starts.get(n + 1).map_or(stream.len(), |&next| next - 3);
        while end > start && stream[end - 1] == 0 {
            end -= 1;
        }
        units.push(&stream[start..end]);
    }
    units
}

#[cfg(test)]
#[path = "slice_qp_tests.rs"]
mod tests;
