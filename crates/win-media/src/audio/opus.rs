//! The libopus entry points, linked statically from the pinned source build (see build.rs).
//! Public so the host's audio crate can drive the same library.
#![allow(missing_docs)]

use std::ffi::{c_int, c_void};

pub const OPUS_OK: c_int = 0;
pub const OPUS_APPLICATION_AUDIO: c_int = 2049;
pub const OPUS_SET_BITRATE_REQUEST: c_int = 4002;
pub const OPUS_SET_VBR_REQUEST: c_int = 4006;
pub const OPUS_SET_COMPLEXITY_REQUEST: c_int = 4010;
pub const OPUS_SET_VBR_CONSTRAINT_REQUEST: c_int = 4020;
pub const OPUS_SET_SIGNAL_REQUEST: c_int = 4024;
pub const OPUS_SIGNAL_MUSIC: c_int = 3002;

extern "C" {
    pub fn opus_encoder_create(
        fs: i32,
        channels: c_int,
        application: c_int,
        error: *mut c_int,
    ) -> *mut c_void;
    pub fn opus_encode(
        st: *mut c_void,
        pcm: *const i16,
        frame_size: c_int,
        data: *mut u8,
        max_data_bytes: i32,
    ) -> i32;
    /// Variadic in C; every request used here takes one `opus_int32`.
    pub fn opus_encoder_ctl(st: *mut c_void, request: c_int, ...) -> c_int;
    pub fn opus_encoder_destroy(st: *mut c_void);
    pub fn opus_decoder_create(fs: i32, channels: c_int, error: *mut c_int) -> *mut c_void;
    pub fn opus_decode(
        st: *mut c_void,
        data: *const u8,
        len: i32,
        pcm: *mut i16,
        frame_size: c_int,
        decode_fec: c_int,
    ) -> c_int;
    pub fn opus_decoder_destroy(st: *mut c_void);
}
