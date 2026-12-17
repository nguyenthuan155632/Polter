//! Windows host media: display list and modes, power requests, screen capture (Desktop
//! Duplication, Windows.Graphics.Capture, GDI), cursor shapes, Media Foundation video encoding
//! (hardware MFTs with a software fallback) and system audio (WASAPI loopback to Opus).
//!
//! The public types mirror the macOS and Linux sides of the host crates with plain values:
//! display ids are `u32`, timestamps are `i64` nanoseconds of the performance counter.
//!
//! Only the Windows build has the system parts. The OS-neutral logic (bitstream rewriting,
//! capture pacing and backend selection, the encoder supervisor, cursor and audio format
//! conversion, Opus) builds everywhere, so its tests run on any development machine.
#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]
// Elsewhere only the tests use the Windows-side helpers of the neutral modules.
#![cfg_attr(not(target_os = "windows"), allow(dead_code))]

pub mod annexb;
pub mod audio;
pub mod capture;
pub mod clock;
pub mod cursor;
#[cfg(target_os = "windows")]
mod d3d;
pub mod display;
pub mod encode;
#[cfg(target_os = "windows")]
pub mod power;
#[cfg(target_os = "windows")]
mod wide;
