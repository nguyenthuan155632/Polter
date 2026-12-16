//! Remote input for the macOS host: decoding of the viewer's data-channel input messages,
//! injection as Quartz events, and the privileged helper that injects at the Lock Screen.
//!
//! Decoding ([`decode_input`], [`PackedInput::decode`], [`decode_json_input`]) is pure.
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
    frame_as_json, relay_line, relay_line_in, release_request, HelperLink, PointerTrack,
    FALLBACK_SCREEN_RECT,
};
pub use daemon::{
    is_trusted_peer, launchd_plist, parse_request_line, run_daemon, socket_file, socket_folder,
    DaemonRequest, DaemonServiceError, PrivilegedDaemonService, LINE_BUFFER_LIMIT,
};
pub use keymap::{
    flags_from_bits, is_modifier_key, mac_keycode, normalized, point_in_bounds, quartz_button,
    rect_is_empty, scroll_amount, FN_VIRTUAL_KEY, MODIFIER_CODES, VIRTUAL_KEYS,
};
pub use message::{
    classify_data_channel_message, decode_input, decode_json_input, DataChannelMessage, InputEvent,
    JsonInputMessage, MagnifyPhase, PackedInput, PointerAction, BIN_KEY_DOWN, BIN_KEY_UP,
    BIN_MOUSE_DOWN, BIN_MOUSE_MOVE, BIN_MOUSE_UP, BIN_WHEEL, MSG_PICTURE_SHOWN, MSG_WANT_INTRA,
};
pub use session::{
    composed_characters, key_classification, post_hid, seq_delta, EventSink, PlatformInputSession,
};
pub use sys::{rouse_display, secure_typing_active, uptime_seconds};
