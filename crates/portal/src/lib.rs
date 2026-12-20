//! Screen capture, input and clipboard for GNOME and KDE Plasma on Wayland, through
//! xdg-desktop-portal (RemoteDesktop with ScreenCast sources, Clipboard) and PipeWire.
//! Linux only; empty on other systems.
//!
//! # API
//!
//! - [`Session::open`] starts one RemoteDesktop session with monitor sources (several allowed).
//!   The desktop asks the user once; pass the [`Session::restore_token`] of the previous session
//!   in [`Options::restore_token`] to skip the question next time. Tokens are single use: save
//!   the new one after every successful open. While the question is open, the progress
//!   callback gets [`Progress::WaitingForApproval`] about twice a second (show "approve the
//!   request on the computer"); return `false` from it to give up.
//! - [`Session::streams`]: id, name, position, logical and pixel size of each shared monitor.
//! - [`Session::capture`] starts a capture of one stream; the callback receives
//!   [`CaptureEvent`]s on PipeWire's thread: [`Frame`]s (packed BGRX, `width * 4` stride,
//!   CLOCK_MONOTONIC nanoseconds), [`CursorUpdate`]s (position in stream pixels, and the shape as
//!   BGRA when it changes), size changes, and the end of the stream. Frames come only when the
//!   picture changes: an idle desktop sends none, so keep the last one. Dropping the
//!   [`Capture`] stops it.
//! - Input: [`Session::pointer_move`] (absolute, logical coordinates of a stream),
//!   [`Session::pointer_move_relative`], [`Session::pointer_button`] (evdev codes, see
//!   [`BTN_LEFT`]), [`Session::scroll`], [`Session::scroll_stop`], [`Session::scroll_discrete`],
//!   [`Session::key`] (evdev key codes), [`Session::keysym`] and [`Session::type_text`]
//!   (exact Unicode text: ASCII as keysyms, everything else pasted through the clipboard with
//!   Ctrl+V, because GNOME drops keysyms missing from the keyboard layout).
//! - On GNOME the session's input goes through EIS (the portal's `ConnectToEIS`), which tells
//!   the keymap and the lock state: [`Session::caps_lock`] and [`Session::set_caps_lock`]
//!   follow Caps Lock there, and [`Session::type_text`] types every character the layout has
//!   on its key. Where the portal has no EIS, and on KDE Plasma, the Notify methods stay.
//! - The capture callback can also run on the bus thread once, with `Ended`, when the session
//!   closes. Never drop the [`Capture`] or the [`Session`] from inside it.
//! - Clipboard (when [`Session::clipboard_available`]): [`Session::set_clipboard`],
//!   [`Session::set_clipboard_text`], [`Session::clipboard_mime_types`],
//!   [`Session::read_clipboard`], [`Session::clipboard_text`]; changes arrive as
//!   [`Event::ClipboardChanged`].
//! - [`Event::Closed`] when the desktop or the user ends the session; later calls fail with
//!   [`Error::SessionClosed`].
//! - Every error is an [`Error`] whose `Display` text is meant for the user.
//! - [`mutter`]: GNOME's display configuration (modes) and its virtual monitors, which the
//!   portal does not offer.
//! - [`window_picker()`]: single windows the user at the computer picks in the desktop's
//!   sharing dialog, each in a session of its own ([`Session::open_window`]).
//! - [`kwin`]: virtual outputs of KDE Plasma made through KWin's own Wayland protocols, which
//!   the portal offers only behind a question at the computer.
//! - [`shared()`]: the one session of the process that capture, input and the clipboard use
//!   together; it saves restore tokens through a [`TokenStore`] and reports a [`Status`].
#![cfg(target_os = "linux")]
#![deny(unsafe_op_in_unsafe_fn)]

mod clipboard;
mod ei;
mod input;
pub mod kwin;
pub mod mutter;
mod session;
pub mod shared;
// Internal building blocks; public only for this crate's tests and test tools.
#[doc(hidden)]
pub mod dbus;
#[doc(hidden)]
pub mod pipewire;
#[doc(hidden)]
pub mod pod;

use std::time::Duration;

pub use pipewire::{Capture, GpuOffer, GpuSwitch};
pub use session::Session;
pub use shared::{
    shared, window_control_offered, window_picker, SharedSession, Status, TokenStore, WindowPick,
    WindowPicker,
};

/// Left, right and middle mouse buttons (evdev codes).
pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;
pub const BTN_SIDE: u32 = 0x113;
pub const BTN_EXTRA: u32 = 0x114;

/// How to open a session.
#[derive(Debug, Clone)]
pub struct Options {
    /// Token from the previous session, so the desktop does not ask again.
    pub restore_token: Option<String>,
    /// How long to wait for the user to answer the desktop's question.
    pub approval_timeout: Duration,
    /// Ask for clipboard access too.
    pub clipboard: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            restore_token: None,
            approval_timeout: Duration::from_secs(120),
            clipboard: true,
        }
    }
}

/// Progress while a session opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// The desktop shows a question to the user at the computer; seconds since it was asked.
    WaitingForApproval { seconds: u32 },
}

/// Something that happened to a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The desktop or the user ended the session.
    Closed,
    /// The clipboard changed; `ours` when this session set it.
    ClipboardChanged { mime_types: Vec<String>, ours: bool },
}

/// One shared monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stream {
    /// PipeWire node id; identifies the stream in capture and pointer calls of this session.
    pub id: u32,
    /// Display name, for example `Screen 1`.
    pub name: String,
    /// Position in the desktop's logical coordinates.
    pub x: i32,
    pub y: i32,
    /// Logical size (what pointer coordinates refer to).
    pub width: u32,
    pub height: u32,
    /// Size of the captured picture in pixels.
    pub pixel_width: u32,
    pub pixel_height: u32,
}

/// The stream showing the monitor at `(x, y)` sized `width` x `height` (logical): the one
/// with that geometry, else the one at that position, else the only stream when the desktop
/// has a single monitor (`monitors`).
pub fn stream_for_monitor(
    streams: &[Stream],
    (x, y, width, height): (i32, i32, u32, u32),
    monitors: usize,
) -> Option<&Stream> {
    streams
        .iter()
        .find(|s| s.x == x && s.y == y && s.width == width && s.height == height)
        .or_else(|| streams.iter().find(|s| s.x == x && s.y == y))
        .or_else(|| (streams.len() == 1 && monitors <= 1).then(|| &streams[0]))
}

/// One captured picture, packed BGRX.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub stream: u32,
    pub width: u32,
    pub height: u32,
    /// Bytes per row; always `width * 4`.
    pub stride: u32,
    pub bytes: Vec<u8>,
    /// CLOCK_MONOTONIC nanoseconds.
    pub timestamp_ns: i64,
}

/// One plane of a [`GpuFrame`].
#[derive(Debug)]
pub struct GpuPlane {
    /// The DMA-BUF; a descriptor of its own.
    pub fd: std::os::fd::OwnedFd,
    /// Where the plane starts in the buffer, in bytes.
    pub offset: u32,
    /// Bytes from one row to the next.
    pub stride: u32,
}

/// One captured picture in GPU memory (DMA-BUF), from a capture started with
/// [`Capture::start_gpu`]. The producer does not touch the buffer until this is dropped.
pub struct GpuFrame {
    pub stream: u32,
    pub width: u32,
    pub height: u32,
    /// DRM format (`drm_fourcc.h`).
    pub fourcc: u32,
    /// DRM format modifier (`DRM_FORMAT_MOD_INVALID`: implicit).
    pub modifier: u64,
    pub planes: Vec<GpuPlane>,
    /// CLOCK_MONOTONIC nanoseconds.
    pub timestamp_ns: i64,
    /// Gives the buffer back to PipeWire when dropped; safe to drop on any thread, also after
    /// the capture is gone.
    pub hold: Box<dyn Send + Sync>,
}

impl std::fmt::Debug for GpuFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "GpuFrame({}x{} {:08x} mod {:#x}, {} plane(s))",
            self.width,
            self.height,
            self.fourcc,
            self.modifier,
            self.planes.len()
        )
    }
}

/// Frames are equal only to themselves (each holds a buffer of its own).
impl PartialEq for GpuFrame {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for GpuFrame {}

/// Cursor position and, when it changed, its shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorUpdate {
    pub stream: u32,
    /// False when the cursor is hidden or off this monitor.
    pub visible: bool,
    /// Position of the hotspot in stream pixels.
    pub x: i32,
    pub y: i32,
    pub shape: Option<CursorShape>,
}

/// A cursor image, BGRA with alpha as the compositor gives it (premultiplied on GNOME).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorShape {
    pub width: u32,
    pub height: u32,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
    pub bgra: Vec<u8>,
}

/// What a capture reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureEvent {
    Frame(Frame),
    /// A picture in GPU memory; only from [`Capture::start_gpu`]. Shared so that the event
    /// can be cloned; the buffer goes back when the last clone is dropped.
    GpuFrame(std::sync::Arc<GpuFrame>),
    Cursor(CursorUpdate),
    /// The stream's picture size changed (also sent once at the start).
    Resized {
        stream: u32,
        width: u32,
        height: u32,
    },
    /// The stream ended; no more events follow.
    Ended(Error),
}

/// Scroll axis for [`Session::scroll_discrete`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    Vertical,
    Horizontal,
}

/// Errors, with text for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// No session bus.
    NoBus(String),
    /// xdg-desktop-portal is missing, or has no remote desktop backend for this desktop.
    PortalMissing(String),
    /// The user refused the request at the computer.
    Denied,
    /// Nobody answered the request at the computer in time, or the caller gave up waiting.
    NotApproved,
    /// The user allowed screen sharing but not control of keyboard and mouse.
    InputNotAllowed,
    /// The session was closed by the desktop or the user.
    SessionClosed,
    /// libpipewire cannot be loaded.
    PipeWireMissing(String),
    /// Video stream failure.
    PipeWire(String),
    /// The shared window was closed: the normal end of a window's stream.
    WindowClosed,
    /// The portal has no clipboard support, or the user did not allow it.
    ClipboardUnavailable,
    /// A stream id that is not part of this session.
    UnknownStream(u32),
    /// Text that cannot be typed (characters missing from the keyboard layout and no clipboard).
    CannotType(String),
    /// Any other portal failure.
    Portal(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NoBus(why) => write!(
                f,
                "Cannot reach the desktop session's D-Bus ({why}). Start the host inside the \
                 desktop session."
            ),
            Error::PortalMissing(why) => write!(
                f,
                "The desktop offers no remote desktop portal: {why}. Install xdg-desktop-portal \
                 with xdg-desktop-portal-gnome (GNOME) or xdg-desktop-portal-kde (KDE Plasma)."
            ),
            Error::Denied => f.write_str(
                "Screen sharing was refused at the computer. Connect again and choose Share.",
            ),
            Error::NotApproved => f.write_str(
                "Nobody approved the screen sharing request on the computer. Someone at the \
                 computer must approve it once; later connections are then allowed without asking.",
            ),
            Error::InputNotAllowed => f.write_str(
                "Remote control was not allowed at the computer (only viewing). Connect again \
                 and allow remote interaction.",
            ),
            Error::SessionClosed => f.write_str(
                "The desktop ended the screen sharing session (stopped at the computer or the \
                 session closed).",
            ),
            Error::PipeWireMissing(why) => write!(f, "Screen capture needs PipeWire: {why}."),
            Error::PipeWire(why) => write!(f, "Screen capture failed: {why}."),
            Error::WindowClosed => f.write_str("The shared window was closed."),
            Error::ClipboardUnavailable => f.write_str(
                "The desktop does not share its clipboard with this session (needs a desktop \
                 portal with clipboard support, GNOME 45 or newer, KDE Plasma 6.1 or newer).",
            ),
            Error::UnknownStream(id) => write!(f, "Screen {id} is not part of this session."),
            Error::CannotType(why) => write!(f, "Cannot type this text: {why}."),
            Error::Portal(why) => write!(f, "The desktop portal failed: {why}."),
        }
    }
}

impl std::error::Error for Error {}
