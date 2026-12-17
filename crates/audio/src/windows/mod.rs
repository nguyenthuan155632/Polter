//! Windows: WASAPI loopback of the default playback device through `polter-win-media`, and the
//! shared libopus encoder over the library `polter-win-media` links statically.

pub(crate) mod capture;
pub(crate) use crate::opus_encoder as encoder;

#[cfg(test)]
pub(crate) mod tests;
