//! The host application: the HTTP API behind Tailscale Serve and the direct network, the
//! embedded web viewer, and the command-line interface. On macOS it also runs the status item
//! and hub window; on Linux the host runs in the foreground or as a user service; on Windows
//! in a console, or without one when it starts at logon (`linux.rs` serves both).
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(target_os = "macos")]
pub mod app;
#[cfg(target_os = "macos")]
pub mod backend;
pub mod cli;
pub mod host;
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub mod linux;
pub mod main_thread;
pub mod privacy;
pub mod server;
#[cfg(target_os = "macos")]
pub mod system;
#[cfg(any(target_os = "linux", target_os = "windows"))]
#[path = "system_linux.rs"]
pub mod system;
pub mod tabs;
pub mod thumbnail;
pub mod transports;
#[cfg(target_os = "linux")]
mod tray_linux;
pub mod troubleshoot;
#[cfg(target_os = "macos")]
pub mod viewer;
pub mod web;
pub mod window;
#[cfg(target_os = "linux")]
mod window_portal;
#[cfg(target_os = "linux")]
mod window_wayland;
#[cfg(target_os = "linux")]
mod window_x11;
#[cfg(target_os = "windows")]
pub mod windows;
