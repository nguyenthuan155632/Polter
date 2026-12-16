//! Native AppKit user interface of the macOS host: the hub window (share cards, permissions,
//! devices, footer), its view model, language tables, non-modal alerts and the UI test harness.
//!
//! The UI does not know the host: everything it reads or does goes through [`HomeBackend`].
//! All AppKit types are main-thread only.

#![deny(unsafe_op_in_unsafe_fn)]
#![allow(clippy::new_ret_no_self)]

pub mod alert;
pub mod components;
pub mod controls;
mod ghost_mark;
pub mod home_view;
pub mod language;
pub mod layout;
pub mod model;
mod palette;
pub mod selftest;
pub mod share_cards;
mod strings;
pub mod window_controller;

pub use alert::FloatingAlert;
pub use home_view::HomeViewController;
pub use language::UiLanguage;
pub use model::{
    BriefTopic, Done, GateAddress, GateChange, GateSettings, HomeBackend, HomeModel, HomeState,
    HostSnapshot, Machine, QrMatrix, Scheduler, ShareMode, WakeNic, WakeNote,
};
pub use window_controller::{HomeWindow, HomeWindowController, MainScheduler};
