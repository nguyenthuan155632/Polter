//! The macOS host application: status item and hub window, the HTTP API behind Tailscale Serve
//! and the direct network, the embedded web viewer, and the command-line interface.
#![deny(unsafe_op_in_unsafe_fn)]

pub mod app;
pub mod backend;
pub mod cli;
pub mod host;
pub mod main_thread;
pub mod server;
pub mod system;
pub mod transports;
pub mod troubleshoot;
pub mod viewer;
pub mod web;
