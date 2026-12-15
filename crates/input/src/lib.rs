//! Remote input for the macOS host: decoding of the viewer's data-channel input messages,
//! injection as Quartz events, and the privileged helper that injects at the Lock Screen.
//!
//! Decoding ([`decode_input`], [`BinaryInputFrame::decode`], [`decode_json_input`]) is pure.
//! Injection ([`PlatformInputSession`]) needs the Accessibility permission to take effect.

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

mod client;
mod daemon;
mod json;
mod keymap;
mod message;
mod session;
mod sys;

pub use client::{
    binary_frame_to_json, build_forward_line, build_forward_line_with_bounds, release_line,
    PointerSessionState, PrivilegedInputClient, DEFAULT_DISPLAY_BOUNDS,
};
pub use daemon::{
    is_trusted_peer, parse_request_line, plist_name, run_daemon, socket_directory, socket_path,
    DaemonRequest, DaemonServiceError, PrivilegedDaemonService, MAX_BUFFER_BYTES,
};
pub use keymap::{
    cg_button_number, flags_from_bits, is_modifier_key, key_code, normalized, point_in_bounds,
    rect_is_empty, wheel_delta, FN_KEY_CODE, KEY_CODES, MODIFIER_KEYS,
};
pub use message::{
    classify_data_channel_message, decode_input, decode_json_input, BinaryInputFrame,
    DataChannelMessage, InputEvent, JsonInputMessage, MagnifyPhase, PointerAction, BIN_KEY_DOWN,
    BIN_KEY_UP, BIN_MOUSE_DOWN, BIN_MOUSE_MOVE, BIN_MOUSE_UP, BIN_WHEEL, PICTURE_READY,
    REQUEST_KEYFRAME,
};
pub use session::{
    composed_characters, key_classification, post_hid, seq_delta, PlatformInputSession, PostEvent,
};
pub use sys::{is_secure_event_input_enabled, system_uptime, wake_display};
