//! The host application: the HTTP API behind Tailscale Serve and the direct network, the
//! embedded web viewer, and the command-line interface. On macOS it also runs the status item
//! and hub window; on Linux the host runs in the foreground or as a user service.
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(target_os = "macos")]
pub mod app;
#[cfg(target_os = "macos")]
pub mod backend;
pub mod cli;
pub mod host;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod main_thread;
pub mod server;
#[cfg(target_os = "macos")]
pub mod system;
#[cfg(target_os = "linux")]
#[path = "system_linux.rs"]
pub mod system;
pub mod transports;
pub mod troubleshoot;
#[cfg(target_os = "macos")]
pub mod viewer;
pub mod web;
