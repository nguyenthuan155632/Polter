//! Linux: the default sink's monitor through libpulse-simple and Opus through libopus, both
//! loaded at run time.

pub(crate) mod capture;
mod dl;
pub(crate) mod encoder;
mod opus;
pub(crate) mod pulse;

#[cfg(test)]
pub(crate) mod tests;
