//! Windows side of the host: input injection, clipboard, transfer paths and the small system
//! services the network crates need (random, clock, sockets, interfaces, settings, Tailscale,
//! single instance, start at logon).
//!
//! The API mirrors the macOS and Linux sides of the host crates with plain types, so the
//! platform crates can call into it behind their own `cfg(target_os = "windows")` seams.
#![cfg(target_os = "windows")]
#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

pub mod clipboard;
pub mod clock;
pub mod display;
pub mod input;
pub mod keys;
pub mod net;
pub mod paths;
pub mod random;
pub mod run;
pub mod settings;
pub mod tailscale;
pub mod upload;

mod wide;

pub use wide::{from_wide, to_wide};
