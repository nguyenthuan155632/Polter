//! C types and constants of libva (2.x) used by the VA-API encoder.
//!
//! The structs are generated from the libva headers; their sizes, alignments and field offsets
//! are checked at compile time below against numbers probed from the real headers (libva 2.14)
//! on x86_64 and aarch64. Bit fields are `u32` words written through [`Bits`], whose positions
//! were probed the same way.

#![allow(
    clippy::upper_case_acronyms,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code
)]

use core::ffi::{c_char, c_int, c_uint, c_void};

pub(crate) use super::gpu::Bits;

pub(crate) type VADisplay = *mut c_void;
pub(crate) type VAStatus = i32;

pub(crate) const VA_STATUS_SUCCESS: i32 = 0;
pub(crate) const VA_STATUS_ERROR_ENCODING_ERROR: i32 = 24;
pub(crate) const VA_INVALID_ID: u32 = 0xffffffff;
pub(crate) const VA_ATTRIB_NOT_SUPPORTED: u32 = 0x80000000;
pub(crate) const VAProfileNone: i32 = -1;
pub(crate) const VAProfileH264ConstrainedBaseline: i32 = 13;
pub(crate) const VAProfileH264Main: i32 = 6;
pub(crate) const VAProfileH264High: i32 = 7;
pub(crate) const VAProfileHEVCMain: i32 = 17;
pub(crate) const VAProfileHEVCMain444_10: i32 = 27;
pub(crate) const VAEntrypointEncSlice: i32 = 6;
pub(crate) const VAEntrypointEncSliceLP: i32 = 8;
pub(crate) const VAEntrypointVideoProc: i32 = 10;
pub(crate) const VAConfigAttribRTFormat: i32 = 0;
pub(crate) const VAConfigAttribRateControl: i32 = 5;
pub(crate) const VAConfigAttribEncPackedHeaders: i32 = 10;
pub(crate) const VAConfigAttribEncMaxRefFrames: i32 = 13;
pub(crate) const VAConfigAttribMaxPictureWidth: i32 = 18;
pub(crate) const VAConfigAttribMaxPictureHeight: i32 = 19;
pub(crate) const VAConfigAttribEncHEVCFeatures: i32 = 50;
pub(crate) const VAConfigAttribEncHEVCBlockSizes: i32 = 51;
pub(crate) const VA_RT_FORMAT_YUV420: u32 = 1;
pub(crate) const VA_RT_FORMAT_YUV444_10: u32 = 0x400;
pub(crate) const VA_RT_FORMAT_RGB32: u32 = 0x20000;
pub(crate) const VA_RC_CBR: u32 = 2;
pub(crate) const VA_RC_VBR: u32 = 4;
pub(crate) const VA_RC_CQP: u32 = 16;
pub(crate) const VA_ENC_PACKED_HEADER_SEQUENCE: u32 = 1;
pub(crate) const VA_ENC_PACKED_HEADER_PICTURE: u32 = 2;
pub(crate) const VA_ENC_PACKED_HEADER_SLICE: u32 = 4;
pub(crate) const VA_ENC_PACKED_HEADER_MISC: u32 = 8;
pub(crate) const VAGenericValueTypeInteger: i32 = 1;
pub(crate) const VASurfaceAttribPixelFormat: i32 = 1;
pub(crate) const VA_SURFACE_ATTRIB_SETTABLE: u32 = 2;
pub(crate) const VA_FOURCC_NV12: u32 = 0x3231564e;
/// Packed 10-bit 4:4:4: Cb, Y, Cr and alpha in bits 0-9, 10-19, 20-29 and 30-31.
pub(crate) const VA_FOURCC_Y410: u32 = 0x30313459;
pub(crate) const VA_FOURCC_BGRX: u32 = 0x58524742;
pub(crate) const VA_FOURCC_BGRA: u32 = 0x41524742;
/// 32-bit pixels R, G, B, X in memory.
pub(crate) const VA_FOURCC_RGBX: u32 = 0x58424752;
pub(crate) const VAGenericValueTypePointer: i32 = 3;
pub(crate) const VASurfaceAttribMemoryType: i32 = 6;
pub(crate) const VASurfaceAttribExternalBufferDescriptor: i32 = 7;
/// Memory type of a surface imported from DMA-BUF descriptors ([`VADRMPRIMESurfaceDescriptor`]).
pub(crate) const VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2: u32 = 0x40000000;
pub(crate) const VA_PROGRESSIVE: u32 = 1;
pub(crate) const VAEncCodedBufferType: i32 = 21;
pub(crate) const VAEncSequenceParameterBufferType: i32 = 22;
pub(crate) const VAEncPictureParameterBufferType: i32 = 23;
pub(crate) const VAEncSliceParameterBufferType: i32 = 24;
pub(crate) const VAEncPackedHeaderParameterBufferType: i32 = 25;
pub(crate) const VAEncPackedHeaderDataBufferType: i32 = 26;
pub(crate) const VAEncMiscParameterBufferType: i32 = 27;
pub(crate) const VAProcPipelineParameterBufferType: i32 = 41;
pub(crate) const VAEncPackedHeaderSequence: i32 = 1;
pub(crate) const VAEncPackedHeaderSlice: i32 = 3;
pub(crate) const VAEncMiscParameterTypeFrameRate: i32 = 0;
pub(crate) const VAEncMiscParameterTypeRateControl: i32 = 1;
pub(crate) const VAEncMiscParameterTypeHRD: i32 = 5;
pub(crate) const VAEncMiscParameterTypeQualityLevel: i32 = 6;
pub(crate) const VA_PICTURE_H264_INVALID: u32 = 1;
pub(crate) const VA_PICTURE_H264_SHORT_TERM_REFERENCE: u32 = 8;
pub(crate) const VA_PICTURE_HEVC_INVALID: u32 = 1;
pub(crate) const VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE: u32 = 16;
pub(crate) const VAProcColorStandardBT709: i32 = 2;
pub(crate) const VAProcColorStandardSRGB: i32 = 8;
pub(crate) const VA_SOURCE_RANGE_REDUCED: u8 = 1;
pub(crate) const VA_SOURCE_RANGE_FULL: u8 = 2;
pub(crate) const VA_FILTER_SCALING_DEFAULT: u32 = 0;
pub(crate) const VA_FILTER_SCALING_HQ: u32 = 0x200;
pub(crate) const VAProcPerformanceMode: i32 = 2;
pub(crate) const VAConfigAttribPredictionDirection: i32 = 39;
pub(crate) const VA_PREDICTION_DIRECTION_PREVIOUS: u32 = 1;
pub(crate) const VA_PREDICTION_DIRECTION_FUTURE: u32 = 2;
pub(crate) const VA_PREDICTION_DIRECTION_BI_NOT_EMPTY: u32 = 4;
pub(crate) const VA_CODED_BUF_STATUS_SLICE_OVERFLOW_MASK: u32 = 0x200;

pub(crate) type VAMessageCallback = Option<unsafe extern "C" fn(*mut c_void, *const c_char)>;

/// Entry points of libva-drm.so.2.
pub(crate) type FnGetDisplayDRM = unsafe extern "C" fn(fd: c_int) -> VADisplay;

/// Entry points of libva.so.2 (names without the `va` prefix).
pub(crate) type FnInitialize = unsafe extern "C" fn(VADisplay, *mut c_int, *mut c_int) -> VAStatus;
pub(crate) type FnTerminate = unsafe extern "C" fn(VADisplay) -> VAStatus;
pub(crate) type FnQueryVendorString = unsafe extern "C" fn(VADisplay) -> *const c_char;
pub(crate) type FnSetCallback =
    unsafe extern "C" fn(VADisplay, VAMessageCallback, *mut c_void) -> VAMessageCallback;
pub(crate) type FnMaxNum = unsafe extern "C" fn(VADisplay) -> c_int;
pub(crate) type FnQueryConfigProfiles =
    unsafe extern "C" fn(VADisplay, *mut i32, *mut c_int) -> VAStatus;
pub(crate) type FnQueryConfigEntrypoints =
    unsafe extern "C" fn(VADisplay, i32, *mut i32, *mut c_int) -> VAStatus;
pub(crate) type FnGetConfigAttributes =
    unsafe extern "C" fn(VADisplay, i32, i32, *mut VAConfigAttrib, c_int) -> VAStatus;
pub(crate) type FnCreateConfig =
    unsafe extern "C" fn(VADisplay, i32, i32, *mut VAConfigAttrib, c_int, *mut u32) -> VAStatus;
pub(crate) type FnDestroyId = unsafe extern "C" fn(VADisplay, u32) -> VAStatus;
pub(crate) type FnCreateSurfaces = unsafe extern "C" fn(
    VADisplay,
    c_uint,
    c_uint,
    c_uint,
    *mut u32,
    c_uint,
    *mut VASurfaceAttrib,
    c_uint,
) -> VAStatus;
pub(crate) type FnDestroySurfaces = unsafe extern "C" fn(VADisplay, *mut u32, c_int) -> VAStatus;
pub(crate) type FnCreateContext = unsafe extern "C" fn(
    VADisplay,
    u32,
    c_int,
    c_int,
    c_int,
    *mut u32,
    c_int,
    *mut u32,
) -> VAStatus;
pub(crate) type FnCreateBuffer =
    unsafe extern "C" fn(VADisplay, u32, i32, c_uint, c_uint, *mut c_void, *mut u32) -> VAStatus;
pub(crate) type FnMapBuffer = unsafe extern "C" fn(VADisplay, u32, *mut *mut c_void) -> VAStatus;
pub(crate) type FnBeginPicture = unsafe extern "C" fn(VADisplay, u32, u32) -> VAStatus;
pub(crate) type FnRenderPicture = unsafe extern "C" fn(VADisplay, u32, *mut u32, c_int) -> VAStatus;
pub(crate) type FnQueryImageFormats =
    unsafe extern "C" fn(VADisplay, *mut VAImageFormat, *mut c_int) -> VAStatus;
pub(crate) type FnDeriveImage = unsafe extern "C" fn(VADisplay, u32, *mut VAImage) -> VAStatus;
pub(crate) type FnCreateImage =
    unsafe extern "C" fn(VADisplay, *mut VAImageFormat, c_int, c_int, *mut VAImage) -> VAStatus;
pub(crate) type FnPutImage = unsafe extern "C" fn(
    VADisplay,
    u32,
    u32,
    c_int,
    c_int,
    c_uint,
    c_uint,
    c_int,
    c_int,
    c_uint,
    c_uint,
) -> VAStatus;

/// `VAGenericValue`: a type tag and a value union.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAGenericValue {
    pub r#type: i32,
    pub value: VAGenericValueUnion,
}

/// The value union of [`VAGenericValue`].
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) union VAGenericValueUnion {
    pub i: i32,
    pub f: f32,
    pub p: *mut c_void,
}

/// `VAEncMiscParameterBuffer` followed by its parameter struct, as drivers read it.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAMisc<T: Copy> {
    pub r#type: i32,
    pub param: T,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAConfigAttrib {
    pub r#type: i32,
    pub value: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VASurfaceAttrib {
    pub r#type: i32,
    pub flags: u32,
    pub value: VAGenericValue,
}

/// One buffer object of a [`VADRMPRIMESurfaceDescriptor`] (`va_drmcommon.h`).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VADRMPRIMEObject {
    pub fd: c_int,
    pub size: u32,
    pub drm_format_modifier: u64,
}

/// One layer of a [`VADRMPRIMESurfaceDescriptor`]: a DRM format and its planes.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VADRMPRIMELayer {
    pub drm_format: u32,
    pub num_planes: u32,
    pub object_index: [u32; 4],
    pub offset: [u32; 4],
    pub pitch: [u32; 4],
}

/// `VADRMPRIMESurfaceDescriptor`: a surface made of DMA-BUF objects (memory type
/// [`VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2`]).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VADRMPRIMESurfaceDescriptor {
    pub fourcc: u32,
    pub width: u32,
    pub height: u32,
    pub num_objects: u32,
    pub objects: [VADRMPRIMEObject; 4],
    pub num_layers: u32,
    pub layers: [VADRMPRIMELayer; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAImageFormat {
    pub fourcc: u32,
    pub byte_order: u32,
    pub bits_per_pixel: u32,
    pub depth: u32,
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
    pub alpha_mask: u32,
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAImage {
    pub image_id: u32,
    pub format: VAImageFormat,
    pub buf: u32,
    pub width: u16,
    pub height: u16,
    pub data_size: u32,
    pub num_planes: u32,
    pub pitches: [u32; 3],
    pub offsets: [u32; 3],
    pub num_palette_entries: i32,
    pub entry_bytes: i32,
    pub component_order: [i8; 4],
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VACodedBufferSegment {
    pub size: u32,
    pub bit_offset: u32,
    pub status: u32,
    pub reserved: u32,
    pub buf: *mut c_void,
    pub next: *mut c_void,
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAEncPackedHeaderParameterBuffer {
    pub r#type: u32,
    pub bit_length: u32,
    pub has_emulation_bytes: u8,
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAEncMiscParameterRateControl {
    pub bits_per_second: u32,
    pub target_percentage: u32,
    pub window_size: u32,
    pub initial_qp: u32,
    pub min_qp: u32,
    pub basic_unit_size: u32,
    /// Bit fields: reset, disable_frame_skip, disable_bit_stuffing, mb_rate_control, temporal_id, cfs_I_frames, enable_parallel_brc, enable_dynamic_scaling, frame_tolerance_mode, reserved.
    pub rc_flags: u32,
    pub ICQ_quality_factor: u32,
    pub max_qp: u32,
    pub quality_factor: u32,
    pub target_frame_size: u32,
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAEncMiscParameterHRD {
    pub initial_buffer_fullness: u32,
    pub buffer_size: u32,
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAEncMiscParameterFrameRate {
    pub framerate: u32,
    /// Bit fields: temporal_id, reserved.
    pub framerate_flags: u32,
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAEncMiscParameterBufferQualityLevel {
    pub quality_level: u32,
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAPictureH264 {
    pub picture_id: u32,
    pub frame_idx: u32,
    pub flags: u32,
    pub TopFieldOrderCnt: i32,
    pub BottomFieldOrderCnt: i32,
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAEncSequenceParameterBufferH264 {
    pub seq_parameter_set_id: u8,
    pub level_idc: u8,
    pub intra_period: u32,
    pub intra_idr_period: u32,
    pub ip_period: u32,
    pub bits_per_second: u32,
    pub max_num_ref_frames: u32,
    pub picture_width_in_mbs: u16,
    pub picture_height_in_mbs: u16,
    /// Bit fields: chroma_format_idc, frame_mbs_only_flag, mb_adaptive_frame_field_flag, seq_scaling_matrix_present_flag, direct_8x8_inference_flag, log2_max_frame_num_minus4, pic_order_cnt_type, log2_max_pic_order_cnt_lsb_minus4, delta_pic_order_always_zero_flag.
    pub seq_fields: u32,
    pub bit_depth_luma_minus8: u8,
    pub bit_depth_chroma_minus8: u8,
    pub num_ref_frames_in_pic_order_cnt_cycle: u8,
    pub offset_for_non_ref_pic: i32,
    pub offset_for_top_to_bottom_field: i32,
    pub offset_for_ref_frame: [i32; 256],
    pub frame_cropping_flag: u8,
    pub frame_crop_left_offset: u32,
    pub frame_crop_right_offset: u32,
    pub frame_crop_top_offset: u32,
    pub frame_crop_bottom_offset: u32,
    pub vui_parameters_present_flag: u8,
    /// Bit fields: aspect_ratio_info_present_flag, timing_info_present_flag, bitstream_restriction_flag, log2_max_mv_length_horizontal, log2_max_mv_length_vertical, fixed_frame_rate_flag, low_delay_hrd_flag, motion_vectors_over_pic_boundaries_flag, reserved.
    pub vui_fields: u32,
    pub aspect_ratio_idc: u8,
    pub sar_width: u32,
    pub sar_height: u32,
    pub num_units_in_tick: u32,
    pub time_scale: u32,
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAEncPictureParameterBufferH264 {
    pub CurrPic: VAPictureH264,
    pub ReferenceFrames: [VAPictureH264; 16],
    pub coded_buf: u32,
    pub pic_parameter_set_id: u8,
    pub seq_parameter_set_id: u8,
    pub last_picture: u8,
    pub frame_num: u16,
    pub pic_init_qp: u8,
    pub num_ref_idx_l0_active_minus1: u8,
    pub num_ref_idx_l1_active_minus1: u8,
    pub chroma_qp_index_offset: i8,
    pub second_chroma_qp_index_offset: i8,
    /// Bit fields: idr_pic_flag, reference_pic_flag, entropy_coding_mode_flag, weighted_pred_flag, weighted_bipred_idc, constrained_intra_pred_flag, transform_8x8_mode_flag, deblocking_filter_control_present_flag, redundant_pic_cnt_present_flag, pic_order_present_flag, pic_scaling_matrix_present_flag.
    pub pic_fields: u32,
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAEncSliceParameterBufferH264 {
    pub macroblock_address: u32,
    pub num_macroblocks: u32,
    pub macroblock_info: u32,
    pub slice_type: u8,
    pub pic_parameter_set_id: u8,
    pub idr_pic_id: u16,
    pub pic_order_cnt_lsb: u16,
    pub delta_pic_order_cnt_bottom: i32,
    pub delta_pic_order_cnt: [i32; 2],
    pub direct_spatial_mv_pred_flag: u8,
    pub num_ref_idx_active_override_flag: u8,
    pub num_ref_idx_l0_active_minus1: u8,
    pub num_ref_idx_l1_active_minus1: u8,
    pub RefPicList0: [VAPictureH264; 32],
    pub RefPicList1: [VAPictureH264; 32],
    pub luma_log2_weight_denom: u8,
    pub chroma_log2_weight_denom: u8,
    pub luma_weight_l0_flag: u8,
    pub luma_weight_l0: [i16; 32],
    pub luma_offset_l0: [i16; 32],
    pub chroma_weight_l0_flag: u8,
    pub chroma_weight_l0: [[i16; 2]; 32],
    pub chroma_offset_l0: [[i16; 2]; 32],
    pub luma_weight_l1_flag: u8,
    pub luma_weight_l1: [i16; 32],
    pub luma_offset_l1: [i16; 32],
    pub chroma_weight_l1_flag: u8,
    pub chroma_weight_l1: [[i16; 2]; 32],
    pub chroma_offset_l1: [[i16; 2]; 32],
    pub cabac_init_idc: u8,
    pub slice_qp_delta: i8,
    pub disable_deblocking_filter_idc: u8,
    pub slice_alpha_c0_offset_div2: i8,
    pub slice_beta_offset_div2: i8,
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAPictureHEVC {
    pub picture_id: u32,
    pub pic_order_cnt: i32,
    pub flags: u32,
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAEncSequenceParameterBufferHEVC {
    pub general_profile_idc: u8,
    pub general_level_idc: u8,
    pub general_tier_flag: u8,
    pub intra_period: u32,
    pub intra_idr_period: u32,
    pub ip_period: u32,
    pub bits_per_second: u32,
    pub pic_width_in_luma_samples: u16,
    pub pic_height_in_luma_samples: u16,
    /// Bit fields: chroma_format_idc, separate_colour_plane_flag, bit_depth_luma_minus8, bit_depth_chroma_minus8, scaling_list_enabled_flag, strong_intra_smoothing_enabled_flag, amp_enabled_flag, sample_adaptive_offset_enabled_flag, pcm_enabled_flag, pcm_loop_filter_disabled_flag, sps_temporal_mvp_enabled_flag, low_delay_seq, hierachical_flag, reserved_bits.
    pub seq_fields: u32,
    pub log2_min_luma_coding_block_size_minus3: u8,
    pub log2_diff_max_min_luma_coding_block_size: u8,
    pub log2_min_transform_block_size_minus2: u8,
    pub log2_diff_max_min_transform_block_size: u8,
    pub max_transform_hierarchy_depth_inter: u8,
    pub max_transform_hierarchy_depth_intra: u8,
    pub pcm_sample_bit_depth_luma_minus1: u32,
    pub pcm_sample_bit_depth_chroma_minus1: u32,
    pub log2_min_pcm_luma_coding_block_size_minus3: u32,
    pub log2_max_pcm_luma_coding_block_size_minus3: u32,
    pub vui_parameters_present_flag: u8,
    /// Bit fields: aspect_ratio_info_present_flag, neutral_chroma_indication_flag, field_seq_flag, vui_timing_info_present_flag, bitstream_restriction_flag, tiles_fixed_structure_flag, motion_vectors_over_pic_boundaries_flag, restricted_ref_pic_lists_flag, log2_max_mv_length_horizontal, log2_max_mv_length_vertical.
    pub vui_fields: u32,
    pub aspect_ratio_idc: u8,
    pub sar_width: u32,
    pub sar_height: u32,
    pub vui_num_units_in_tick: u32,
    pub vui_time_scale: u32,
    pub min_spatial_segmentation_idc: u16,
    pub max_bytes_per_pic_denom: u8,
    pub max_bits_per_min_cu_denom: u8,
    /// Bit fields: palette_mode_enabled_flag, reserved.
    pub scc_fields: u32,
    pub va_reserved: [u32; 7],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAEncPictureParameterBufferHEVC {
    pub decoded_curr_pic: VAPictureHEVC,
    pub reference_frames: [VAPictureHEVC; 15],
    pub coded_buf: u32,
    pub collocated_ref_pic_index: u8,
    pub last_picture: u8,
    pub pic_init_qp: u8,
    pub diff_cu_qp_delta_depth: u8,
    pub pps_cb_qp_offset: i8,
    pub pps_cr_qp_offset: i8,
    pub num_tile_columns_minus1: u8,
    pub num_tile_rows_minus1: u8,
    pub column_width_minus1: [u8; 19],
    pub row_height_minus1: [u8; 21],
    pub log2_parallel_merge_level_minus2: u8,
    pub ctu_max_bitsize_allowed: u8,
    pub num_ref_idx_l0_default_active_minus1: u8,
    pub num_ref_idx_l1_default_active_minus1: u8,
    pub slice_pic_parameter_set_id: u8,
    pub nal_unit_type: u8,
    /// Bit fields: idr_pic_flag, coding_type, reference_pic_flag, dependent_slice_segments_enabled_flag, sign_data_hiding_enabled_flag, constrained_intra_pred_flag, transform_skip_enabled_flag, cu_qp_delta_enabled_flag, weighted_pred_flag, weighted_bipred_flag, transquant_bypass_enabled_flag, tiles_enabled_flag, entropy_coding_sync_enabled_flag, loop_filter_across_tiles_enabled_flag, pps_loop_filter_across_slices_enabled_flag, scaling_list_data_present_flag, screen_content_flag, enable_gpu_weighted_prediction, no_output_of_prior_pics_flag, reserved.
    pub pic_fields: u32,
    pub hierarchical_level_plus1: u8,
    pub va_byte_reserved: u8,
    /// Bit fields: pps_curr_pic_ref_enabled_flag, reserved.
    pub scc_fields: u16,
    pub va_reserved: [u32; 15],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAEncSliceParameterBufferHEVC {
    pub slice_segment_address: u32,
    pub num_ctu_in_slice: u32,
    pub slice_type: u8,
    pub slice_pic_parameter_set_id: u8,
    pub num_ref_idx_l0_active_minus1: u8,
    pub num_ref_idx_l1_active_minus1: u8,
    pub ref_pic_list0: [VAPictureHEVC; 15],
    pub ref_pic_list1: [VAPictureHEVC; 15],
    pub luma_log2_weight_denom: u8,
    pub delta_chroma_log2_weight_denom: i8,
    pub delta_luma_weight_l0: [i8; 15],
    pub luma_offset_l0: [i8; 15],
    pub delta_chroma_weight_l0: [[i8; 2]; 15],
    pub chroma_offset_l0: [[i8; 2]; 15],
    pub delta_luma_weight_l1: [i8; 15],
    pub luma_offset_l1: [i8; 15],
    pub delta_chroma_weight_l1: [[i8; 2]; 15],
    pub chroma_offset_l1: [[i8; 2]; 15],
    pub max_num_merge_cand: u8,
    pub slice_qp_delta: i8,
    pub slice_cb_qp_offset: i8,
    pub slice_cr_qp_offset: i8,
    pub slice_beta_offset_div2: i8,
    pub slice_tc_offset_div2: i8,
    /// Bit fields: last_slice_of_pic_flag, dependent_slice_segment_flag, colour_plane_id, slice_temporal_mvp_enabled_flag, slice_sao_luma_flag, slice_sao_chroma_flag, num_ref_idx_active_override_flag, mvd_l1_zero_flag, cabac_init_flag, slice_deblocking_filter_disabled_flag, slice_loop_filter_across_slices_enabled_flag, collocated_from_l0_flag.
    pub slice_fields: u32,
    pub pred_weight_table_bit_offset: u32,
    pub pred_weight_table_bit_length: u32,
    pub va_reserved: [u32; 6],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VARectangle {
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAProcColorProperties {
    pub chroma_sample_location: u8,
    pub color_range: u8,
    pub colour_primaries: u8,
    pub transfer_characteristics: u8,
    pub matrix_coefficients: u8,
    pub reserved: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VABlendState {
    pub flags: u32,
    pub global_alpha: f32,
    pub min_luma: f32,
    pub max_luma: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VAProcPipelineParameterBuffer {
    pub surface: u32,
    pub surface_region: *const VARectangle,
    pub surface_color_standard: i32,
    pub output_region: *const VARectangle,
    pub output_background_color: u32,
    pub output_color_standard: i32,
    pub pipeline_flags: u32,
    pub filter_flags: u32,
    pub filters: *mut c_void,
    pub num_filters: u32,
    pub forward_references: *mut c_void,
    pub num_forward_references: u32,
    pub backward_references: *mut c_void,
    pub num_backward_references: u32,
    pub rotation_state: u32,
    pub blend_state: *const VABlendState,
    pub mirror_state: u32,
    pub additional_outputs: *mut c_void,
    pub num_additional_outputs: u32,
    pub input_surface_flag: u32,
    pub output_surface_flag: u32,
    pub input_color_properties: VAProcColorProperties,
    pub output_color_properties: VAProcColorProperties,
    pub processing_mode: i32,
    pub output_hdr_metadata: *mut c_void,
    pub va_reserved: [u32; 16],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) union VAConfigAttribValEncHEVCFeatures {
    /// Bit fields: separate_colour_planes, scaling_lists, amp, sao, pcm, temporal_mvp, strong_intra_smoothing, dependent_slices, sign_data_hiding, constrained_intra_pred, transform_skip, cu_qp_delta, weighted_prediction, transquant_bypass, deblocking_filter_disable, reserved.
    pub bits: u32,
    pub value: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) union VAConfigAttribValEncHEVCBlockSizes {
    /// Bit fields: log2_max_coding_tree_block_size_minus3, log2_min_coding_tree_block_size_minus3, log2_min_luma_coding_block_size_minus3, log2_max_luma_transform_block_size_minus2, log2_min_luma_transform_block_size_minus2, max_max_transform_hierarchy_depth_inter, min_max_transform_hierarchy_depth_inter, max_max_transform_hierarchy_depth_intra, min_max_transform_hierarchy_depth_intra, log2_max_pcm_coding_block_size_minus3, log2_min_pcm_coding_block_size_minus3, reserved.
    pub bits: u32,
    pub value: u32,
}

// Bit positions of C bit fields, probed from the headers.
#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod VAConfigAttribValEncHEVCBlockSizes_value {
    use super::Bits;
    pub(crate) const log2_max_coding_tree_block_size_minus3: Bits = Bits::new(0, 2);
    pub(crate) const log2_min_coding_tree_block_size_minus3: Bits = Bits::new(2, 2);
    pub(crate) const log2_min_luma_coding_block_size_minus3: Bits = Bits::new(4, 2);
    pub(crate) const log2_max_luma_transform_block_size_minus2: Bits = Bits::new(6, 2);
    pub(crate) const log2_min_luma_transform_block_size_minus2: Bits = Bits::new(8, 2);
    pub(crate) const max_max_transform_hierarchy_depth_inter: Bits = Bits::new(10, 2);
    pub(crate) const min_max_transform_hierarchy_depth_inter: Bits = Bits::new(12, 2);
    pub(crate) const max_max_transform_hierarchy_depth_intra: Bits = Bits::new(14, 2);
    pub(crate) const min_max_transform_hierarchy_depth_intra: Bits = Bits::new(16, 2);
    pub(crate) const log2_max_pcm_coding_block_size_minus3: Bits = Bits::new(18, 2);
    pub(crate) const log2_min_pcm_coding_block_size_minus3: Bits = Bits::new(20, 2);
    pub(crate) const reserved: Bits = Bits::new(22, 10);
}

#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod VAConfigAttribValEncHEVCFeatures_value {
    use super::Bits;
    pub(crate) const separate_colour_planes: Bits = Bits::new(0, 2);
    pub(crate) const scaling_lists: Bits = Bits::new(2, 2);
    pub(crate) const amp: Bits = Bits::new(4, 2);
    pub(crate) const sao: Bits = Bits::new(6, 2);
    pub(crate) const pcm: Bits = Bits::new(8, 2);
    pub(crate) const temporal_mvp: Bits = Bits::new(10, 2);
    pub(crate) const strong_intra_smoothing: Bits = Bits::new(12, 2);
    pub(crate) const dependent_slices: Bits = Bits::new(14, 2);
    pub(crate) const sign_data_hiding: Bits = Bits::new(16, 2);
    pub(crate) const constrained_intra_pred: Bits = Bits::new(18, 2);
    pub(crate) const transform_skip: Bits = Bits::new(20, 2);
    pub(crate) const cu_qp_delta: Bits = Bits::new(22, 2);
    pub(crate) const weighted_prediction: Bits = Bits::new(24, 2);
    pub(crate) const transquant_bypass: Bits = Bits::new(26, 2);
    pub(crate) const deblocking_filter_disable: Bits = Bits::new(28, 2);
    pub(crate) const reserved: Bits = Bits::new(30, 2);
}

#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod VAEncMiscParameterFrameRate_framerate_flags {
    use super::Bits;
    pub(crate) const temporal_id: Bits = Bits::new(0, 8);
    pub(crate) const reserved: Bits = Bits::new(8, 24);
}

#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod VAEncMiscParameterRateControl_rc_flags {
    use super::Bits;
    pub(crate) const reset: Bits = Bits::new(0, 1);
    pub(crate) const disable_frame_skip: Bits = Bits::new(1, 1);
    pub(crate) const disable_bit_stuffing: Bits = Bits::new(2, 1);
    pub(crate) const mb_rate_control: Bits = Bits::new(3, 4);
    pub(crate) const temporal_id: Bits = Bits::new(7, 8);
    pub(crate) const cfs_I_frames: Bits = Bits::new(15, 1);
    pub(crate) const enable_parallel_brc: Bits = Bits::new(16, 1);
    pub(crate) const enable_dynamic_scaling: Bits = Bits::new(17, 1);
    pub(crate) const frame_tolerance_mode: Bits = Bits::new(18, 2);
    pub(crate) const reserved: Bits = Bits::new(20, 12);
}

#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod VAEncPictureParameterBufferH264_pic_fields {
    use super::Bits;
    pub(crate) const idr_pic_flag: Bits = Bits::new(0, 1);
    pub(crate) const reference_pic_flag: Bits = Bits::new(1, 2);
    pub(crate) const entropy_coding_mode_flag: Bits = Bits::new(3, 1);
    pub(crate) const weighted_pred_flag: Bits = Bits::new(4, 1);
    pub(crate) const weighted_bipred_idc: Bits = Bits::new(5, 2);
    pub(crate) const constrained_intra_pred_flag: Bits = Bits::new(7, 1);
    pub(crate) const transform_8x8_mode_flag: Bits = Bits::new(8, 1);
    pub(crate) const deblocking_filter_control_present_flag: Bits = Bits::new(9, 1);
    pub(crate) const redundant_pic_cnt_present_flag: Bits = Bits::new(10, 1);
    pub(crate) const pic_order_present_flag: Bits = Bits::new(11, 1);
    pub(crate) const pic_scaling_matrix_present_flag: Bits = Bits::new(12, 1);
}

#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod VAEncPictureParameterBufferHEVC_pic_fields {
    use super::Bits;
    pub(crate) const idr_pic_flag: Bits = Bits::new(0, 1);
    pub(crate) const coding_type: Bits = Bits::new(1, 3);
    pub(crate) const reference_pic_flag: Bits = Bits::new(4, 1);
    pub(crate) const dependent_slice_segments_enabled_flag: Bits = Bits::new(5, 1);
    pub(crate) const sign_data_hiding_enabled_flag: Bits = Bits::new(6, 1);
    pub(crate) const constrained_intra_pred_flag: Bits = Bits::new(7, 1);
    pub(crate) const transform_skip_enabled_flag: Bits = Bits::new(8, 1);
    pub(crate) const cu_qp_delta_enabled_flag: Bits = Bits::new(9, 1);
    pub(crate) const weighted_pred_flag: Bits = Bits::new(10, 1);
    pub(crate) const weighted_bipred_flag: Bits = Bits::new(11, 1);
    pub(crate) const transquant_bypass_enabled_flag: Bits = Bits::new(12, 1);
    pub(crate) const tiles_enabled_flag: Bits = Bits::new(13, 1);
    pub(crate) const entropy_coding_sync_enabled_flag: Bits = Bits::new(14, 1);
    pub(crate) const loop_filter_across_tiles_enabled_flag: Bits = Bits::new(15, 1);
    pub(crate) const pps_loop_filter_across_slices_enabled_flag: Bits = Bits::new(16, 1);
    pub(crate) const scaling_list_data_present_flag: Bits = Bits::new(17, 1);
    pub(crate) const screen_content_flag: Bits = Bits::new(18, 1);
    pub(crate) const enable_gpu_weighted_prediction: Bits = Bits::new(19, 1);
    pub(crate) const no_output_of_prior_pics_flag: Bits = Bits::new(20, 1);
    pub(crate) const reserved: Bits = Bits::new(21, 11);
}

#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod VAEncPictureParameterBufferHEVC_scc_fields {
    use super::Bits;
    pub(crate) const pps_curr_pic_ref_enabled_flag: Bits = Bits::new(16, 1);
    pub(crate) const reserved: Bits = Bits::new(17, 15);
}

#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod VAEncSequenceParameterBufferH264_seq_fields {
    use super::Bits;
    pub(crate) const chroma_format_idc: Bits = Bits::new(0, 2);
    pub(crate) const frame_mbs_only_flag: Bits = Bits::new(2, 1);
    pub(crate) const mb_adaptive_frame_field_flag: Bits = Bits::new(3, 1);
    pub(crate) const seq_scaling_matrix_present_flag: Bits = Bits::new(4, 1);
    pub(crate) const direct_8x8_inference_flag: Bits = Bits::new(5, 1);
    pub(crate) const log2_max_frame_num_minus4: Bits = Bits::new(6, 4);
    pub(crate) const pic_order_cnt_type: Bits = Bits::new(10, 2);
    pub(crate) const log2_max_pic_order_cnt_lsb_minus4: Bits = Bits::new(12, 4);
    pub(crate) const delta_pic_order_always_zero_flag: Bits = Bits::new(16, 1);
}

#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod VAEncSequenceParameterBufferH264_vui_fields {
    use super::Bits;
    pub(crate) const aspect_ratio_info_present_flag: Bits = Bits::new(0, 1);
    pub(crate) const timing_info_present_flag: Bits = Bits::new(1, 1);
    pub(crate) const bitstream_restriction_flag: Bits = Bits::new(2, 1);
    pub(crate) const log2_max_mv_length_horizontal: Bits = Bits::new(3, 5);
    pub(crate) const log2_max_mv_length_vertical: Bits = Bits::new(8, 5);
    pub(crate) const fixed_frame_rate_flag: Bits = Bits::new(13, 1);
    pub(crate) const low_delay_hrd_flag: Bits = Bits::new(14, 1);
    pub(crate) const motion_vectors_over_pic_boundaries_flag: Bits = Bits::new(15, 1);
    pub(crate) const reserved: Bits = Bits::new(16, 16);
}

#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod VAEncSequenceParameterBufferHEVC_scc_fields {
    use super::Bits;
    pub(crate) const palette_mode_enabled_flag: Bits = Bits::new(0, 1);
    pub(crate) const reserved: Bits = Bits::new(1, 31);
}

#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod VAEncSequenceParameterBufferHEVC_seq_fields {
    use super::Bits;
    pub(crate) const chroma_format_idc: Bits = Bits::new(0, 2);
    pub(crate) const separate_colour_plane_flag: Bits = Bits::new(2, 1);
    pub(crate) const bit_depth_luma_minus8: Bits = Bits::new(3, 3);
    pub(crate) const bit_depth_chroma_minus8: Bits = Bits::new(6, 3);
    pub(crate) const scaling_list_enabled_flag: Bits = Bits::new(9, 1);
    pub(crate) const strong_intra_smoothing_enabled_flag: Bits = Bits::new(10, 1);
    pub(crate) const amp_enabled_flag: Bits = Bits::new(11, 1);
    pub(crate) const sample_adaptive_offset_enabled_flag: Bits = Bits::new(12, 1);
    pub(crate) const pcm_enabled_flag: Bits = Bits::new(13, 1);
    pub(crate) const pcm_loop_filter_disabled_flag: Bits = Bits::new(14, 1);
    pub(crate) const sps_temporal_mvp_enabled_flag: Bits = Bits::new(15, 1);
    pub(crate) const low_delay_seq: Bits = Bits::new(16, 1);
    pub(crate) const hierachical_flag: Bits = Bits::new(17, 1);
    pub(crate) const reserved_bits: Bits = Bits::new(18, 14);
}

#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod VAEncSequenceParameterBufferHEVC_vui_fields {
    use super::Bits;
    pub(crate) const aspect_ratio_info_present_flag: Bits = Bits::new(0, 1);
    pub(crate) const neutral_chroma_indication_flag: Bits = Bits::new(1, 1);
    pub(crate) const field_seq_flag: Bits = Bits::new(2, 1);
    pub(crate) const vui_timing_info_present_flag: Bits = Bits::new(3, 1);
    pub(crate) const bitstream_restriction_flag: Bits = Bits::new(4, 1);
    pub(crate) const tiles_fixed_structure_flag: Bits = Bits::new(5, 1);
    pub(crate) const motion_vectors_over_pic_boundaries_flag: Bits = Bits::new(6, 1);
    pub(crate) const restricted_ref_pic_lists_flag: Bits = Bits::new(7, 1);
    pub(crate) const log2_max_mv_length_horizontal: Bits = Bits::new(8, 5);
    pub(crate) const log2_max_mv_length_vertical: Bits = Bits::new(13, 5);
}

#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod VAEncSliceParameterBufferHEVC_slice_fields {
    use super::Bits;
    pub(crate) const last_slice_of_pic_flag: Bits = Bits::new(0, 1);
    pub(crate) const dependent_slice_segment_flag: Bits = Bits::new(1, 1);
    pub(crate) const colour_plane_id: Bits = Bits::new(2, 2);
    pub(crate) const slice_temporal_mvp_enabled_flag: Bits = Bits::new(4, 1);
    pub(crate) const slice_sao_luma_flag: Bits = Bits::new(5, 1);
    pub(crate) const slice_sao_chroma_flag: Bits = Bits::new(6, 1);
    pub(crate) const num_ref_idx_active_override_flag: Bits = Bits::new(7, 1);
    pub(crate) const mvd_l1_zero_flag: Bits = Bits::new(8, 1);
    pub(crate) const cabac_init_flag: Bits = Bits::new(9, 1);
    pub(crate) const slice_deblocking_filter_disabled_flag: Bits = Bits::new(10, 2);
    pub(crate) const slice_loop_filter_across_slices_enabled_flag: Bits = Bits::new(12, 1);
    pub(crate) const collocated_from_l0_flag: Bits = Bits::new(13, 1);
}

// Sizes and field offsets of the C structs, as probed from the real headers on both
// x86_64 and aarch64 (the numbers are identical on the two).
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
const _: () = {
    use core::mem::{align_of, offset_of, size_of};
    assert!(size_of::<VAConfigAttrib>() == 8);
    assert!(align_of::<VAConfigAttrib>() == 4);
    assert!(offset_of!(VAConfigAttrib, r#type) == 0);
    assert!(offset_of!(VAConfigAttrib, value) == 4);
    assert!(size_of::<VASurfaceAttrib>() == 24);
    assert!(align_of::<VASurfaceAttrib>() == 8);
    assert!(offset_of!(VASurfaceAttrib, r#type) == 0);
    assert!(offset_of!(VASurfaceAttrib, flags) == 4);
    assert!(offset_of!(VASurfaceAttrib, value) == 8);
    assert!(size_of::<VADRMPRIMEObject>() == 16);
    assert!(align_of::<VADRMPRIMEObject>() == 8);
    assert!(offset_of!(VADRMPRIMEObject, fd) == 0);
    assert!(offset_of!(VADRMPRIMEObject, size) == 4);
    assert!(offset_of!(VADRMPRIMEObject, drm_format_modifier) == 8);
    assert!(size_of::<VADRMPRIMELayer>() == 56);
    assert!(align_of::<VADRMPRIMELayer>() == 4);
    assert!(offset_of!(VADRMPRIMELayer, drm_format) == 0);
    assert!(offset_of!(VADRMPRIMELayer, num_planes) == 4);
    assert!(offset_of!(VADRMPRIMELayer, object_index) == 8);
    assert!(offset_of!(VADRMPRIMELayer, offset) == 24);
    assert!(offset_of!(VADRMPRIMELayer, pitch) == 40);
    assert!(size_of::<VADRMPRIMESurfaceDescriptor>() == 312);
    assert!(align_of::<VADRMPRIMESurfaceDescriptor>() == 8);
    assert!(offset_of!(VADRMPRIMESurfaceDescriptor, fourcc) == 0);
    assert!(offset_of!(VADRMPRIMESurfaceDescriptor, width) == 4);
    assert!(offset_of!(VADRMPRIMESurfaceDescriptor, height) == 8);
    assert!(offset_of!(VADRMPRIMESurfaceDescriptor, num_objects) == 12);
    assert!(offset_of!(VADRMPRIMESurfaceDescriptor, objects) == 16);
    assert!(offset_of!(VADRMPRIMESurfaceDescriptor, num_layers) == 80);
    assert!(offset_of!(VADRMPRIMESurfaceDescriptor, layers) == 84);
    assert!(size_of::<VAImageFormat>() == 48);
    assert!(align_of::<VAImageFormat>() == 4);
    assert!(offset_of!(VAImageFormat, fourcc) == 0);
    assert!(offset_of!(VAImageFormat, byte_order) == 4);
    assert!(offset_of!(VAImageFormat, bits_per_pixel) == 8);
    assert!(offset_of!(VAImageFormat, depth) == 12);
    assert!(offset_of!(VAImageFormat, red_mask) == 16);
    assert!(offset_of!(VAImageFormat, green_mask) == 20);
    assert!(offset_of!(VAImageFormat, blue_mask) == 24);
    assert!(offset_of!(VAImageFormat, alpha_mask) == 28);
    assert!(offset_of!(VAImageFormat, va_reserved) == 32);
    assert!(size_of::<VAImage>() == 120);
    assert!(align_of::<VAImage>() == 4);
    assert!(offset_of!(VAImage, image_id) == 0);
    assert!(offset_of!(VAImage, format) == 4);
    assert!(offset_of!(VAImage, buf) == 52);
    assert!(offset_of!(VAImage, width) == 56);
    assert!(offset_of!(VAImage, height) == 58);
    assert!(offset_of!(VAImage, data_size) == 60);
    assert!(offset_of!(VAImage, num_planes) == 64);
    assert!(offset_of!(VAImage, pitches) == 68);
    assert!(offset_of!(VAImage, offsets) == 80);
    assert!(offset_of!(VAImage, num_palette_entries) == 92);
    assert!(offset_of!(VAImage, entry_bytes) == 96);
    assert!(offset_of!(VAImage, component_order) == 100);
    assert!(offset_of!(VAImage, va_reserved) == 104);
    assert!(size_of::<VACodedBufferSegment>() == 48);
    assert!(align_of::<VACodedBufferSegment>() == 8);
    assert!(offset_of!(VACodedBufferSegment, size) == 0);
    assert!(offset_of!(VACodedBufferSegment, bit_offset) == 4);
    assert!(offset_of!(VACodedBufferSegment, status) == 8);
    assert!(offset_of!(VACodedBufferSegment, reserved) == 12);
    assert!(offset_of!(VACodedBufferSegment, buf) == 16);
    assert!(offset_of!(VACodedBufferSegment, next) == 24);
    assert!(offset_of!(VACodedBufferSegment, va_reserved) == 32);
    assert!(size_of::<VAEncPackedHeaderParameterBuffer>() == 28);
    assert!(align_of::<VAEncPackedHeaderParameterBuffer>() == 4);
    assert!(offset_of!(VAEncPackedHeaderParameterBuffer, r#type) == 0);
    assert!(offset_of!(VAEncPackedHeaderParameterBuffer, bit_length) == 4);
    assert!(offset_of!(VAEncPackedHeaderParameterBuffer, has_emulation_bytes) == 8);
    assert!(offset_of!(VAEncPackedHeaderParameterBuffer, va_reserved) == 12);
    assert!(size_of::<VAEncMiscParameterRateControl>() == 60);
    assert!(align_of::<VAEncMiscParameterRateControl>() == 4);
    assert!(offset_of!(VAEncMiscParameterRateControl, bits_per_second) == 0);
    assert!(offset_of!(VAEncMiscParameterRateControl, target_percentage) == 4);
    assert!(offset_of!(VAEncMiscParameterRateControl, window_size) == 8);
    assert!(offset_of!(VAEncMiscParameterRateControl, initial_qp) == 12);
    assert!(offset_of!(VAEncMiscParameterRateControl, min_qp) == 16);
    assert!(offset_of!(VAEncMiscParameterRateControl, basic_unit_size) == 20);
    assert!(offset_of!(VAEncMiscParameterRateControl, rc_flags) == 24);
    assert!(offset_of!(VAEncMiscParameterRateControl, ICQ_quality_factor) == 28);
    assert!(offset_of!(VAEncMiscParameterRateControl, max_qp) == 32);
    assert!(offset_of!(VAEncMiscParameterRateControl, quality_factor) == 36);
    assert!(offset_of!(VAEncMiscParameterRateControl, target_frame_size) == 40);
    assert!(offset_of!(VAEncMiscParameterRateControl, va_reserved) == 44);
    assert!(size_of::<VAEncMiscParameterHRD>() == 24);
    assert!(align_of::<VAEncMiscParameterHRD>() == 4);
    assert!(offset_of!(VAEncMiscParameterHRD, initial_buffer_fullness) == 0);
    assert!(offset_of!(VAEncMiscParameterHRD, buffer_size) == 4);
    assert!(offset_of!(VAEncMiscParameterHRD, va_reserved) == 8);
    assert!(size_of::<VAEncMiscParameterFrameRate>() == 24);
    assert!(align_of::<VAEncMiscParameterFrameRate>() == 4);
    assert!(offset_of!(VAEncMiscParameterFrameRate, framerate) == 0);
    assert!(offset_of!(VAEncMiscParameterFrameRate, framerate_flags) == 4);
    assert!(offset_of!(VAEncMiscParameterFrameRate, va_reserved) == 8);
    assert!(size_of::<VAEncMiscParameterBufferQualityLevel>() == 20);
    assert!(align_of::<VAEncMiscParameterBufferQualityLevel>() == 4);
    assert!(offset_of!(VAEncMiscParameterBufferQualityLevel, quality_level) == 0);
    assert!(offset_of!(VAEncMiscParameterBufferQualityLevel, va_reserved) == 4);
    assert!(size_of::<VAPictureH264>() == 36);
    assert!(align_of::<VAPictureH264>() == 4);
    assert!(offset_of!(VAPictureH264, picture_id) == 0);
    assert!(offset_of!(VAPictureH264, frame_idx) == 4);
    assert!(offset_of!(VAPictureH264, flags) == 8);
    assert!(offset_of!(VAPictureH264, TopFieldOrderCnt) == 12);
    assert!(offset_of!(VAPictureH264, BottomFieldOrderCnt) == 16);
    assert!(offset_of!(VAPictureH264, va_reserved) == 20);
    assert!(size_of::<VAEncSequenceParameterBufferH264>() == 1132);
    assert!(align_of::<VAEncSequenceParameterBufferH264>() == 4);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, seq_parameter_set_id) == 0);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, level_idc) == 1);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, intra_period) == 4);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, intra_idr_period) == 8);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, ip_period) == 12);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, bits_per_second) == 16);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, max_num_ref_frames) == 20);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, picture_width_in_mbs) == 24);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, picture_height_in_mbs) == 26);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, seq_fields) == 28);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, bit_depth_luma_minus8) == 32);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, bit_depth_chroma_minus8) == 33);
    assert!(
        offset_of!(
            VAEncSequenceParameterBufferH264,
            num_ref_frames_in_pic_order_cnt_cycle
        ) == 34
    );
    assert!(offset_of!(VAEncSequenceParameterBufferH264, offset_for_non_ref_pic) == 36);
    assert!(
        offset_of!(
            VAEncSequenceParameterBufferH264,
            offset_for_top_to_bottom_field
        ) == 40
    );
    assert!(offset_of!(VAEncSequenceParameterBufferH264, offset_for_ref_frame) == 44);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, frame_cropping_flag) == 1068);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, frame_crop_left_offset) == 1072);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, frame_crop_right_offset) == 1076);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, frame_crop_top_offset) == 1080);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, frame_crop_bottom_offset) == 1084);
    assert!(
        offset_of!(
            VAEncSequenceParameterBufferH264,
            vui_parameters_present_flag
        ) == 1088
    );
    assert!(offset_of!(VAEncSequenceParameterBufferH264, vui_fields) == 1092);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, aspect_ratio_idc) == 1096);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, sar_width) == 1100);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, sar_height) == 1104);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, num_units_in_tick) == 1108);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, time_scale) == 1112);
    assert!(offset_of!(VAEncSequenceParameterBufferH264, va_reserved) == 1116);
    assert!(size_of::<VAEncPictureParameterBufferH264>() == 648);
    assert!(align_of::<VAEncPictureParameterBufferH264>() == 4);
    assert!(offset_of!(VAEncPictureParameterBufferH264, CurrPic) == 0);
    assert!(offset_of!(VAEncPictureParameterBufferH264, ReferenceFrames) == 36);
    assert!(offset_of!(VAEncPictureParameterBufferH264, coded_buf) == 612);
    assert!(offset_of!(VAEncPictureParameterBufferH264, pic_parameter_set_id) == 616);
    assert!(offset_of!(VAEncPictureParameterBufferH264, seq_parameter_set_id) == 617);
    assert!(offset_of!(VAEncPictureParameterBufferH264, last_picture) == 618);
    assert!(offset_of!(VAEncPictureParameterBufferH264, frame_num) == 620);
    assert!(offset_of!(VAEncPictureParameterBufferH264, pic_init_qp) == 622);
    assert!(
        offset_of!(
            VAEncPictureParameterBufferH264,
            num_ref_idx_l0_active_minus1
        ) == 623
    );
    assert!(
        offset_of!(
            VAEncPictureParameterBufferH264,
            num_ref_idx_l1_active_minus1
        ) == 624
    );
    assert!(offset_of!(VAEncPictureParameterBufferH264, chroma_qp_index_offset) == 625);
    assert!(
        offset_of!(
            VAEncPictureParameterBufferH264,
            second_chroma_qp_index_offset
        ) == 626
    );
    assert!(offset_of!(VAEncPictureParameterBufferH264, pic_fields) == 628);
    assert!(offset_of!(VAEncPictureParameterBufferH264, va_reserved) == 632);
    assert!(size_of::<VAEncSliceParameterBufferH264>() == 3140);
    assert!(align_of::<VAEncSliceParameterBufferH264>() == 4);
    assert!(offset_of!(VAEncSliceParameterBufferH264, macroblock_address) == 0);
    assert!(offset_of!(VAEncSliceParameterBufferH264, num_macroblocks) == 4);
    assert!(offset_of!(VAEncSliceParameterBufferH264, macroblock_info) == 8);
    assert!(offset_of!(VAEncSliceParameterBufferH264, slice_type) == 12);
    assert!(offset_of!(VAEncSliceParameterBufferH264, pic_parameter_set_id) == 13);
    assert!(offset_of!(VAEncSliceParameterBufferH264, idr_pic_id) == 14);
    assert!(offset_of!(VAEncSliceParameterBufferH264, pic_order_cnt_lsb) == 16);
    assert!(offset_of!(VAEncSliceParameterBufferH264, delta_pic_order_cnt_bottom) == 20);
    assert!(offset_of!(VAEncSliceParameterBufferH264, delta_pic_order_cnt) == 24);
    assert!(offset_of!(VAEncSliceParameterBufferH264, direct_spatial_mv_pred_flag) == 32);
    assert!(
        offset_of!(
            VAEncSliceParameterBufferH264,
            num_ref_idx_active_override_flag
        ) == 33
    );
    assert!(offset_of!(VAEncSliceParameterBufferH264, num_ref_idx_l0_active_minus1) == 34);
    assert!(offset_of!(VAEncSliceParameterBufferH264, num_ref_idx_l1_active_minus1) == 35);
    assert!(offset_of!(VAEncSliceParameterBufferH264, RefPicList0) == 36);
    assert!(offset_of!(VAEncSliceParameterBufferH264, RefPicList1) == 1188);
    assert!(offset_of!(VAEncSliceParameterBufferH264, luma_log2_weight_denom) == 2340);
    assert!(offset_of!(VAEncSliceParameterBufferH264, chroma_log2_weight_denom) == 2341);
    assert!(offset_of!(VAEncSliceParameterBufferH264, luma_weight_l0_flag) == 2342);
    assert!(offset_of!(VAEncSliceParameterBufferH264, luma_weight_l0) == 2344);
    assert!(offset_of!(VAEncSliceParameterBufferH264, luma_offset_l0) == 2408);
    assert!(offset_of!(VAEncSliceParameterBufferH264, chroma_weight_l0_flag) == 2472);
    assert!(offset_of!(VAEncSliceParameterBufferH264, chroma_weight_l0) == 2474);
    assert!(offset_of!(VAEncSliceParameterBufferH264, chroma_offset_l0) == 2602);
    assert!(offset_of!(VAEncSliceParameterBufferH264, luma_weight_l1_flag) == 2730);
    assert!(offset_of!(VAEncSliceParameterBufferH264, luma_weight_l1) == 2732);
    assert!(offset_of!(VAEncSliceParameterBufferH264, luma_offset_l1) == 2796);
    assert!(offset_of!(VAEncSliceParameterBufferH264, chroma_weight_l1_flag) == 2860);
    assert!(offset_of!(VAEncSliceParameterBufferH264, chroma_weight_l1) == 2862);
    assert!(offset_of!(VAEncSliceParameterBufferH264, chroma_offset_l1) == 2990);
    assert!(offset_of!(VAEncSliceParameterBufferH264, cabac_init_idc) == 3118);
    assert!(offset_of!(VAEncSliceParameterBufferH264, slice_qp_delta) == 3119);
    assert!(offset_of!(VAEncSliceParameterBufferH264, disable_deblocking_filter_idc) == 3120);
    assert!(offset_of!(VAEncSliceParameterBufferH264, slice_alpha_c0_offset_div2) == 3121);
    assert!(offset_of!(VAEncSliceParameterBufferH264, slice_beta_offset_div2) == 3122);
    assert!(offset_of!(VAEncSliceParameterBufferH264, va_reserved) == 3124);
    assert!(size_of::<VAPictureHEVC>() == 28);
    assert!(align_of::<VAPictureHEVC>() == 4);
    assert!(offset_of!(VAPictureHEVC, picture_id) == 0);
    assert!(offset_of!(VAPictureHEVC, pic_order_cnt) == 4);
    assert!(offset_of!(VAPictureHEVC, flags) == 8);
    assert!(offset_of!(VAPictureHEVC, va_reserved) == 12);
    assert!(size_of::<VAEncSequenceParameterBufferHEVC>() == 116);
    assert!(align_of::<VAEncSequenceParameterBufferHEVC>() == 4);
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, general_profile_idc) == 0);
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, general_level_idc) == 1);
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, general_tier_flag) == 2);
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, intra_period) == 4);
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, intra_idr_period) == 8);
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, ip_period) == 12);
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, bits_per_second) == 16);
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, pic_width_in_luma_samples) == 20);
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, pic_height_in_luma_samples) == 22);
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, seq_fields) == 24);
    assert!(
        offset_of!(
            VAEncSequenceParameterBufferHEVC,
            log2_min_luma_coding_block_size_minus3
        ) == 28
    );
    assert!(
        offset_of!(
            VAEncSequenceParameterBufferHEVC,
            log2_diff_max_min_luma_coding_block_size
        ) == 29
    );
    assert!(
        offset_of!(
            VAEncSequenceParameterBufferHEVC,
            log2_min_transform_block_size_minus2
        ) == 30
    );
    assert!(
        offset_of!(
            VAEncSequenceParameterBufferHEVC,
            log2_diff_max_min_transform_block_size
        ) == 31
    );
    assert!(
        offset_of!(
            VAEncSequenceParameterBufferHEVC,
            max_transform_hierarchy_depth_inter
        ) == 32
    );
    assert!(
        offset_of!(
            VAEncSequenceParameterBufferHEVC,
            max_transform_hierarchy_depth_intra
        ) == 33
    );
    assert!(
        offset_of!(
            VAEncSequenceParameterBufferHEVC,
            pcm_sample_bit_depth_luma_minus1
        ) == 36
    );
    assert!(
        offset_of!(
            VAEncSequenceParameterBufferHEVC,
            pcm_sample_bit_depth_chroma_minus1
        ) == 40
    );
    assert!(
        offset_of!(
            VAEncSequenceParameterBufferHEVC,
            log2_min_pcm_luma_coding_block_size_minus3
        ) == 44
    );
    assert!(
        offset_of!(
            VAEncSequenceParameterBufferHEVC,
            log2_max_pcm_luma_coding_block_size_minus3
        ) == 48
    );
    assert!(
        offset_of!(
            VAEncSequenceParameterBufferHEVC,
            vui_parameters_present_flag
        ) == 52
    );
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, vui_fields) == 56);
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, aspect_ratio_idc) == 60);
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, sar_width) == 64);
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, sar_height) == 68);
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, vui_num_units_in_tick) == 72);
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, vui_time_scale) == 76);
    assert!(
        offset_of!(
            VAEncSequenceParameterBufferHEVC,
            min_spatial_segmentation_idc
        ) == 80
    );
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, max_bytes_per_pic_denom) == 82);
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, max_bits_per_min_cu_denom) == 83);
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, scc_fields) == 84);
    assert!(offset_of!(VAEncSequenceParameterBufferHEVC, va_reserved) == 88);
    assert!(size_of::<VAEncPictureParameterBufferHEVC>() == 576);
    assert!(align_of::<VAEncPictureParameterBufferHEVC>() == 4);
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, decoded_curr_pic) == 0);
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, reference_frames) == 28);
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, coded_buf) == 448);
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, collocated_ref_pic_index) == 452);
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, last_picture) == 453);
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, pic_init_qp) == 454);
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, diff_cu_qp_delta_depth) == 455);
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, pps_cb_qp_offset) == 456);
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, pps_cr_qp_offset) == 457);
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, num_tile_columns_minus1) == 458);
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, num_tile_rows_minus1) == 459);
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, column_width_minus1) == 460);
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, row_height_minus1) == 479);
    assert!(
        offset_of!(
            VAEncPictureParameterBufferHEVC,
            log2_parallel_merge_level_minus2
        ) == 500
    );
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, ctu_max_bitsize_allowed) == 501);
    assert!(
        offset_of!(
            VAEncPictureParameterBufferHEVC,
            num_ref_idx_l0_default_active_minus1
        ) == 502
    );
    assert!(
        offset_of!(
            VAEncPictureParameterBufferHEVC,
            num_ref_idx_l1_default_active_minus1
        ) == 503
    );
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, slice_pic_parameter_set_id) == 504);
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, nal_unit_type) == 505);
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, pic_fields) == 508);
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, hierarchical_level_plus1) == 512);
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, va_byte_reserved) == 513);
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, scc_fields) == 514);
    assert!(offset_of!(VAEncPictureParameterBufferHEVC, va_reserved) == 516);
    assert!(size_of::<VAEncSliceParameterBufferHEVC>() == 1076);
    assert!(align_of::<VAEncSliceParameterBufferHEVC>() == 4);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, slice_segment_address) == 0);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, num_ctu_in_slice) == 4);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, slice_type) == 8);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, slice_pic_parameter_set_id) == 9);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, num_ref_idx_l0_active_minus1) == 10);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, num_ref_idx_l1_active_minus1) == 11);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, ref_pic_list0) == 12);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, ref_pic_list1) == 432);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, luma_log2_weight_denom) == 852);
    assert!(
        offset_of!(
            VAEncSliceParameterBufferHEVC,
            delta_chroma_log2_weight_denom
        ) == 853
    );
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, delta_luma_weight_l0) == 854);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, luma_offset_l0) == 869);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, delta_chroma_weight_l0) == 884);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, chroma_offset_l0) == 914);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, delta_luma_weight_l1) == 944);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, luma_offset_l1) == 959);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, delta_chroma_weight_l1) == 974);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, chroma_offset_l1) == 1004);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, max_num_merge_cand) == 1034);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, slice_qp_delta) == 1035);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, slice_cb_qp_offset) == 1036);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, slice_cr_qp_offset) == 1037);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, slice_beta_offset_div2) == 1038);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, slice_tc_offset_div2) == 1039);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, slice_fields) == 1040);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, pred_weight_table_bit_offset) == 1044);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, pred_weight_table_bit_length) == 1048);
    assert!(offset_of!(VAEncSliceParameterBufferHEVC, va_reserved) == 1052);
    assert!(size_of::<VARectangle>() == 8);
    assert!(align_of::<VARectangle>() == 2);
    assert!(offset_of!(VARectangle, x) == 0);
    assert!(offset_of!(VARectangle, y) == 2);
    assert!(offset_of!(VARectangle, width) == 4);
    assert!(offset_of!(VARectangle, height) == 6);
    assert!(size_of::<VAProcColorProperties>() == 8);
    assert!(align_of::<VAProcColorProperties>() == 1);
    assert!(offset_of!(VAProcColorProperties, chroma_sample_location) == 0);
    assert!(offset_of!(VAProcColorProperties, color_range) == 1);
    assert!(offset_of!(VAProcColorProperties, colour_primaries) == 2);
    assert!(offset_of!(VAProcColorProperties, transfer_characteristics) == 3);
    assert!(offset_of!(VAProcColorProperties, matrix_coefficients) == 4);
    assert!(offset_of!(VAProcColorProperties, reserved) == 5);
    assert!(size_of::<VABlendState>() == 16);
    assert!(align_of::<VABlendState>() == 4);
    assert!(offset_of!(VABlendState, flags) == 0);
    assert!(offset_of!(VABlendState, global_alpha) == 4);
    assert!(offset_of!(VABlendState, min_luma) == 8);
    assert!(offset_of!(VABlendState, max_luma) == 12);
    assert!(size_of::<VAProcPipelineParameterBuffer>() == 224);
    assert!(align_of::<VAProcPipelineParameterBuffer>() == 8);
    assert!(offset_of!(VAProcPipelineParameterBuffer, surface) == 0);
    assert!(offset_of!(VAProcPipelineParameterBuffer, surface_region) == 8);
    assert!(offset_of!(VAProcPipelineParameterBuffer, surface_color_standard) == 16);
    assert!(offset_of!(VAProcPipelineParameterBuffer, output_region) == 24);
    assert!(offset_of!(VAProcPipelineParameterBuffer, output_background_color) == 32);
    assert!(offset_of!(VAProcPipelineParameterBuffer, output_color_standard) == 36);
    assert!(offset_of!(VAProcPipelineParameterBuffer, pipeline_flags) == 40);
    assert!(offset_of!(VAProcPipelineParameterBuffer, filter_flags) == 44);
    assert!(offset_of!(VAProcPipelineParameterBuffer, filters) == 48);
    assert!(offset_of!(VAProcPipelineParameterBuffer, num_filters) == 56);
    assert!(offset_of!(VAProcPipelineParameterBuffer, forward_references) == 64);
    assert!(offset_of!(VAProcPipelineParameterBuffer, num_forward_references) == 72);
    assert!(offset_of!(VAProcPipelineParameterBuffer, backward_references) == 80);
    assert!(offset_of!(VAProcPipelineParameterBuffer, num_backward_references) == 88);
    assert!(offset_of!(VAProcPipelineParameterBuffer, rotation_state) == 92);
    assert!(offset_of!(VAProcPipelineParameterBuffer, blend_state) == 96);
    assert!(offset_of!(VAProcPipelineParameterBuffer, mirror_state) == 104);
    assert!(offset_of!(VAProcPipelineParameterBuffer, additional_outputs) == 112);
    assert!(offset_of!(VAProcPipelineParameterBuffer, num_additional_outputs) == 120);
    assert!(offset_of!(VAProcPipelineParameterBuffer, input_surface_flag) == 124);
    assert!(offset_of!(VAProcPipelineParameterBuffer, output_surface_flag) == 128);
    assert!(offset_of!(VAProcPipelineParameterBuffer, input_color_properties) == 132);
    assert!(offset_of!(VAProcPipelineParameterBuffer, output_color_properties) == 140);
    assert!(offset_of!(VAProcPipelineParameterBuffer, processing_mode) == 148);
    assert!(offset_of!(VAProcPipelineParameterBuffer, output_hdr_metadata) == 152);
    assert!(offset_of!(VAProcPipelineParameterBuffer, va_reserved) == 160);
    assert!(size_of::<VAGenericValue>() == 16 && align_of::<VAGenericValue>() == 8);
    assert!(offset_of!(VAGenericValue, value) == 8);
    // VAEncMiscParameterBuffer is a 4-byte type followed by the parameter struct.
    assert!(offset_of!(VAMisc<VAEncMiscParameterRateControl>, param) == 4);
    assert!(size_of::<VAMisc<VAEncMiscParameterRateControl>>() == 4 + 60);
    assert!(size_of::<VAMisc<VAEncMiscParameterHRD>>() == 4 + 24);
    assert!(size_of::<VAMisc<VAEncMiscParameterFrameRate>>() == 4 + 24);
    assert!(size_of::<VAMisc<VAEncMiscParameterBufferQualityLevel>>() == 4 + 20);
};
