//! Remote input: decoding of the viewer's data-channel input messages and their injection
//! into the local session.
//!
//! Decoding ([`decode_input`], [`PackedInput::decode`], [`decode_json_input`]) is pure and the
//! same on every system. Injection ([`PlatformInputSession`]) uses Quartz events and a privileged
//! Lock Screen helper on macOS, and XTEST or the wlr virtual input protocols on Linux. Windows
//! shares the Linux session (`src/linux/session.rs`) and injects with `SendInput` through
//! `polter-win-system` (`src/windows.rs`); input that Windows withholds from an elevated window
//! or a secure desktop is reported through [`PlatformInputSession::problem`].

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod json;
mod keymap;
mod message;
mod service;

#[cfg(target_os = "macos")]
mod client;
#[cfg(target_os = "macos")]
mod daemon;
#[cfg(target_os = "macos")]
mod session;
#[cfg(target_os = "macos")]
mod sys;

#[cfg(any(target_os = "linux", target_os = "windows"))]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

pub use keymap::{
    is_modifier_key, mac_keycode, normalized, quartz_button, scroll_amount, FN_VIRTUAL_KEY,
    MODIFIER_CODES, VIRTUAL_KEYS,
};
pub use message::{
    classify_data_channel_message, decode_input, decode_json_input, seq_delta, DataChannelMessage,
    InputEvent, JsonInputMessage, MagnifyPhase, PackedInput, PointerAction, BIN_KEY_DOWN,
    BIN_KEY_UP, BIN_MOUSE_DOWN, BIN_MOUSE_MOVE, BIN_MOUSE_UP, BIN_WHEEL, MSG_PICTURE_SHOWN,
    MSG_WANT_INTRA,
};
pub use service::DaemonServiceError;

#[cfg(target_os = "macos")]
pub use client::{
    frame_as_json, relay_line, relay_line_in, release_request, retarget_input, HelperLink,
    PointerTrack, FALLBACK_SCREEN_RECT,
};
#[cfg(target_os = "macos")]
pub use daemon::{
    is_trusted_peer, launchd_plist, parse_request_line, run_daemon, socket_file, socket_folder,
    DaemonRequest, PrivilegedDaemonService, LINE_BUFFER_LIMIT,
};
#[cfg(target_os = "macos")]
pub use keymap::{flags_from_bits, point_in_bounds, rect_is_empty};
#[cfg(target_os = "macos")]
pub use session::{
    composed_characters, key_classification, post_hid, EventSink, PlatformInputSession,
    WindowTarget,
};
#[cfg(target_os = "macos")]
pub use sys::{rouse_display, secure_typing_active, uptime_seconds};

#[cfg(any(target_os = "linux", target_os = "windows"))]
pub use linux::{
    evdev_code, rouse_display, run_daemon, secure_typing_active, uptime_seconds,
    PlatformInputSession, PrivilegedDaemonService, WindowFrame, WindowTarget,
};
