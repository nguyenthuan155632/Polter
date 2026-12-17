//! libopus loaded at run time (`libopus.so.0`).

use std::ffi::{c_int, c_void};
use std::sync::OnceLock;

use super::dl::Library;

pub(crate) const OPUS_OK: c_int = 0;
pub(crate) const OPUS_APPLICATION_AUDIO: c_int = 2049;
pub(crate) const OPUS_SET_BITRATE_REQUEST: c_int = 4002;
pub(crate) const OPUS_SET_VBR_REQUEST: c_int = 4006;
pub(crate) const OPUS_SET_COMPLEXITY_REQUEST: c_int = 4010;
pub(crate) const OPUS_SET_SIGNAL_REQUEST: c_int = 4024;
pub(crate) const OPUS_SIGNAL_MUSIC: c_int = 3002;

/// Packages that ship libopus, for the error text.
pub(crate) const MISSING: &str = "libopus.so.0 not found: install libopus0 (Debian/Ubuntu), \
     opus (Fedora) or opus (Arch) for sound";

/// The libopus entry points this crate uses.
pub(crate) struct Opus {
    pub encoder_create: unsafe extern "C" fn(i32, c_int, c_int, *mut c_int) -> *mut c_void,
    pub encode: unsafe extern "C" fn(*mut c_void, *const i16, c_int, *mut u8, i32) -> i32,
    /// `opus_encoder_ctl` is variadic; every request used here takes one `opus_int32`.
    pub encoder_ctl: unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int,
    pub encoder_destroy: unsafe extern "C" fn(*mut c_void),
    #[cfg_attr(not(test), allow(dead_code))]
    pub decoder_create: unsafe extern "C" fn(i32, c_int, *mut c_int) -> *mut c_void,
    #[cfg_attr(not(test), allow(dead_code))]
    pub decode: unsafe extern "C" fn(*mut c_void, *const u8, i32, *mut i16, c_int, c_int) -> c_int,
    #[cfg_attr(not(test), allow(dead_code))]
    pub decoder_destroy: unsafe extern "C" fn(*mut c_void),
}

/// libopus, loaded once; `None` when it is not installed.
pub(crate) fn opus() -> Option<&'static Opus> {
    static OPUS: OnceLock<Option<Opus>> = OnceLock::new();
    OPUS.get_or_init(|| {
        let lib = Library::open(&["libopus.so.0"])?;
        // SAFETY: each type below is the C prototype from opus.h for that symbol.
        let opus = unsafe {
            Opus {
                encoder_create: lib.get(c"opus_encoder_create")?,
                encode: lib.get(c"opus_encode")?,
                encoder_ctl: lib.get(c"opus_encoder_ctl")?,
                encoder_destroy: lib.get(c"opus_encoder_destroy")?,
                decoder_create: lib.get(c"opus_decoder_create")?,
                decode: lib.get(c"opus_decode")?,
                decoder_destroy: lib.get(c"opus_decoder_destroy")?,
            }
        };
        Some(opus)
    })
    .as_ref()
}
