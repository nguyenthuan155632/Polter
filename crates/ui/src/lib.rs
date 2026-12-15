//! Native AppKit user interface of the macOS host: the hub window (share cards, permissions,
//! devices, footer), its view model, language tables, non-modal alerts and the UI test harness.
//!
//! The UI does not know the host: everything it reads or does goes through [`HubBackend`].
//! All AppKit types are main-thread only.

#![deny(unsafe_op_in_unsafe_fn)]
#![allow(clippy::new_ret_no_self)]

pub mod alert;
pub mod components;
pub mod controls;
mod ghost_mark;
pub mod language;
pub mod layout;
pub mod main_window;
pub mod model;
mod palette;
pub mod share_cards;
mod strings;
pub mod ui_test_harness;
pub mod window_controller;

pub use alert::NonModalAlert;
pub use language::AppLanguage;
pub use main_window::HubViewController;
pub use model::{
    AiCopyTarget, DesktopPeer, DirectChange, DirectConfig, DirectNetworkInterface, Done,
    HostSnapshot, HubBackend, HubState, HubViewModel, LanInterface, QrMatrix, Scheduler, ShareTab,
    WakeFeedback,
};
pub use window_controller::{HubWindow, MainScheduler, MainWindowController};
