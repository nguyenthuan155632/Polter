//! macOS: system audio from ScreenCaptureKit, Opus from AudioToolbox.

pub(crate) mod capture;
pub(crate) mod convert;
pub(crate) mod encoder;

#[cfg(test)]
pub(crate) mod tests;
