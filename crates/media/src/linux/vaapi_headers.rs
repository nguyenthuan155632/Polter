//! H.264 and HEVC parameter sets and slice headers written by the VA-API backend when the
//! driver takes packed headers. They describe exactly the stream the encoder is set up for:
//! no B-frames, one reference, one slice, POC and frame_num of 8 bits, BT.709 in video or full
//! range, and for HEVC either Main (8-bit 4:2:0) or Main 4:4:4 10.

use super::gpu::AvcProfile;

/// Writes bits most significant first.
#[derive(Default)]
pub(crate) struct BitWriter {
    bytes: Vec<u8>,
    bits: usize,
}

impl BitWriter {
    pub(crate) fn bit(&mut self, b: bool) {
        if self.bits.is_multiple_of(8) {
            self.bytes.push(0);
        }
        if b {
            let last = self.bytes.len() - 1;
            self.bytes[last] |= 0x80 >> (self.bits % 8);
        }
        self.bits += 1;
    }

    pub(crate) fn u(&mut self, n: u32, value: u32) {
        for i in (0..n).rev() {
            self.bit((u64::from(value) >> i) & 1 == 1);
        }
    }

    pub(crate) fn flag(&mut self, b: bool) {
        self.bit(b);
    }

    /// Unsigned Exp-Golomb.
    pub(crate) fn ue(&mut self, value: u32) {
        let v = u64::from(value) + 1;
        let len = 64 - v.leading_zeros();
        for _ in 0..len - 1 {
            self.bit(false);
        }
        for i in (0..len).rev() {
            self.bit((v >> i) & 1 == 1);
        }
    }

    /// Signed Exp-Golomb.
    pub(crate) fn se(&mut self, value: i32) {
        let mapped = if value <= 0 {
            (-(i64::from(value)) * 2) as u32
        } else {
            (i64::from(value) * 2 - 1) as u32
        };
        self.ue(mapped);
    }

    /// rbsp_trailing_bits (also HEVC byte_alignment): a one, then zeros to the byte end.
    pub(crate) fn trailing(&mut self) {
        self.bit(true);
        while !self.bits.is_multiple_of(8) {
            self.bit(false);
        }
    }

    #[cfg(test)]
    fn bit_len(&self) -> usize {
        self.bits
    }
}

/// Appends one NAL unit with a 4-byte start code and emulation prevention. Returns the number of
/// meaningful bits written (start code, header, payload and emulation bytes; no padding).
fn push_nal(out: &mut Vec<u8>, header: &[u8], body: &BitWriter) -> u32 {
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(header);
    let mut zeros = 0;
    let mut inserted = 0u32;
    for &b in &body.bytes {
        if zeros == 2 && b <= 3 {
            out.push(3);
            inserted += 1;
            zeros = 0;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    ((4 + header.len()) * 8 + body.bits) as u32 + inserted * 8
}

/// What the H.264 headers describe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AvcStream {
    pub profile: AvcProfile,
    pub level_idc: u8,
    /// Visible size (even).
    pub width: u32,
    pub height: u32,
    /// Coded size (multiples of 16).
    pub coded_width: u32,
    pub coded_height: u32,
    pub fps: u32,
    /// Full range (0-255) instead of video range.
    pub full_range: bool,
}

/// log2 of MaxFrameNum and MaxPicOrderCntLsb (8 bits each).
pub(crate) const LOG2_MAX_FRAME_NUM: u32 = 8;
pub(crate) const LOG2_MAX_POC_LSB: u32 = 8;

fn colour_vui(w: &mut BitWriter, full_range: bool) {
    w.flag(true); // video_signal_type_present_flag
    w.u(3, 5); // video_format: unspecified
    w.flag(full_range); // video_full_range_flag
    w.flag(true); // colour_description_present_flag
    w.u(8, 1); // colour_primaries: BT.709
    w.u(8, 1); // transfer_characteristics: BT.709
    w.u(8, 1); // matrix_coefficients: BT.709
    w.flag(false); // chroma_loc_info_present_flag
}

/// SPS and PPS, in that order, as one Annex B buffer.
pub(crate) fn avc_parameter_sets(s: &AvcStream) -> Vec<u8> {
    let mut out = Vec::new();
    let idc = s.profile.idc();
    let mut w = BitWriter::default();
    w.u(8, u32::from(idc));
    let (set0, set1, set4, set5) = match s.profile {
        // Constrained Baseline: baseline and main compatible.
        AvcProfile::ConstrainedBaseline => (true, true, false, false),
        // Progressive only, no B slices.
        AvcProfile::Main | AvcProfile::High => (false, false, true, true),
    };
    w.flag(set0);
    w.flag(set1);
    w.flag(false); // constraint_set2_flag
    w.flag(false); // constraint_set3_flag
    w.flag(set4);
    w.flag(set5);
    w.u(2, 0);
    w.u(8, u32::from(s.level_idc));
    w.ue(0); // seq_parameter_set_id
    if idc == 100 {
        w.ue(1); // chroma_format_idc 4:2:0
        w.ue(0); // bit_depth_luma_minus8
        w.ue(0); // bit_depth_chroma_minus8
        w.flag(false); // qpprime_y_zero_transform_bypass_flag
        w.flag(false); // seq_scaling_matrix_present_flag
    }
    w.ue(LOG2_MAX_FRAME_NUM - 4);
    w.ue(0); // pic_order_cnt_type
    w.ue(LOG2_MAX_POC_LSB - 4);
    w.ue(1); // max_num_ref_frames
    w.flag(false); // gaps_in_frame_num_value_allowed_flag
    w.ue(s.coded_width / 16 - 1);
    w.ue(s.coded_height / 16 - 1);
    w.flag(true); // frame_mbs_only_flag
    w.flag(true); // direct_8x8_inference_flag
    let crop = s.coded_width != s.width || s.coded_height != s.height;
    w.flag(crop);
    if crop {
        w.ue(0);
        w.ue((s.coded_width - s.width) / 2);
        w.ue(0);
        w.ue((s.coded_height - s.height) / 2);
    }
    w.flag(true); // vui_parameters_present_flag
    w.flag(false); // aspect_ratio_info_present_flag
    w.flag(false); // overscan_info_present_flag
    colour_vui(&mut w, s.full_range);
    w.flag(true); // timing_info_present_flag
    w.u(32, 1); // num_units_in_tick
    w.u(32, s.fps.max(1) * 2); // time_scale
    w.flag(false); // fixed_frame_rate_flag: capture is variable
    w.flag(false); // nal_hrd_parameters_present_flag
    w.flag(false); // vcl_hrd_parameters_present_flag
    w.flag(false); // pic_struct_present_flag
    w.flag(true); // bitstream_restriction_flag
    w.flag(true); // motion_vectors_over_pic_boundaries_flag
    w.ue(0); // max_bytes_per_pic_denom
    w.ue(0); // max_bits_per_mb_denom
    w.ue(15); // log2_max_mv_length_horizontal
    w.ue(15); // log2_max_mv_length_vertical
    w.ue(0); // max_num_reorder_frames: decoders output at once
    w.ue(1); // max_dec_frame_buffering
    w.trailing();
    push_nal(&mut out, &[0x67], &w);

    let mut w = BitWriter::default();
    w.ue(0); // pic_parameter_set_id
    w.ue(0); // seq_parameter_set_id
    w.flag(s.profile != AvcProfile::ConstrainedBaseline); // entropy_coding_mode_flag
    w.flag(false); // bottom_field_pic_order_in_frame_present_flag
    w.ue(0); // num_slice_groups_minus1
    w.ue(0); // num_ref_idx_l0_default_active_minus1
    w.ue(0); // num_ref_idx_l1_default_active_minus1
    w.flag(false); // weighted_pred_flag
    w.u(2, 0); // weighted_bipred_idc
    w.se(0); // pic_init_qp_minus26
    w.se(0); // pic_init_qs_minus26
    w.se(0); // chroma_qp_index_offset
    w.flag(true); // deblocking_filter_control_present_flag
    w.flag(false); // constrained_intra_pred_flag
    w.flag(false); // redundant_pic_cnt_present_flag
    if s.profile == AvcProfile::High {
        w.flag(true); // transform_8x8_mode_flag
        w.flag(false); // pic_scaling_matrix_present_flag
        w.se(0); // second_chroma_qp_index_offset
    }
    w.trailing();
    push_nal(&mut out, &[0x68], &w);
    out
}

/// Slice header of one whole-picture slice: the bytes and their exact bit length (the slice
/// data that follows is not byte aligned in H.264).
pub(crate) fn avc_slice_header(
    s: &AvcStream,
    idr: bool,
    frame_num: u32,
    idr_pic_id: u32,
    poc_lsb: u32,
) -> (Vec<u8>, u32) {
    let mut w = BitWriter::default();
    w.ue(0); // first_mb_in_slice
    w.ue(if idr { 7 } else { 5 }); // slice_type: all I / all P
    w.ue(0); // pic_parameter_set_id
    w.u(LOG2_MAX_FRAME_NUM, frame_num);
    if idr {
        w.ue(idr_pic_id);
    }
    w.u(LOG2_MAX_POC_LSB, poc_lsb);
    if !idr {
        w.flag(false); // num_ref_idx_active_override_flag
        w.flag(false); // ref_pic_list_modification_flag_l0
    }
    // dec_ref_pic_marking (nal_ref_idc != 0)
    if idr {
        w.flag(false); // no_output_of_prior_pics_flag
        w.flag(false); // long_term_reference_flag
    } else {
        w.flag(false); // adaptive_ref_pic_marking_mode_flag
    }
    if !idr && s.profile != AvcProfile::ConstrainedBaseline {
        w.ue(0); // cabac_init_idc
    }
    w.se(0); // slice_qp_delta
    w.ue(0); // disable_deblocking_filter_idc
    w.se(0); // slice_alpha_c0_offset_div2
    w.se(0); // slice_beta_offset_div2
    let mut out = Vec::new();
    let bits = push_nal(&mut out, &[if idr { 0x65 } else { 0x41 }], &w);
    (out, bits)
}

/// HEVC coding tools a driver supports or requires, and the block sizes it uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HevcTools {
    pub log2_min_cb_minus3: u32,
    pub log2_diff_max_min_cb: u32,
    pub log2_min_tb_minus2: u32,
    pub log2_diff_max_min_tb: u32,
    pub depth_inter: u32,
    pub depth_intra: u32,
    pub amp: bool,
    pub sao: bool,
    pub temporal_mvp: bool,
    pub strong_intra_smoothing: bool,
    pub sign_data_hiding: bool,
    pub cu_qp_delta: bool,
    pub transform_skip: bool,
    pub constrained_intra_pred: bool,
    /// P pictures are coded as B slices with list 1 equal to list 0 (low-power Intel).
    pub gpb: bool,
}

impl Default for HevcTools {
    /// 32x32 CTU, 16x16 minimum CU, 4..32 transforms: what drivers accept when they do not say.
    fn default() -> HevcTools {
        HevcTools {
            log2_min_cb_minus3: 1,
            log2_diff_max_min_cb: 1,
            log2_min_tb_minus2: 0,
            log2_diff_max_min_tb: 3,
            depth_inter: 3,
            depth_intra: 3,
            amp: false,
            sao: false,
            temporal_mvp: false,
            strong_intra_smoothing: false,
            sign_data_hiding: false,
            cu_qp_delta: true,
            transform_skip: false,
            constrained_intra_pred: false,
            gpb: false,
        }
    }
}

impl HevcTools {
    /// CTU edge in pixels.
    pub(crate) fn ctu_size(&self) -> u32 {
        1 << (self.log2_min_cb_minus3 + 3 + self.log2_diff_max_min_cb)
    }

    /// Minimum coding block edge in pixels.
    pub(crate) fn min_cb_size(&self) -> u32 {
        1 << (self.log2_min_cb_minus3 + 3)
    }
}

/// What the HEVC headers describe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HevcStream {
    pub level_idc: u8,
    pub width: u32,
    pub height: u32,
    /// Coded size (multiples of the minimum coding block).
    pub coded_width: u32,
    pub coded_height: u32,
    pub fps: u32,
    pub tools: HevcTools,
    /// Full range (0-255) instead of video range.
    pub full_range: bool,
    /// Main 4:4:4 10 (10-bit 4:4:4) instead of Main (8-bit 4:2:0).
    pub chroma444: bool,
}

fn hevc_profile_tier_level(w: &mut BitWriter, s: &HevcStream) {
    w.u(2, 0); // general_profile_space
    w.flag(false); // general_tier_flag: Main
    if s.chroma444 {
        w.u(5, 4); // general_profile_idc: format range extensions
        for j in 0..32 {
            w.flag(j == 4);
        }
    } else {
        w.u(5, 1); // general_profile_idc: Main
        for j in 0..32 {
            w.flag(j == 1 || j == 2); // Main is also decodable as Main 10
        }
    }
    w.flag(true); // general_progressive_source_flag
    w.flag(false); // general_interlaced_source_flag
    w.flag(false); // general_non_packed_constraint_flag
    w.flag(true); // general_frame_only_constraint_flag
    if s.chroma444 {
        // Main 4:4:4 10 (table A.2): at most 12 and 10 bits, not 8; not limited to 4:2:2,
        // 4:2:0 or monochrome; not intra only, not one picture; lower bit rate.
        w.flag(true); // general_max_12bit_constraint_flag
        w.flag(true); // general_max_10bit_constraint_flag
        w.flag(false); // general_max_8bit_constraint_flag
        w.flag(false); // general_max_422chroma_constraint_flag
        w.flag(false); // general_max_420chroma_constraint_flag
        w.flag(false); // general_max_monochrome_constraint_flag
        w.flag(false); // general_intra_constraint_flag
        w.flag(false); // general_one_picture_only_constraint_flag
        w.flag(true); // general_lower_bit_rate_constraint_flag
        w.u(32, 0); // general_reserved_zero_34bits + general_inbld_flag (35 bits)
        w.u(3, 0);
    } else {
        w.u(32, 0); // general_reserved_zero_43bits + general_inbld_flag (44 bits)
        w.u(12, 0);
    }
    w.u(8, u32::from(s.level_idc));
}

fn hevc_nal_header(kind: u8) -> [u8; 2] {
    [kind << 1, 1]
}

/// VPS, SPS and PPS, in that order, as one Annex B buffer.
pub(crate) fn hevc_parameter_sets(s: &HevcStream) -> Vec<u8> {
    let t = &s.tools;
    let mut out = Vec::new();

    let mut w = BitWriter::default();
    w.u(4, 0); // vps_video_parameter_set_id
    w.flag(true); // vps_base_layer_internal_flag
    w.flag(true); // vps_base_layer_available_flag
    w.u(6, 0); // vps_max_layers_minus1
    w.u(3, 0); // vps_max_sub_layers_minus1
    w.flag(true); // vps_temporal_id_nesting_flag
    w.u(16, 0xffff);
    hevc_profile_tier_level(&mut w, s);
    w.flag(false); // vps_sub_layer_ordering_info_present_flag
    w.ue(1); // vps_max_dec_pic_buffering_minus1
    w.ue(0); // vps_max_num_reorder_pics
    w.ue(0); // vps_max_latency_increase_plus1
    w.u(6, 0); // vps_max_layer_id
    w.ue(0); // vps_num_layer_sets_minus1
    w.flag(false); // vps_timing_info_present_flag
    w.flag(false); // vps_extension_flag
    w.trailing();
    push_nal(&mut out, &hevc_nal_header(32), &w);

    let mut w = BitWriter::default();
    w.u(4, 0); // sps_video_parameter_set_id
    w.u(3, 0); // sps_max_sub_layers_minus1
    w.flag(true); // sps_temporal_id_nesting_flag
    hevc_profile_tier_level(&mut w, s);
    w.ue(0); // sps_seq_parameter_set_id
    if s.chroma444 {
        w.ue(3); // chroma_format_idc 4:4:4
        w.flag(false); // separate_colour_plane_flag
    } else {
        w.ue(1); // chroma_format_idc 4:2:0
    }
    w.ue(s.coded_width);
    w.ue(s.coded_height);
    let crop = s.coded_width != s.width || s.coded_height != s.height;
    w.flag(crop); // conformance_window_flag
    if crop {
        w.ue(0);
        w.ue((s.coded_width - s.width) / 2);
        w.ue(0);
        w.ue((s.coded_height - s.height) / 2);
    }
    let depth = if s.chroma444 { 2 } else { 0 };
    w.ue(depth); // bit_depth_luma_minus8
    w.ue(depth); // bit_depth_chroma_minus8
    w.ue(LOG2_MAX_POC_LSB - 4);
    w.flag(false); // sps_sub_layer_ordering_info_present_flag
    w.ue(1); // sps_max_dec_pic_buffering_minus1
    w.ue(0); // sps_max_num_reorder_pics
    w.ue(0); // sps_max_latency_increase_plus1
    w.ue(t.log2_min_cb_minus3);
    w.ue(t.log2_diff_max_min_cb);
    w.ue(t.log2_min_tb_minus2);
    w.ue(t.log2_diff_max_min_tb);
    w.ue(t.depth_inter);
    w.ue(t.depth_intra);
    w.flag(false); // scaling_list_enabled_flag
    w.flag(t.amp);
    w.flag(t.sao);
    w.flag(false); // pcm_enabled_flag
                   // One short-term reference set: the previous picture.
    w.ue(1); // num_short_term_ref_pic_sets
    w.ue(1); // num_negative_pics
    w.ue(0); // num_positive_pics
    w.ue(0); // delta_poc_s0_minus1
    w.flag(true); // used_by_curr_pic_s0_flag
    w.flag(false); // long_term_ref_pics_present_flag
    w.flag(t.temporal_mvp);
    w.flag(t.strong_intra_smoothing);
    w.flag(true); // vui_parameters_present_flag
    w.flag(false); // aspect_ratio_info_present_flag
    w.flag(false); // overscan_info_present_flag
    colour_vui(&mut w, s.full_range);
    w.flag(false); // neutral_chroma_indication_flag
    w.flag(false); // field_seq_flag
    w.flag(false); // frame_field_info_present_flag
    w.flag(false); // default_display_window_flag
    w.flag(true); // vui_timing_info_present_flag
    w.u(32, 1); // vui_num_units_in_tick
    w.u(32, s.fps.max(1)); // vui_time_scale
    w.flag(false); // vui_poc_proportional_to_timing_flag
    w.flag(false); // vui_hrd_parameters_present_flag
    w.flag(false); // bitstream_restriction_flag
    w.flag(false); // sps_extension_present_flag
    w.trailing();
    push_nal(&mut out, &hevc_nal_header(33), &w);

    let mut w = BitWriter::default();
    w.ue(0); // pps_pic_parameter_set_id
    w.ue(0); // pps_seq_parameter_set_id
    w.flag(false); // dependent_slice_segments_enabled_flag
    w.flag(false); // output_flag_present_flag
    w.u(3, 0); // num_extra_slice_header_bits
    w.flag(t.sign_data_hiding);
    w.flag(false); // cabac_init_present_flag
    w.ue(0); // num_ref_idx_l0_default_active_minus1
    w.ue(0); // num_ref_idx_l1_default_active_minus1
    w.se(0); // init_qp_minus26
    w.flag(t.constrained_intra_pred);
    w.flag(t.transform_skip);
    w.flag(t.cu_qp_delta);
    if t.cu_qp_delta {
        w.ue(0); // diff_cu_qp_delta_depth
    }
    w.se(0); // pps_cb_qp_offset
    w.se(0); // pps_cr_qp_offset
    w.flag(false); // pps_slice_chroma_qp_offsets_present_flag
    w.flag(false); // weighted_pred_flag
    w.flag(false); // weighted_bipred_flag
    w.flag(false); // transquant_bypass_enabled_flag
    w.flag(false); // tiles_enabled_flag
    w.flag(false); // entropy_coding_sync_enabled_flag
    w.flag(false); // pps_loop_filter_across_slices_enabled_flag
    w.flag(false); // deblocking_filter_control_present_flag
    w.flag(false); // pps_scaling_list_data_present_flag
    w.flag(false); // lists_modification_present_flag
    w.ue(0); // log2_parallel_merge_level_minus2
    w.flag(false); // slice_segment_header_extension_present_flag
    w.flag(false); // pps_extension_present_flag
    w.trailing();
    push_nal(&mut out, &hevc_nal_header(34), &w);
    out
}

/// HEVC slice_type of the pictures this stream codes.
pub(crate) fn hevc_slice_type(tools: &HevcTools, idr: bool) -> u32 {
    match (idr, tools.gpb) {
        (true, _) => 2,      // I
        (false, true) => 0,  // B with list 1 = list 0
        (false, false) => 1, // P
    }
}

/// Slice segment header of one whole-picture slice, byte aligned as HEVC requires.
pub(crate) fn hevc_slice_header(s: &HevcStream, idr: bool, poc_lsb: u32) -> (Vec<u8>, u32) {
    let t = &s.tools;
    let slice_type = hevc_slice_type(t, idr);
    let mut w = BitWriter::default();
    w.flag(true); // first_slice_segment_in_pic_flag
    if idr {
        w.flag(false); // no_output_of_prior_pics_flag
    }
    w.ue(0); // slice_pic_parameter_set_id
    w.ue(slice_type);
    let mut temporal_mvp = false;
    if !idr {
        w.u(LOG2_MAX_POC_LSB, poc_lsb);
        w.flag(true); // short_term_ref_pic_set_sps_flag (index takes no bits: one set)
        if t.temporal_mvp {
            temporal_mvp = true;
            w.flag(true); // slice_temporal_mvp_enabled_flag
        }
    }
    if t.sao {
        w.flag(true); // slice_sao_luma_flag
        w.flag(true); // slice_sao_chroma_flag
    }
    if !idr {
        w.flag(false); // num_ref_idx_active_override_flag
        if slice_type == 0 {
            w.flag(false); // mvd_l1_zero_flag
        }
        if temporal_mvp && slice_type == 0 {
            w.flag(true); // collocated_from_l0_flag
        }
        w.ue(0); // five_minus_max_num_merge_cand
    }
    w.se(0); // slice_qp_delta
    w.trailing(); // byte_alignment()
    let nal_type = if idr { 19 } else { 1 }; // IDR_W_RADL / TRAIL_R
    let mut out = Vec::new();
    let bits = push_nal(&mut out, &hevc_nal_header(nal_type), &w);
    (out, bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exp_golomb() {
        let mut w = BitWriter::default();
        w.ue(0);
        w.ue(1);
        w.ue(2);
        w.ue(3);
        w.se(-1);
        w.se(1);
        // 1 010 011 00100 011 010
        assert_eq!(w.bit_len(), 1 + 3 + 3 + 5 + 3 + 3);
        assert_eq!(w.bytes, [0b1010_0110, 0b0100_0110, 0b1000_0000]);
    }

    #[test]
    fn hevc_sps_reads_back_as_the_stream_it_describes() {
        use crate::colour::{hevc_sps_format, StreamFormat};
        for (chroma444, full_range, want) in [
            (false, false, StreamFormat::new(8, 1, Some(false))),
            (false, true, StreamFormat::new(8, 1, Some(true))),
            (true, false, StreamFormat::new(10, 3, Some(false))),
            (true, true, StreamFormat::new(10, 3, Some(true))),
        ] {
            let stream = HevcStream {
                level_idc: 120,
                width: 1278,
                height: 718,
                coded_width: 1280,
                coded_height: 720,
                fps: 60,
                tools: HevcTools::default(),
                full_range,
                chroma444,
            };
            let sets = hevc_parameter_sets(&stream);
            // VPS, SPS, PPS with 4-byte start codes; the SPS header is 0x42 0x01.
            let at = sets
                .windows(6)
                .position(|w| w == [0, 0, 0, 1, 0x42, 1])
                .unwrap();
            let end = sets[at + 4..]
                .windows(4)
                .position(|w| w == [0, 0, 0, 1])
                .unwrap();
            let sps = &sets[at + 4..at + 4 + end];
            assert_eq!(hevc_sps_format(sps), Some(want), "{chroma444} {full_range}");
            // The profile: Main, or format range extensions.
            assert_eq!(sps[3] & 0x1f, if chroma444 { 4 } else { 1 });
        }
    }

    #[test]
    fn emulation_prevention_is_counted() {
        let mut w = BitWriter::default();
        w.u(32, 0x0000_0100);
        let mut out = Vec::new();
        let bits = push_nal(&mut out, &[0x65], &w);
        assert_eq!(out, [0, 0, 0, 1, 0x65, 0, 0, 3, 1, 0]);
        assert_eq!(bits, (5 + 4 + 1) * 8);
    }
}
