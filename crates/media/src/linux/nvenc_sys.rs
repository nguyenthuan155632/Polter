//! C types and constants of the NVIDIA Video Codec SDK 12.0 encode API (NVENC) and the few CUDA
//! driver API calls it needs.
//!
//! The structs are generated from nv-codec-headers n12.0.16.1 (SDK 12.0); their sizes,
//! alignments and field offsets are checked at compile time below against numbers probed from
//! those headers on x86_64 and aarch64. Nothing here is specific to Linux.

#![allow(
    clippy::upper_case_acronyms,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code
)]

use core::ffi::{c_char, c_int, c_uint, c_void};

pub(crate) use super::gpu::Bits;

pub(crate) type NVENCSTATUS = i32;
pub(crate) type CUresult = i32;
pub(crate) type CUdevice = c_int;
pub(crate) type CUcontext = *mut c_void;
pub(crate) type CUdeviceptr = u64;

pub(crate) const CUDA_SUCCESS: CUresult = 0;

pub(crate) const NVENCAPI_MAJOR_VERSION: u32 = 12;
pub(crate) const NVENCAPI_MINOR_VERSION: u32 = 0;
pub(crate) const NVENCAPI_VERSION: u32 = 12;
pub(crate) const NV_ENC_CAPS_PARAM_VER: u32 = 0x7001000c;
pub(crate) const NV_ENC_CREATE_BITSTREAM_BUFFER_VER: u32 = 0x7001000c;
pub(crate) const NV_ENC_RC_PARAMS_VER: u32 = 0x7001000c;
pub(crate) const NV_ENC_CONFIG_VER: u32 = 0xf008000c;
pub(crate) const NV_ENC_INITIALIZE_PARAMS_VER: u32 = 0xf005000c;
pub(crate) const NV_ENC_RECONFIGURE_PARAMS_VER: u32 = 0xf001000c;
pub(crate) const NV_ENC_PRESET_CONFIG_VER: u32 = 0xf004000c;
pub(crate) const NV_ENC_PIC_PARAMS_VER: u32 = 0xf006000c;
pub(crate) const NV_ENC_LOCK_BITSTREAM_VER: u32 = 0x7002000c;
pub(crate) const NV_ENC_MAP_INPUT_RESOURCE_VER: u32 = 0x7004000c;
pub(crate) const NV_ENC_REGISTER_RESOURCE_VER: u32 = 0x7004000c;
pub(crate) const NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER: u32 = 0x7001000c;
pub(crate) const NV_ENCODE_API_FUNCTION_LIST_VER: u32 = 0x7002000c;
pub(crate) const NV_ENC_CAPS_WIDTH_MAX: i32 = 16;
pub(crate) const NV_ENC_CAPS_HEIGHT_MAX: i32 = 17;
pub(crate) const NV_ENC_CAPS_SUPPORT_YUV444_ENCODE: i32 = 33;
pub(crate) const NV_ENC_CAPS_SUPPORT_10BIT_ENCODE: i32 = 39;
pub(crate) const NV_ENC_ERR_INVALID_VERSION: i32 = 15;
pub(crate) const NVENC_INFINITE_GOPLENGTH: u32 = 0xffffffff;
pub(crate) const NV_ENC_LEVEL_AUTOSELECT: u32 = 0;
pub(crate) const NV_ENC_SUCCESS: i32 = 0;
pub(crate) const NV_ENC_ERR_NEED_MORE_INPUT: i32 = 17;
pub(crate) const NV_ENC_BUFFER_FORMAT_NV12: u32 = 0x1;
pub(crate) const NV_ENC_BUFFER_FORMAT_YUV444_10BIT: u32 = 0x100000;
pub(crate) const NV_ENC_BUFFER_FORMAT_ARGB: u32 = 0x1000000;
pub(crate) const NV_ENC_PARAMS_RC_CBR: i32 = 2;
pub(crate) const NV_ENC_PIC_FLAG_FORCEIDR: u32 = 2;
pub(crate) const NV_ENC_PIC_FLAG_OUTPUT_SPSPPS: u32 = 4;
pub(crate) const NV_ENC_PIC_STRUCT_FRAME: i32 = 1;
pub(crate) const NV_ENC_PIC_TYPE_IDR: i32 = 3;
pub(crate) const NV_ENC_PIC_TYPE_I: i32 = 2;
pub(crate) const NV_ENC_PARAMS_FRAME_FIELD_MODE_FRAME: i32 = 1;
pub(crate) const NV_ENC_TUNING_INFO_LOW_LATENCY: i32 = 2;
pub(crate) const NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY: i32 = 3;
pub(crate) const NV_ENC_MULTI_PASS_DISABLED: i32 = 0;
pub(crate) const NV_ENC_DEVICE_TYPE_CUDA: i32 = 1;
pub(crate) const NV_ENC_INPUT_RESOURCE_TYPE_CUDADEVICEPTR: i32 = 1;
pub(crate) const NV_ENC_INPUT_IMAGE: i32 = 0;
pub(crate) const NV_ENC_H264_ENTROPY_CODING_MODE_CABAC: i32 = 1;
pub(crate) const NV_ENC_H264_ENTROPY_CODING_MODE_CAVLC: i32 = 2;
pub(crate) const NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED: i32 = 5;
pub(crate) const NV_ENC_VUI_COLOR_PRIMARIES_BT709: i32 = 1;
pub(crate) const NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709: i32 = 1;
pub(crate) const NV_ENC_VUI_MATRIX_COEFFS_BT709: i32 = 1;
pub(crate) const NV_ENC_H264_ADAPTIVE_TRANSFORM_DISABLE: i32 = 1;
pub(crate) const NV_ENC_HEVC_CUSIZE_AUTOSELECT: i32 = 0;
pub(crate) const CU_MEMORYTYPE_HOST: i32 = 1;
pub(crate) const CU_MEMORYTYPE_DEVICE: i32 = 2;
pub(crate) const CU_MEMORYTYPE_ARRAY: i32 = 3;
/// `CU_GRAPHICS_REGISTER_FLAGS_READ_ONLY`: CUDA only reads the registered GL texture.
pub(crate) const CU_GRAPHICS_REGISTER_FLAGS_READ_ONLY: c_uint = 1;
pub(crate) const NV_ENC_CODEC_H264_GUID: GUID = GUID {
    Data1: 0x6bc82762,
    Data2: 0x4e63,
    Data3: 0x4ca4,
    Data4: [0xaa, 0x85, 0x1e, 0x50, 0xf3, 0x21, 0xf6, 0xbf],
};
pub(crate) const NV_ENC_CODEC_HEVC_GUID: GUID = GUID {
    Data1: 0x790cdc88,
    Data2: 0x4522,
    Data3: 0x4d7b,
    Data4: [0x94, 0x25, 0xbd, 0xa9, 0x97, 0x5f, 0x76, 0x03],
};
pub(crate) const NV_ENC_H264_PROFILE_BASELINE_GUID: GUID = GUID {
    Data1: 0x0727bcaa,
    Data2: 0x78c4,
    Data3: 0x4c83,
    Data4: [0x8c, 0x2f, 0xef, 0x3d, 0xff, 0x26, 0x7c, 0x6a],
};
pub(crate) const NV_ENC_H264_PROFILE_MAIN_GUID: GUID = GUID {
    Data1: 0x60b5c1d4,
    Data2: 0x67fe,
    Data3: 0x4790,
    Data4: [0x94, 0xd5, 0xc4, 0x72, 0x6d, 0x7b, 0x6e, 0x6d],
};
pub(crate) const NV_ENC_H264_PROFILE_HIGH_GUID: GUID = GUID {
    Data1: 0xe7cbc309,
    Data2: 0x4f7a,
    Data3: 0x4b89,
    Data4: [0xaf, 0x2a, 0xd5, 0x37, 0xc9, 0x2b, 0xe3, 0x10],
};
pub(crate) const NV_ENC_H264_PROFILE_CONSTRAINED_HIGH_GUID: GUID = GUID {
    Data1: 0xaec1bd87,
    Data2: 0xe85b,
    Data3: 0x48f2,
    Data4: [0x84, 0xc3, 0x98, 0xbc, 0xa6, 0x28, 0x50, 0x72],
};
pub(crate) const NV_ENC_HEVC_PROFILE_MAIN_GUID: GUID = GUID {
    Data1: 0xb514c39a,
    Data2: 0xb55b,
    Data3: 0x40fa,
    Data4: [0x87, 0x8f, 0xf1, 0x25, 0x3b, 0x4d, 0xfd, 0xec],
};
/// HEVC Main 4:4:4 and Main 4:4:4 10 (format range extensions).
pub(crate) const NV_ENC_HEVC_PROFILE_FREXT_GUID: GUID = GUID {
    Data1: 0x51ec32b5,
    Data2: 0x1b4c,
    Data3: 0x453c,
    Data4: [0x9c, 0xbd, 0xb6, 0x16, 0xbd, 0x62, 0x13, 0x41],
};
pub(crate) const NV_ENC_PRESET_P1_GUID: GUID = GUID {
    Data1: 0xfc0a8d3e,
    Data2: 0x45f8,
    Data3: 0x4cf8,
    Data4: [0x80, 0xc7, 0x29, 0x88, 0x71, 0x59, 0x0e, 0xbf],
};
pub(crate) const NV_ENC_PRESET_P2_GUID: GUID = GUID {
    Data1: 0xf581cfb8,
    Data2: 0x88d6,
    Data3: 0x4381,
    Data4: [0x93, 0xf0, 0xdf, 0x13, 0xf9, 0xc2, 0x7d, 0xab],
};
pub(crate) const NV_ENC_PRESET_P3_GUID: GUID = GUID {
    Data1: 0x36850110,
    Data2: 0x3a07,
    Data3: 0x441f,
    Data4: [0x94, 0xd5, 0x36, 0x70, 0x63, 0x1f, 0x91, 0xf6],
};
pub(crate) const NV_ENC_PRESET_P4_GUID: GUID = GUID {
    Data1: 0x90a7b826,
    Data2: 0xdf06,
    Data3: 0x4862,
    Data4: [0xb9, 0xd2, 0xcd, 0x6d, 0x73, 0xa0, 0x86, 0x81],
};

/// `GUID` as the encode API defines it.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct GUID {
    pub Data1: u32,
    pub Data2: u16,
    pub Data3: u16,
    pub Data4: [u8; 8],
}

/// `NV_ENC_CODEC_CONFIG`: the codec-specific part of `NV_ENC_CONFIG`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) union NV_ENC_CODEC_CONFIG {
    pub h264Config: NV_ENC_CONFIG_H264,
    pub hevcConfig: NV_ENC_CONFIG_HEVC,
    pub reserved: [u32; 320],
}

/// `NV_ENC_CODEC_PIC_PARAMS`: per-picture codec parameters, left zero.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NV_ENC_CODEC_PIC_PARAMS {
    pub opaque: [u64; 194],
}

/// `NV_ENC_CAPS_PARAM`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NV_ENC_CAPS_PARAM {
    pub version: u32,
    pub capsToQuery: i32,
    pub reserved: [u32; 62],
}

/// `CUDA_MEMCPY2D`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct CUDA_MEMCPY2D {
    pub srcXInBytes: usize,
    pub srcY: usize,
    pub srcMemoryType: i32,
    pub srcHost: *const c_void,
    pub srcDevice: CUdeviceptr,
    pub srcArray: *mut c_void,
    pub srcPitch: usize,
    pub dstXInBytes: usize,
    pub dstY: usize,
    pub dstMemoryType: i32,
    pub dstHost: *mut c_void,
    pub dstDevice: CUdeviceptr,
    pub dstArray: *mut c_void,
    pub dstPitch: usize,
    pub WidthInBytes: usize,
    pub Height: usize,
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
const _: () = {
    use core::mem::{align_of, offset_of, size_of};
    assert!(size_of::<GUID>() == 16 && align_of::<GUID>() == 4);
    assert!(size_of::<NV_ENC_CODEC_CONFIG>() == 1792 && align_of::<NV_ENC_CODEC_CONFIG>() == 8);
    assert!(size_of::<NV_ENC_CODEC_PIC_PARAMS>() == 1552);
    assert!(align_of::<NV_ENC_CODEC_PIC_PARAMS>() == 8);
    assert!(size_of::<NV_ENC_CAPS_PARAM>() == 256 && align_of::<NV_ENC_CAPS_PARAM>() == 4);
    assert!(offset_of!(NV_ENC_CAPS_PARAM, capsToQuery) == 4);
    assert!(size_of::<CUDA_MEMCPY2D>() == 128 && align_of::<CUDA_MEMCPY2D>() == 8);
    assert!(offset_of!(CUDA_MEMCPY2D, srcMemoryType) == 16);
    assert!(offset_of!(CUDA_MEMCPY2D, srcHost) == 24);
    assert!(offset_of!(CUDA_MEMCPY2D, srcDevice) == 32);
    assert!(offset_of!(CUDA_MEMCPY2D, srcPitch) == 48);
    assert!(offset_of!(CUDA_MEMCPY2D, dstMemoryType) == 72);
    assert!(offset_of!(CUDA_MEMCPY2D, dstHost) == 80);
    assert!(offset_of!(CUDA_MEMCPY2D, dstDevice) == 88);
    assert!(offset_of!(CUDA_MEMCPY2D, dstPitch) == 104);
    assert!(offset_of!(CUDA_MEMCPY2D, WidthInBytes) == 112);
    assert!(offset_of!(CUDA_MEMCPY2D, Height) == 120);
};

// CUDA driver API entry points (libcuda.so.1 / nvcuda.dll).
pub(crate) type FnCuInit = unsafe extern "C" fn(c_uint) -> CUresult;
pub(crate) type FnCuDeviceGetCount = unsafe extern "C" fn(*mut c_int) -> CUresult;
pub(crate) type FnCuDeviceGet = unsafe extern "C" fn(*mut CUdevice, c_int) -> CUresult;
pub(crate) type FnCuDeviceGetName = unsafe extern "C" fn(*mut c_char, c_int, CUdevice) -> CUresult;
pub(crate) type FnCuCtxCreate = unsafe extern "C" fn(*mut CUcontext, c_uint, CUdevice) -> CUresult;
pub(crate) type FnCuCtxDestroy = unsafe extern "C" fn(CUcontext) -> CUresult;
pub(crate) type FnCuCtxPushCurrent = unsafe extern "C" fn(CUcontext) -> CUresult;
pub(crate) type FnCuCtxPopCurrent = unsafe extern "C" fn(*mut CUcontext) -> CUresult;
pub(crate) type FnCuMemAllocPitch =
    unsafe extern "C" fn(*mut CUdeviceptr, *mut usize, usize, usize, c_uint) -> CUresult;
pub(crate) type FnCuMemFree = unsafe extern "C" fn(CUdeviceptr) -> CUresult;
pub(crate) type FnCuMemcpy2D = unsafe extern "C" fn(*const CUDA_MEMCPY2D) -> CUresult;

// CUDA and OpenGL interoperability (libcuda.so.1), for the DMA-BUF route on Linux.
pub(crate) type CUgraphicsResource = *mut c_void;
pub(crate) type CUarray = *mut c_void;
pub(crate) type CUstream = *mut c_void;
pub(crate) type FnCuGraphicsGLRegisterImage =
    unsafe extern "C" fn(*mut CUgraphicsResource, c_uint, c_uint, c_uint) -> CUresult;
pub(crate) type FnCuGraphicsUnregisterResource =
    unsafe extern "C" fn(CUgraphicsResource) -> CUresult;
pub(crate) type FnCuGraphicsMapResources =
    unsafe extern "C" fn(c_uint, *mut CUgraphicsResource, CUstream) -> CUresult;
pub(crate) type FnCuGraphicsSubResourceGetMappedArray =
    unsafe extern "C" fn(*mut CUarray, CUgraphicsResource, c_uint, c_uint) -> CUresult;

// Encode API entry points (libnvidia-encode.so.1 / nvEncodeAPI64.dll).
pub(crate) type FnNvEncodeAPIGetMaxSupportedVersion = unsafe extern "C" fn(*mut u32) -> NVENCSTATUS;
pub(crate) type FnNvEncodeAPICreateInstance =
    unsafe extern "C" fn(*mut NV_ENCODE_API_FUNCTION_LIST) -> NVENCSTATUS;

/// A function table slot this code never calls.
pub(crate) type Unused = unsafe extern "C" fn();
pub(crate) type PNVENCOPENENCODESESSION = Unused;
pub(crate) type PNVENCGETENCODEPRESETCOUNT = Unused;
pub(crate) type PNVENCGETENCODEPRESETGUIDS = Unused;
pub(crate) type PNVENCGETINPUTFORMATCOUNT = Unused;
pub(crate) type PNVENCGETINPUTFORMATS = Unused;
pub(crate) type PNVENCGETENCODEPRESETCONFIG = Unused;
pub(crate) type PNVENCCREATEINPUTBUFFER = Unused;
pub(crate) type PNVENCDESTROYINPUTBUFFER = Unused;
pub(crate) type PNVENCLOCKINPUTBUFFER = Unused;
pub(crate) type PNVENCUNLOCKINPUTBUFFER = Unused;
pub(crate) type PNVENCGETENCODESTATS = Unused;
pub(crate) type PNVENCGETSEQUENCEPARAMS = Unused;
pub(crate) type PNVENCREGISTERASYNCEVENT = Unused;
pub(crate) type PNVENCUNREGISTERASYNCEVENT = Unused;
pub(crate) type PNVENCINVALIDATEREFFRAMES = Unused;
pub(crate) type PNVENCCREATEMVBUFFER = Unused;
pub(crate) type PNVENCDESTROYMVBUFFER = Unused;
pub(crate) type PNVENCRUNMOTIONESTIMATIONONLY = Unused;
pub(crate) type PNVENCSETIOCUDASTREAMS = Unused;
pub(crate) type PNVENCGETSEQUENCEPARAMEX = Unused;
pub(crate) type PNVENCGETENCODECAPS =
    unsafe extern "C" fn(*mut c_void, GUID, *mut NV_ENC_CAPS_PARAM, *mut c_int) -> NVENCSTATUS;
pub(crate) type PNVENCGETENCODEGUIDCOUNT =
    unsafe extern "C" fn(*mut c_void, *mut u32) -> NVENCSTATUS;
pub(crate) type PNVENCGETENCODEGUIDS =
    unsafe extern "C" fn(*mut c_void, *mut GUID, u32, *mut u32) -> NVENCSTATUS;
pub(crate) type PNVENCGETENCODEPRESETCONFIGEX =
    unsafe extern "C" fn(*mut c_void, GUID, GUID, i32, *mut NV_ENC_PRESET_CONFIG) -> NVENCSTATUS;
pub(crate) type PNVENCINITIALIZEENCODER =
    unsafe extern "C" fn(*mut c_void, *mut NV_ENC_INITIALIZE_PARAMS) -> NVENCSTATUS;
pub(crate) type PNVENCCREATEBITSTREAMBUFFER =
    unsafe extern "C" fn(*mut c_void, *mut NV_ENC_CREATE_BITSTREAM_BUFFER) -> NVENCSTATUS;
pub(crate) type PNVENCDESTROYBITSTREAMBUFFER =
    unsafe extern "C" fn(*mut c_void, *mut c_void) -> NVENCSTATUS;
pub(crate) type PNVENCENCODEPICTURE =
    unsafe extern "C" fn(*mut c_void, *mut NV_ENC_PIC_PARAMS) -> NVENCSTATUS;
pub(crate) type PNVENCLOCKBITSTREAM =
    unsafe extern "C" fn(*mut c_void, *mut NV_ENC_LOCK_BITSTREAM) -> NVENCSTATUS;
pub(crate) type PNVENCUNLOCKBITSTREAM =
    unsafe extern "C" fn(*mut c_void, *mut c_void) -> NVENCSTATUS;
pub(crate) type PNVENCMAPINPUTRESOURCE =
    unsafe extern "C" fn(*mut c_void, *mut NV_ENC_MAP_INPUT_RESOURCE) -> NVENCSTATUS;
pub(crate) type PNVENCUNMAPINPUTRESOURCE =
    unsafe extern "C" fn(*mut c_void, *mut c_void) -> NVENCSTATUS;
pub(crate) type PNVENCDESTROYENCODER = unsafe extern "C" fn(*mut c_void) -> NVENCSTATUS;
pub(crate) type PNVENCOPENENCODESESSIONEX = unsafe extern "C" fn(
    *mut NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS,
    *mut *mut c_void,
) -> NVENCSTATUS;
pub(crate) type PNVENCREGISTERRESOURCE =
    unsafe extern "C" fn(*mut c_void, *mut NV_ENC_REGISTER_RESOURCE) -> NVENCSTATUS;
pub(crate) type PNVENCUNREGISTERRESOURCE =
    unsafe extern "C" fn(*mut c_void, *mut c_void) -> NVENCSTATUS;
pub(crate) type PNVENCRECONFIGUREENCODER =
    unsafe extern "C" fn(*mut c_void, *mut NV_ENC_RECONFIGURE_PARAMS) -> NVENCSTATUS;
pub(crate) type PNVENCGETLASTERROR = unsafe extern "C" fn(*mut c_void) -> *const c_char;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NV_ENC_QP {
    pub qpInterP: u32,
    pub qpInterB: u32,
    pub qpIntra: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NV_ENC_RC_PARAMS {
    pub version: u32,
    pub rateControlMode: i32,
    pub constQP: NV_ENC_QP,
    pub averageBitRate: u32,
    pub maxBitRate: u32,
    pub vbvBufferSize: u32,
    pub vbvInitialDelay: u32,
    /// Bit fields: enableMinQP, enableMaxQP, enableInitialRCQP, enableAQ, reservedBitField1, enableLookahead, disableIadapt, disableBadapt, enableTemporalAQ, zeroReorderDelay, enableNonRefP, strictGOPTarget, aqStrength, reservedBitFields.
    pub bitfields0: u32,
    pub minQP: NV_ENC_QP,
    pub maxQP: NV_ENC_QP,
    pub initialRCQP: NV_ENC_QP,
    pub temporallayerIdxMask: u32,
    pub temporalLayerQP: [u8; 8],
    pub targetQuality: u8,
    pub targetQualityLSB: u8,
    pub lookaheadDepth: u16,
    pub lowDelayKeyFrameScale: u8,
    pub yDcQPIndexOffset: i8,
    pub uDcQPIndexOffset: i8,
    pub vDcQPIndexOffset: i8,
    pub qpMapMode: i32,
    pub multiPass: i32,
    pub alphaLayerBitrateRatio: u32,
    pub cbQPIndexOffset: i8,
    pub crQPIndexOffset: i8,
    pub reserved2: u16,
    pub reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NV_ENC_CONFIG_H264_VUI_PARAMETERS {
    pub overscanInfoPresentFlag: u32,
    pub overscanInfo: u32,
    pub videoSignalTypePresentFlag: u32,
    pub videoFormat: i32,
    pub videoFullRangeFlag: u32,
    pub colourDescriptionPresentFlag: u32,
    pub colourPrimaries: i32,
    pub transferCharacteristics: i32,
    pub colourMatrix: i32,
    pub chromaSampleLocationFlag: u32,
    pub chromaSampleLocationTop: u32,
    pub chromaSampleLocationBot: u32,
    pub bitstreamRestrictionFlag: u32,
    pub timingInfoPresentFlag: u32,
    pub numUnitInTicks: u32,
    pub timeScale: u32,
    pub reserved: [u32; 12],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NV_ENC_CONFIG_H264 {
    /// Bit fields: enableTemporalSVC, enableStereoMVC, hierarchicalPFrames, hierarchicalBFrames, outputBufferingPeriodSEI, outputPictureTimingSEI, outputAUD, disableSPSPPS, outputFramePackingSEI, outputRecoveryPointSEI, enableIntraRefresh, enableConstrainedEncoding, repeatSPSPPS, enableVFR, enableLTR, qpPrimeYZeroTransformBypassFlag, useConstrainedIntraPred, enableFillerDataInsertion, disableSVCPrefixNalu, enableScalabilityInfoSEI, singleSliceIntraRefresh, enableTimeCode, reservedBitFields.
    pub bitfields0: u32,
    pub level: u32,
    pub idrPeriod: u32,
    pub separateColourPlaneFlag: u32,
    pub disableDeblockingFilterIDC: u32,
    pub numTemporalLayers: u32,
    pub spsId: u32,
    pub ppsId: u32,
    pub adaptiveTransformMode: i32,
    pub fmoMode: i32,
    pub bdirectMode: i32,
    pub entropyCodingMode: i32,
    pub stereoMode: i32,
    pub intraRefreshPeriod: u32,
    pub intraRefreshCnt: u32,
    pub maxNumRefFrames: u32,
    pub sliceMode: u32,
    pub sliceModeData: u32,
    pub h264VUIParameters: NV_ENC_CONFIG_H264_VUI_PARAMETERS,
    pub ltrNumFrames: u32,
    pub ltrTrustMode: u32,
    pub chromaFormatIDC: u32,
    pub maxTemporalLayers: u32,
    pub useBFramesAsRef: i32,
    pub numRefL0: i32,
    pub numRefL1: i32,
    pub reserved1: [u32; 267],
    pub reserved2: [*mut c_void; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NV_ENC_CONFIG_HEVC {
    pub level: u32,
    pub tier: u32,
    pub minCUSize: i32,
    pub maxCUSize: i32,
    /// Bit fields: useConstrainedIntraPred, disableDeblockAcrossSliceBoundary, outputBufferingPeriodSEI, outputPictureTimingSEI, outputAUD, enableLTR, disableSPSPPS, repeatSPSPPS, enableIntraRefresh, chromaFormatIDC, pixelBitDepthMinus8, enableFillerDataInsertion, enableConstrainedEncoding, enableAlphaLayerEncoding, singleSliceIntraRefresh, outputRecoveryPointSEI, outputTimeCodeSEI, reserved.
    pub bitfields0: u32,
    pub idrPeriod: u32,
    pub intraRefreshPeriod: u32,
    pub intraRefreshCnt: u32,
    pub maxNumRefFramesInDPB: u32,
    pub ltrNumFrames: u32,
    pub vpsId: u32,
    pub spsId: u32,
    pub ppsId: u32,
    pub sliceMode: u32,
    pub sliceModeData: u32,
    pub maxTemporalLayersMinus1: u32,
    pub hevcVUIParameters: NV_ENC_CONFIG_H264_VUI_PARAMETERS,
    pub ltrTrustMode: u32,
    pub useBFramesAsRef: i32,
    pub numRefL0: i32,
    pub numRefL1: i32,
    pub reserved1: [u32; 214],
    pub reserved2: [*mut c_void; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NV_ENC_CONFIG {
    pub version: u32,
    pub profileGUID: GUID,
    pub gopLength: u32,
    pub frameIntervalP: i32,
    pub monoChromeEncoding: u32,
    pub frameFieldMode: i32,
    pub mvPrecision: i32,
    pub rcParams: NV_ENC_RC_PARAMS,
    pub encodeCodecConfig: NV_ENC_CODEC_CONFIG,
    pub reserved: [u32; 278],
    pub reserved2: [*mut c_void; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NV_ENCODE_API_FUNCTION_LIST {
    pub version: u32,
    pub reserved: u32,
    pub nvEncOpenEncodeSession: Option<PNVENCOPENENCODESESSION>,
    pub nvEncGetEncodeGUIDCount: Option<PNVENCGETENCODEGUIDCOUNT>,
    pub nvEncGetEncodeProfileGUIDCount: Option<PNVENCGETENCODEPRESETCOUNT>,
    pub nvEncGetEncodeProfileGUIDs: Option<PNVENCGETENCODEPRESETGUIDS>,
    pub nvEncGetEncodeGUIDs: Option<PNVENCGETENCODEGUIDS>,
    pub nvEncGetInputFormatCount: Option<PNVENCGETINPUTFORMATCOUNT>,
    pub nvEncGetInputFormats: Option<PNVENCGETINPUTFORMATS>,
    pub nvEncGetEncodeCaps: Option<PNVENCGETENCODECAPS>,
    pub nvEncGetEncodePresetCount: Option<PNVENCGETENCODEPRESETCOUNT>,
    pub nvEncGetEncodePresetGUIDs: Option<PNVENCGETENCODEPRESETGUIDS>,
    pub nvEncGetEncodePresetConfig: Option<PNVENCGETENCODEPRESETCONFIG>,
    pub nvEncInitializeEncoder: Option<PNVENCINITIALIZEENCODER>,
    pub nvEncCreateInputBuffer: Option<PNVENCCREATEINPUTBUFFER>,
    pub nvEncDestroyInputBuffer: Option<PNVENCDESTROYINPUTBUFFER>,
    pub nvEncCreateBitstreamBuffer: Option<PNVENCCREATEBITSTREAMBUFFER>,
    pub nvEncDestroyBitstreamBuffer: Option<PNVENCDESTROYBITSTREAMBUFFER>,
    pub nvEncEncodePicture: Option<PNVENCENCODEPICTURE>,
    pub nvEncLockBitstream: Option<PNVENCLOCKBITSTREAM>,
    pub nvEncUnlockBitstream: Option<PNVENCUNLOCKBITSTREAM>,
    pub nvEncLockInputBuffer: Option<PNVENCLOCKINPUTBUFFER>,
    pub nvEncUnlockInputBuffer: Option<PNVENCUNLOCKINPUTBUFFER>,
    pub nvEncGetEncodeStats: Option<PNVENCGETENCODESTATS>,
    pub nvEncGetSequenceParams: Option<PNVENCGETSEQUENCEPARAMS>,
    pub nvEncRegisterAsyncEvent: Option<PNVENCREGISTERASYNCEVENT>,
    pub nvEncUnregisterAsyncEvent: Option<PNVENCUNREGISTERASYNCEVENT>,
    pub nvEncMapInputResource: Option<PNVENCMAPINPUTRESOURCE>,
    pub nvEncUnmapInputResource: Option<PNVENCUNMAPINPUTRESOURCE>,
    pub nvEncDestroyEncoder: Option<PNVENCDESTROYENCODER>,
    pub nvEncInvalidateRefFrames: Option<PNVENCINVALIDATEREFFRAMES>,
    pub nvEncOpenEncodeSessionEx: Option<PNVENCOPENENCODESESSIONEX>,
    pub nvEncRegisterResource: Option<PNVENCREGISTERRESOURCE>,
    pub nvEncUnregisterResource: Option<PNVENCUNREGISTERRESOURCE>,
    pub nvEncReconfigureEncoder: Option<PNVENCRECONFIGUREENCODER>,
    pub reserved1: *mut c_void,
    pub nvEncCreateMVBuffer: Option<PNVENCCREATEMVBUFFER>,
    pub nvEncDestroyMVBuffer: Option<PNVENCDESTROYMVBUFFER>,
    pub nvEncRunMotionEstimationOnly: Option<PNVENCRUNMOTIONESTIMATIONONLY>,
    pub nvEncGetLastErrorString: Option<PNVENCGETLASTERROR>,
    pub nvEncSetIOCudaStreams: Option<PNVENCSETIOCUDASTREAMS>,
    pub nvEncGetEncodePresetConfigEx: Option<PNVENCGETENCODEPRESETCONFIGEX>,
    pub nvEncGetSequenceParamEx: Option<PNVENCGETSEQUENCEPARAMEX>,
    pub reserved2: [*mut c_void; 277],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NVENC_EXTERNAL_ME_HINT_COUNTS_PER_BLOCKTYPE {
    /// Bit fields: numCandsPerBlk16x16, numCandsPerBlk16x8, numCandsPerBlk8x16, numCandsPerBlk8x8, numCandsPerSb, reserved.
    pub bitfields0: u32,
    pub reserved1: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NV_ENC_INITIALIZE_PARAMS {
    pub version: u32,
    pub encodeGUID: GUID,
    pub presetGUID: GUID,
    pub encodeWidth: u32,
    pub encodeHeight: u32,
    pub darWidth: u32,
    pub darHeight: u32,
    pub frameRateNum: u32,
    pub frameRateDen: u32,
    pub enableEncodeAsync: u32,
    pub enablePTD: u32,
    /// Bit fields: reportSliceOffsets, enableSubFrameWrite, enableExternalMEHints, enableMEOnlyMode, enableWeightedPrediction, enableOutputInVidmem, reservedBitFields.
    pub bitfields0: u32,
    pub privDataSize: u32,
    pub privData: *mut c_void,
    pub encodeConfig: *mut NV_ENC_CONFIG,
    pub maxEncodeWidth: u32,
    pub maxEncodeHeight: u32,
    pub maxMEHintCountsPerBlock: [NVENC_EXTERNAL_ME_HINT_COUNTS_PER_BLOCKTYPE; 2],
    pub tuningInfo: i32,
    pub bufferFormat: i32,
    pub reserved: [u32; 287],
    pub reserved2: [*mut c_void; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NV_ENC_RECONFIGURE_PARAMS {
    pub version: u32,
    pub reInitEncodeParams: NV_ENC_INITIALIZE_PARAMS,
    /// Bit fields: resetEncoder, forceIDR, reserved.
    pub bitfields0: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NV_ENC_PRESET_CONFIG {
    pub version: u32,
    pub presetCfg: NV_ENC_CONFIG,
    pub reserved1: [u32; 255],
    pub reserved2: [*mut c_void; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NV_ENC_PIC_PARAMS {
    pub version: u32,
    pub inputWidth: u32,
    pub inputHeight: u32,
    pub inputPitch: u32,
    pub encodePicFlags: u32,
    pub frameIdx: u32,
    pub inputTimeStamp: u64,
    pub inputDuration: u64,
    pub inputBuffer: *mut c_void,
    pub outputBitstream: *mut c_void,
    pub completionEvent: *mut c_void,
    pub bufferFmt: i32,
    pub pictureStruct: i32,
    pub pictureType: i32,
    pub codecPicParams: NV_ENC_CODEC_PIC_PARAMS,
    pub meHintCountsPerBlock: [NVENC_EXTERNAL_ME_HINT_COUNTS_PER_BLOCKTYPE; 2],
    pub meExternalHints: *mut c_void,
    pub reserved1: [u32; 6],
    pub reserved2: [*mut c_void; 2],
    pub qpDeltaMap: *mut c_void,
    pub qpDeltaMapSize: u32,
    pub reservedBitFields: u32,
    pub meHintRefPicDist: [u16; 2],
    pub alphaBuffer: *mut c_void,
    pub meExternalSbHints: *mut c_void,
    pub meSbHintsCount: u32,
    pub reserved3: [u32; 285],
    pub reserved4: [*mut c_void; 58],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NV_ENC_LOCK_BITSTREAM {
    pub version: u32,
    /// Bit fields: doNotWait, ltrFrame, getRCStats, reservedBitFields.
    pub bitfields0: u32,
    pub outputBitstream: *mut c_void,
    pub sliceOffsets: *mut c_void,
    pub frameIdx: u32,
    pub hwEncodeStatus: u32,
    pub numSlices: u32,
    pub bitstreamSizeInBytes: u32,
    pub outputTimeStamp: u64,
    pub outputDuration: u64,
    pub bitstreamBufferPtr: *mut c_void,
    pub pictureType: i32,
    pub pictureStruct: i32,
    pub frameAvgQP: u32,
    pub frameSatd: u32,
    pub ltrFrameIdx: u32,
    pub ltrFrameBitmap: u32,
    pub temporalId: u32,
    pub reserved: [u32; 12],
    pub intraMBCount: u32,
    pub interMBCount: u32,
    pub averageMVX: i32,
    pub averageMVY: i32,
    pub alphaLayerSizeInBytes: u32,
    pub reserved1: [u32; 218],
    pub reserved2: [*mut c_void; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NV_ENC_MAP_INPUT_RESOURCE {
    pub version: u32,
    pub subResourceIndex: u32,
    pub inputResource: *mut c_void,
    pub registeredResource: *mut c_void,
    pub mappedResource: *mut c_void,
    pub mappedBufferFmt: i32,
    pub reserved1: [u32; 251],
    pub reserved2: [*mut c_void; 63],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NV_ENC_REGISTER_RESOURCE {
    pub version: u32,
    pub resourceType: i32,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub subResourceIndex: u32,
    pub resourceToRegister: *mut c_void,
    pub registeredResource: *mut c_void,
    pub bufferFormat: i32,
    pub bufferUsage: i32,
    pub pInputFencePoint: *mut c_void,
    pub reserved1: [u32; 247],
    pub reserved2: [*mut c_void; 61],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NV_ENC_CREATE_BITSTREAM_BUFFER {
    pub version: u32,
    pub size: u32,
    pub memoryHeap: i32,
    pub reserved: u32,
    pub bitstreamBuffer: *mut c_void,
    pub bitstreamBufferPtr: *mut c_void,
    pub reserved1: [u32; 58],
    pub reserved2: [*mut c_void; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS {
    pub version: u32,
    pub deviceType: i32,
    pub device: *mut c_void,
    pub reserved: *mut c_void,
    pub apiVersion: u32,
    pub reserved1: [u32; 253],
    pub reserved2: [*mut c_void; 64],
}

// Bit positions of C bit fields, probed from the headers.
#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod NVENC_EXTERNAL_ME_HINT_COUNTS_PER_BLOCKTYPE_bitfields0 {
    use super::Bits;
    pub(crate) const numCandsPerBlk16x16: Bits = Bits::new(0, 4);
    pub(crate) const numCandsPerBlk16x8: Bits = Bits::new(4, 4);
    pub(crate) const numCandsPerBlk8x16: Bits = Bits::new(8, 4);
    pub(crate) const numCandsPerBlk8x8: Bits = Bits::new(12, 4);
    pub(crate) const numCandsPerSb: Bits = Bits::new(16, 8);
    pub(crate) const reserved: Bits = Bits::new(24, 8);
}

#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod NV_ENC_CONFIG_H264_bitfields0 {
    use super::Bits;
    pub(crate) const enableTemporalSVC: Bits = Bits::new(0, 1);
    pub(crate) const enableStereoMVC: Bits = Bits::new(1, 1);
    pub(crate) const hierarchicalPFrames: Bits = Bits::new(2, 1);
    pub(crate) const hierarchicalBFrames: Bits = Bits::new(3, 1);
    pub(crate) const outputBufferingPeriodSEI: Bits = Bits::new(4, 1);
    pub(crate) const outputPictureTimingSEI: Bits = Bits::new(5, 1);
    pub(crate) const outputAUD: Bits = Bits::new(6, 1);
    pub(crate) const disableSPSPPS: Bits = Bits::new(7, 1);
    pub(crate) const outputFramePackingSEI: Bits = Bits::new(8, 1);
    pub(crate) const outputRecoveryPointSEI: Bits = Bits::new(9, 1);
    pub(crate) const enableIntraRefresh: Bits = Bits::new(10, 1);
    pub(crate) const enableConstrainedEncoding: Bits = Bits::new(11, 1);
    pub(crate) const repeatSPSPPS: Bits = Bits::new(12, 1);
    pub(crate) const enableVFR: Bits = Bits::new(13, 1);
    pub(crate) const enableLTR: Bits = Bits::new(14, 1);
    pub(crate) const qpPrimeYZeroTransformBypassFlag: Bits = Bits::new(15, 1);
    pub(crate) const useConstrainedIntraPred: Bits = Bits::new(16, 1);
    pub(crate) const enableFillerDataInsertion: Bits = Bits::new(17, 1);
    pub(crate) const disableSVCPrefixNalu: Bits = Bits::new(18, 1);
    pub(crate) const enableScalabilityInfoSEI: Bits = Bits::new(19, 1);
    pub(crate) const singleSliceIntraRefresh: Bits = Bits::new(20, 1);
    pub(crate) const enableTimeCode: Bits = Bits::new(21, 1);
    pub(crate) const reservedBitFields: Bits = Bits::new(22, 10);
}

#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod NV_ENC_CONFIG_HEVC_bitfields0 {
    use super::Bits;
    pub(crate) const useConstrainedIntraPred: Bits = Bits::new(0, 1);
    pub(crate) const disableDeblockAcrossSliceBoundary: Bits = Bits::new(1, 1);
    pub(crate) const outputBufferingPeriodSEI: Bits = Bits::new(2, 1);
    pub(crate) const outputPictureTimingSEI: Bits = Bits::new(3, 1);
    pub(crate) const outputAUD: Bits = Bits::new(4, 1);
    pub(crate) const enableLTR: Bits = Bits::new(5, 1);
    pub(crate) const disableSPSPPS: Bits = Bits::new(6, 1);
    pub(crate) const repeatSPSPPS: Bits = Bits::new(7, 1);
    pub(crate) const enableIntraRefresh: Bits = Bits::new(8, 1);
    pub(crate) const chromaFormatIDC: Bits = Bits::new(9, 2);
    pub(crate) const pixelBitDepthMinus8: Bits = Bits::new(11, 3);
    pub(crate) const enableFillerDataInsertion: Bits = Bits::new(14, 1);
    pub(crate) const enableConstrainedEncoding: Bits = Bits::new(15, 1);
    pub(crate) const enableAlphaLayerEncoding: Bits = Bits::new(16, 1);
    pub(crate) const singleSliceIntraRefresh: Bits = Bits::new(17, 1);
    pub(crate) const outputRecoveryPointSEI: Bits = Bits::new(18, 1);
    pub(crate) const outputTimeCodeSEI: Bits = Bits::new(19, 1);
    pub(crate) const reserved: Bits = Bits::new(20, 12);
}

#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod NV_ENC_INITIALIZE_PARAMS_bitfields0 {
    use super::Bits;
    pub(crate) const reportSliceOffsets: Bits = Bits::new(0, 1);
    pub(crate) const enableSubFrameWrite: Bits = Bits::new(1, 1);
    pub(crate) const enableExternalMEHints: Bits = Bits::new(2, 1);
    pub(crate) const enableMEOnlyMode: Bits = Bits::new(3, 1);
    pub(crate) const enableWeightedPrediction: Bits = Bits::new(4, 1);
    pub(crate) const enableOutputInVidmem: Bits = Bits::new(5, 1);
    pub(crate) const reservedBitFields: Bits = Bits::new(6, 26);
}

#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod NV_ENC_LOCK_BITSTREAM_bitfields0 {
    use super::Bits;
    pub(crate) const doNotWait: Bits = Bits::new(0, 1);
    pub(crate) const ltrFrame: Bits = Bits::new(1, 1);
    pub(crate) const getRCStats: Bits = Bits::new(2, 1);
    pub(crate) const reservedBitFields: Bits = Bits::new(3, 29);
}

#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod NV_ENC_RC_PARAMS_bitfields0 {
    use super::Bits;
    pub(crate) const enableMinQP: Bits = Bits::new(0, 1);
    pub(crate) const enableMaxQP: Bits = Bits::new(1, 1);
    pub(crate) const enableInitialRCQP: Bits = Bits::new(2, 1);
    pub(crate) const enableAQ: Bits = Bits::new(3, 1);
    pub(crate) const reservedBitField1: Bits = Bits::new(4, 1);
    pub(crate) const enableLookahead: Bits = Bits::new(5, 1);
    pub(crate) const disableIadapt: Bits = Bits::new(6, 1);
    pub(crate) const disableBadapt: Bits = Bits::new(7, 1);
    pub(crate) const enableTemporalAQ: Bits = Bits::new(8, 1);
    pub(crate) const zeroReorderDelay: Bits = Bits::new(9, 1);
    pub(crate) const enableNonRefP: Bits = Bits::new(10, 1);
    pub(crate) const strictGOPTarget: Bits = Bits::new(11, 1);
    pub(crate) const aqStrength: Bits = Bits::new(12, 4);
    pub(crate) const reservedBitFields: Bits = Bits::new(16, 16);
}

#[allow(non_snake_case, non_upper_case_globals, dead_code)]
pub(crate) mod NV_ENC_RECONFIGURE_PARAMS_bitfields0 {
    use super::Bits;
    pub(crate) const resetEncoder: Bits = Bits::new(0, 1);
    pub(crate) const forceIDR: Bits = Bits::new(1, 1);
    pub(crate) const reserved: Bits = Bits::new(2, 30);
}

// Sizes and field offsets of the C structs, as probed from the real headers on both
// x86_64 and aarch64 (the numbers are identical on the two).
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
const _: () = {
    use core::mem::{align_of, offset_of, size_of};
    assert!(size_of::<GUID>() == 16);
    assert!(align_of::<GUID>() == 4);
    assert!(offset_of!(GUID, Data1) == 0);
    assert!(offset_of!(GUID, Data2) == 4);
    assert!(offset_of!(GUID, Data3) == 6);
    assert!(offset_of!(GUID, Data4) == 8);
    assert!(size_of::<NV_ENC_QP>() == 12);
    assert!(align_of::<NV_ENC_QP>() == 4);
    assert!(offset_of!(NV_ENC_QP, qpInterP) == 0);
    assert!(offset_of!(NV_ENC_QP, qpInterB) == 4);
    assert!(offset_of!(NV_ENC_QP, qpIntra) == 8);
    assert!(size_of::<NV_ENC_RC_PARAMS>() == 128);
    assert!(align_of::<NV_ENC_RC_PARAMS>() == 4);
    assert!(offset_of!(NV_ENC_RC_PARAMS, version) == 0);
    assert!(offset_of!(NV_ENC_RC_PARAMS, rateControlMode) == 4);
    assert!(offset_of!(NV_ENC_RC_PARAMS, constQP) == 8);
    assert!(offset_of!(NV_ENC_RC_PARAMS, averageBitRate) == 20);
    assert!(offset_of!(NV_ENC_RC_PARAMS, maxBitRate) == 24);
    assert!(offset_of!(NV_ENC_RC_PARAMS, vbvBufferSize) == 28);
    assert!(offset_of!(NV_ENC_RC_PARAMS, vbvInitialDelay) == 32);
    assert!(offset_of!(NV_ENC_RC_PARAMS, bitfields0) == 36);
    assert!(offset_of!(NV_ENC_RC_PARAMS, minQP) == 40);
    assert!(offset_of!(NV_ENC_RC_PARAMS, maxQP) == 52);
    assert!(offset_of!(NV_ENC_RC_PARAMS, initialRCQP) == 64);
    assert!(offset_of!(NV_ENC_RC_PARAMS, temporallayerIdxMask) == 76);
    assert!(offset_of!(NV_ENC_RC_PARAMS, temporalLayerQP) == 80);
    assert!(offset_of!(NV_ENC_RC_PARAMS, targetQuality) == 88);
    assert!(offset_of!(NV_ENC_RC_PARAMS, targetQualityLSB) == 89);
    assert!(offset_of!(NV_ENC_RC_PARAMS, lookaheadDepth) == 90);
    assert!(offset_of!(NV_ENC_RC_PARAMS, lowDelayKeyFrameScale) == 92);
    assert!(offset_of!(NV_ENC_RC_PARAMS, yDcQPIndexOffset) == 93);
    assert!(offset_of!(NV_ENC_RC_PARAMS, uDcQPIndexOffset) == 94);
    assert!(offset_of!(NV_ENC_RC_PARAMS, vDcQPIndexOffset) == 95);
    assert!(offset_of!(NV_ENC_RC_PARAMS, qpMapMode) == 96);
    assert!(offset_of!(NV_ENC_RC_PARAMS, multiPass) == 100);
    assert!(offset_of!(NV_ENC_RC_PARAMS, alphaLayerBitrateRatio) == 104);
    assert!(offset_of!(NV_ENC_RC_PARAMS, cbQPIndexOffset) == 108);
    assert!(offset_of!(NV_ENC_RC_PARAMS, crQPIndexOffset) == 109);
    assert!(offset_of!(NV_ENC_RC_PARAMS, reserved2) == 110);
    assert!(offset_of!(NV_ENC_RC_PARAMS, reserved) == 112);
    assert!(size_of::<NV_ENC_CONFIG_H264_VUI_PARAMETERS>() == 112);
    assert!(align_of::<NV_ENC_CONFIG_H264_VUI_PARAMETERS>() == 4);
    assert!(offset_of!(NV_ENC_CONFIG_H264_VUI_PARAMETERS, overscanInfoPresentFlag) == 0);
    assert!(offset_of!(NV_ENC_CONFIG_H264_VUI_PARAMETERS, overscanInfo) == 4);
    assert!(
        offset_of!(
            NV_ENC_CONFIG_H264_VUI_PARAMETERS,
            videoSignalTypePresentFlag
        ) == 8
    );
    assert!(offset_of!(NV_ENC_CONFIG_H264_VUI_PARAMETERS, videoFormat) == 12);
    assert!(offset_of!(NV_ENC_CONFIG_H264_VUI_PARAMETERS, videoFullRangeFlag) == 16);
    assert!(
        offset_of!(
            NV_ENC_CONFIG_H264_VUI_PARAMETERS,
            colourDescriptionPresentFlag
        ) == 20
    );
    assert!(offset_of!(NV_ENC_CONFIG_H264_VUI_PARAMETERS, colourPrimaries) == 24);
    assert!(offset_of!(NV_ENC_CONFIG_H264_VUI_PARAMETERS, transferCharacteristics) == 28);
    assert!(offset_of!(NV_ENC_CONFIG_H264_VUI_PARAMETERS, colourMatrix) == 32);
    assert!(offset_of!(NV_ENC_CONFIG_H264_VUI_PARAMETERS, chromaSampleLocationFlag) == 36);
    assert!(offset_of!(NV_ENC_CONFIG_H264_VUI_PARAMETERS, chromaSampleLocationTop) == 40);
    assert!(offset_of!(NV_ENC_CONFIG_H264_VUI_PARAMETERS, chromaSampleLocationBot) == 44);
    assert!(offset_of!(NV_ENC_CONFIG_H264_VUI_PARAMETERS, bitstreamRestrictionFlag) == 48);
    assert!(offset_of!(NV_ENC_CONFIG_H264_VUI_PARAMETERS, timingInfoPresentFlag) == 52);
    assert!(offset_of!(NV_ENC_CONFIG_H264_VUI_PARAMETERS, numUnitInTicks) == 56);
    assert!(offset_of!(NV_ENC_CONFIG_H264_VUI_PARAMETERS, timeScale) == 60);
    assert!(offset_of!(NV_ENC_CONFIG_H264_VUI_PARAMETERS, reserved) == 64);
    assert!(size_of::<NV_ENC_CONFIG_H264>() == 1792);
    assert!(align_of::<NV_ENC_CONFIG_H264>() == 8);
    assert!(offset_of!(NV_ENC_CONFIG_H264, bitfields0) == 0);
    assert!(offset_of!(NV_ENC_CONFIG_H264, level) == 4);
    assert!(offset_of!(NV_ENC_CONFIG_H264, idrPeriod) == 8);
    assert!(offset_of!(NV_ENC_CONFIG_H264, separateColourPlaneFlag) == 12);
    assert!(offset_of!(NV_ENC_CONFIG_H264, disableDeblockingFilterIDC) == 16);
    assert!(offset_of!(NV_ENC_CONFIG_H264, numTemporalLayers) == 20);
    assert!(offset_of!(NV_ENC_CONFIG_H264, spsId) == 24);
    assert!(offset_of!(NV_ENC_CONFIG_H264, ppsId) == 28);
    assert!(offset_of!(NV_ENC_CONFIG_H264, adaptiveTransformMode) == 32);
    assert!(offset_of!(NV_ENC_CONFIG_H264, fmoMode) == 36);
    assert!(offset_of!(NV_ENC_CONFIG_H264, bdirectMode) == 40);
    assert!(offset_of!(NV_ENC_CONFIG_H264, entropyCodingMode) == 44);
    assert!(offset_of!(NV_ENC_CONFIG_H264, stereoMode) == 48);
    assert!(offset_of!(NV_ENC_CONFIG_H264, intraRefreshPeriod) == 52);
    assert!(offset_of!(NV_ENC_CONFIG_H264, intraRefreshCnt) == 56);
    assert!(offset_of!(NV_ENC_CONFIG_H264, maxNumRefFrames) == 60);
    assert!(offset_of!(NV_ENC_CONFIG_H264, sliceMode) == 64);
    assert!(offset_of!(NV_ENC_CONFIG_H264, sliceModeData) == 68);
    assert!(offset_of!(NV_ENC_CONFIG_H264, h264VUIParameters) == 72);
    assert!(offset_of!(NV_ENC_CONFIG_H264, ltrNumFrames) == 184);
    assert!(offset_of!(NV_ENC_CONFIG_H264, ltrTrustMode) == 188);
    assert!(offset_of!(NV_ENC_CONFIG_H264, chromaFormatIDC) == 192);
    assert!(offset_of!(NV_ENC_CONFIG_H264, maxTemporalLayers) == 196);
    assert!(offset_of!(NV_ENC_CONFIG_H264, useBFramesAsRef) == 200);
    assert!(offset_of!(NV_ENC_CONFIG_H264, numRefL0) == 204);
    assert!(offset_of!(NV_ENC_CONFIG_H264, numRefL1) == 208);
    assert!(offset_of!(NV_ENC_CONFIG_H264, reserved1) == 212);
    assert!(offset_of!(NV_ENC_CONFIG_H264, reserved2) == 1280);
    assert!(size_of::<NV_ENC_CONFIG_HEVC>() == 1560);
    assert!(align_of::<NV_ENC_CONFIG_HEVC>() == 8);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, level) == 0);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, tier) == 4);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, minCUSize) == 8);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, maxCUSize) == 12);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, bitfields0) == 16);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, idrPeriod) == 20);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, intraRefreshPeriod) == 24);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, intraRefreshCnt) == 28);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, maxNumRefFramesInDPB) == 32);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, ltrNumFrames) == 36);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, vpsId) == 40);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, spsId) == 44);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, ppsId) == 48);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, sliceMode) == 52);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, sliceModeData) == 56);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, maxTemporalLayersMinus1) == 60);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, hevcVUIParameters) == 64);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, ltrTrustMode) == 176);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, useBFramesAsRef) == 180);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, numRefL0) == 184);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, numRefL1) == 188);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, reserved1) == 192);
    assert!(offset_of!(NV_ENC_CONFIG_HEVC, reserved2) == 1048);
    assert!(size_of::<NV_ENC_CONFIG>() == 3584);
    assert!(align_of::<NV_ENC_CONFIG>() == 8);
    assert!(offset_of!(NV_ENC_CONFIG, version) == 0);
    assert!(offset_of!(NV_ENC_CONFIG, profileGUID) == 4);
    assert!(offset_of!(NV_ENC_CONFIG, gopLength) == 20);
    assert!(offset_of!(NV_ENC_CONFIG, frameIntervalP) == 24);
    assert!(offset_of!(NV_ENC_CONFIG, monoChromeEncoding) == 28);
    assert!(offset_of!(NV_ENC_CONFIG, frameFieldMode) == 32);
    assert!(offset_of!(NV_ENC_CONFIG, mvPrecision) == 36);
    assert!(offset_of!(NV_ENC_CONFIG, rcParams) == 40);
    assert!(offset_of!(NV_ENC_CONFIG, encodeCodecConfig) == 168);
    assert!(offset_of!(NV_ENC_CONFIG, reserved) == 1960);
    assert!(offset_of!(NV_ENC_CONFIG, reserved2) == 3072);
    assert!(size_of::<NV_ENCODE_API_FUNCTION_LIST>() == 2552);
    assert!(align_of::<NV_ENCODE_API_FUNCTION_LIST>() == 8);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, version) == 0);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, reserved) == 4);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncOpenEncodeSession) == 8);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetEncodeGUIDCount) == 16);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetEncodeProfileGUIDCount) == 24);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetEncodeProfileGUIDs) == 32);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetEncodeGUIDs) == 40);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetInputFormatCount) == 48);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetInputFormats) == 56);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetEncodeCaps) == 64);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetEncodePresetCount) == 72);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetEncodePresetGUIDs) == 80);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetEncodePresetConfig) == 88);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncInitializeEncoder) == 96);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncCreateInputBuffer) == 104);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncDestroyInputBuffer) == 112);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncCreateBitstreamBuffer) == 120);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncDestroyBitstreamBuffer) == 128);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncEncodePicture) == 136);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncLockBitstream) == 144);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncUnlockBitstream) == 152);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncLockInputBuffer) == 160);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncUnlockInputBuffer) == 168);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetEncodeStats) == 176);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetSequenceParams) == 184);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncRegisterAsyncEvent) == 192);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncUnregisterAsyncEvent) == 200);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncMapInputResource) == 208);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncUnmapInputResource) == 216);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncDestroyEncoder) == 224);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncInvalidateRefFrames) == 232);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncOpenEncodeSessionEx) == 240);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncRegisterResource) == 248);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncUnregisterResource) == 256);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncReconfigureEncoder) == 264);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, reserved1) == 272);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncCreateMVBuffer) == 280);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncDestroyMVBuffer) == 288);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncRunMotionEstimationOnly) == 296);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetLastErrorString) == 304);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncSetIOCudaStreams) == 312);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetEncodePresetConfigEx) == 320);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetSequenceParamEx) == 328);
    assert!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, reserved2) == 336);
    assert!(size_of::<NVENC_EXTERNAL_ME_HINT_COUNTS_PER_BLOCKTYPE>() == 16);
    assert!(align_of::<NVENC_EXTERNAL_ME_HINT_COUNTS_PER_BLOCKTYPE>() == 4);
    assert!(offset_of!(NVENC_EXTERNAL_ME_HINT_COUNTS_PER_BLOCKTYPE, bitfields0) == 0);
    assert!(offset_of!(NVENC_EXTERNAL_ME_HINT_COUNTS_PER_BLOCKTYPE, reserved1) == 4);
    assert!(size_of::<NV_ENC_INITIALIZE_PARAMS>() == 1808);
    assert!(align_of::<NV_ENC_INITIALIZE_PARAMS>() == 8);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, version) == 0);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, encodeGUID) == 4);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, presetGUID) == 20);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, encodeWidth) == 36);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, encodeHeight) == 40);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, darWidth) == 44);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, darHeight) == 48);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, frameRateNum) == 52);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, frameRateDen) == 56);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, enableEncodeAsync) == 60);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, enablePTD) == 64);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, bitfields0) == 68);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, privDataSize) == 72);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, privData) == 80);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, encodeConfig) == 88);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, maxEncodeWidth) == 96);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, maxEncodeHeight) == 100);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, maxMEHintCountsPerBlock) == 104);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, tuningInfo) == 136);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, bufferFormat) == 140);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, reserved) == 144);
    assert!(offset_of!(NV_ENC_INITIALIZE_PARAMS, reserved2) == 1296);
    assert!(size_of::<NV_ENC_RECONFIGURE_PARAMS>() == 1824);
    assert!(align_of::<NV_ENC_RECONFIGURE_PARAMS>() == 8);
    assert!(offset_of!(NV_ENC_RECONFIGURE_PARAMS, version) == 0);
    assert!(offset_of!(NV_ENC_RECONFIGURE_PARAMS, reInitEncodeParams) == 8);
    assert!(offset_of!(NV_ENC_RECONFIGURE_PARAMS, bitfields0) == 1816);
    assert!(size_of::<NV_ENC_PRESET_CONFIG>() == 5128);
    assert!(align_of::<NV_ENC_PRESET_CONFIG>() == 8);
    assert!(offset_of!(NV_ENC_PRESET_CONFIG, version) == 0);
    assert!(offset_of!(NV_ENC_PRESET_CONFIG, presetCfg) == 8);
    assert!(offset_of!(NV_ENC_PRESET_CONFIG, reserved1) == 3592);
    assert!(offset_of!(NV_ENC_PRESET_CONFIG, reserved2) == 4616);
    assert!(size_of::<NV_ENC_PIC_PARAMS>() == 3360);
    assert!(align_of::<NV_ENC_PIC_PARAMS>() == 8);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, version) == 0);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, inputWidth) == 4);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, inputHeight) == 8);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, inputPitch) == 12);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, encodePicFlags) == 16);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, frameIdx) == 20);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, inputTimeStamp) == 24);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, inputDuration) == 32);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, inputBuffer) == 40);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, outputBitstream) == 48);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, completionEvent) == 56);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, bufferFmt) == 64);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, pictureStruct) == 68);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, pictureType) == 72);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, codecPicParams) == 80);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, meHintCountsPerBlock) == 1632);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, meExternalHints) == 1664);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, reserved1) == 1672);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, reserved2) == 1696);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, qpDeltaMap) == 1712);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, qpDeltaMapSize) == 1720);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, reservedBitFields) == 1724);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, meHintRefPicDist) == 1728);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, alphaBuffer) == 1736);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, meExternalSbHints) == 1744);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, meSbHintsCount) == 1752);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, reserved3) == 1756);
    assert!(offset_of!(NV_ENC_PIC_PARAMS, reserved4) == 2896);
    assert!(size_of::<NV_ENC_LOCK_BITSTREAM>() == 1544);
    assert!(align_of::<NV_ENC_LOCK_BITSTREAM>() == 8);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, version) == 0);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, bitfields0) == 4);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, outputBitstream) == 8);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, sliceOffsets) == 16);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, frameIdx) == 24);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, hwEncodeStatus) == 28);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, numSlices) == 32);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, bitstreamSizeInBytes) == 36);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, outputTimeStamp) == 40);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, outputDuration) == 48);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, bitstreamBufferPtr) == 56);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, pictureType) == 64);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, pictureStruct) == 68);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, frameAvgQP) == 72);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, frameSatd) == 76);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, ltrFrameIdx) == 80);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, ltrFrameBitmap) == 84);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, temporalId) == 88);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, reserved) == 92);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, intraMBCount) == 140);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, interMBCount) == 144);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, averageMVX) == 148);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, averageMVY) == 152);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, alphaLayerSizeInBytes) == 156);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, reserved1) == 160);
    assert!(offset_of!(NV_ENC_LOCK_BITSTREAM, reserved2) == 1032);
    assert!(size_of::<NV_ENC_MAP_INPUT_RESOURCE>() == 1544);
    assert!(align_of::<NV_ENC_MAP_INPUT_RESOURCE>() == 8);
    assert!(offset_of!(NV_ENC_MAP_INPUT_RESOURCE, version) == 0);
    assert!(offset_of!(NV_ENC_MAP_INPUT_RESOURCE, subResourceIndex) == 4);
    assert!(offset_of!(NV_ENC_MAP_INPUT_RESOURCE, inputResource) == 8);
    assert!(offset_of!(NV_ENC_MAP_INPUT_RESOURCE, registeredResource) == 16);
    assert!(offset_of!(NV_ENC_MAP_INPUT_RESOURCE, mappedResource) == 24);
    assert!(offset_of!(NV_ENC_MAP_INPUT_RESOURCE, mappedBufferFmt) == 32);
    assert!(offset_of!(NV_ENC_MAP_INPUT_RESOURCE, reserved1) == 36);
    assert!(offset_of!(NV_ENC_MAP_INPUT_RESOURCE, reserved2) == 1040);
    assert!(size_of::<NV_ENC_REGISTER_RESOURCE>() == 1536);
    assert!(align_of::<NV_ENC_REGISTER_RESOURCE>() == 8);
    assert!(offset_of!(NV_ENC_REGISTER_RESOURCE, version) == 0);
    assert!(offset_of!(NV_ENC_REGISTER_RESOURCE, resourceType) == 4);
    assert!(offset_of!(NV_ENC_REGISTER_RESOURCE, width) == 8);
    assert!(offset_of!(NV_ENC_REGISTER_RESOURCE, height) == 12);
    assert!(offset_of!(NV_ENC_REGISTER_RESOURCE, pitch) == 16);
    assert!(offset_of!(NV_ENC_REGISTER_RESOURCE, subResourceIndex) == 20);
    assert!(offset_of!(NV_ENC_REGISTER_RESOURCE, resourceToRegister) == 24);
    assert!(offset_of!(NV_ENC_REGISTER_RESOURCE, registeredResource) == 32);
    assert!(offset_of!(NV_ENC_REGISTER_RESOURCE, bufferFormat) == 40);
    assert!(offset_of!(NV_ENC_REGISTER_RESOURCE, bufferUsage) == 44);
    assert!(offset_of!(NV_ENC_REGISTER_RESOURCE, pInputFencePoint) == 48);
    assert!(offset_of!(NV_ENC_REGISTER_RESOURCE, reserved1) == 56);
    assert!(offset_of!(NV_ENC_REGISTER_RESOURCE, reserved2) == 1048);
    assert!(size_of::<NV_ENC_CREATE_BITSTREAM_BUFFER>() == 776);
    assert!(align_of::<NV_ENC_CREATE_BITSTREAM_BUFFER>() == 8);
    assert!(offset_of!(NV_ENC_CREATE_BITSTREAM_BUFFER, version) == 0);
    assert!(offset_of!(NV_ENC_CREATE_BITSTREAM_BUFFER, size) == 4);
    assert!(offset_of!(NV_ENC_CREATE_BITSTREAM_BUFFER, memoryHeap) == 8);
    assert!(offset_of!(NV_ENC_CREATE_BITSTREAM_BUFFER, reserved) == 12);
    assert!(offset_of!(NV_ENC_CREATE_BITSTREAM_BUFFER, bitstreamBuffer) == 16);
    assert!(offset_of!(NV_ENC_CREATE_BITSTREAM_BUFFER, bitstreamBufferPtr) == 24);
    assert!(offset_of!(NV_ENC_CREATE_BITSTREAM_BUFFER, reserved1) == 32);
    assert!(offset_of!(NV_ENC_CREATE_BITSTREAM_BUFFER, reserved2) == 264);
    assert!(size_of::<NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS>() == 1552);
    assert!(align_of::<NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS>() == 8);
    assert!(offset_of!(NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS, version) == 0);
    assert!(offset_of!(NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS, deviceType) == 4);
    assert!(offset_of!(NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS, device) == 8);
    assert!(offset_of!(NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS, reserved) == 16);
    assert!(offset_of!(NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS, apiVersion) == 24);
    assert!(offset_of!(NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS, reserved1) == 28);
    assert!(offset_of!(NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS, reserved2) == 1040);
};
