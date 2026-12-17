//! Linux: the default sink's monitor through libpulse-simple and Opus through libopus, both
//! loaded at run time.

pub(crate) mod capture;
pub(crate) mod dl;
pub(crate) use crate::opus_encoder as encoder;
pub(crate) mod pulse;

#[cfg(test)]
pub(crate) mod tests;
