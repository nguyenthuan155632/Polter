//! File transfer, clipboard sync, transfer pacing and native drag-and-drop for the host.
//!
//! - [`pacer`]: the process-wide transfer pacer of `polter-http`, re-exported.
//! - [`paths`]: transfer id and relative path validation, file name sanitizing.
//! - [`upload`]: upload destinations, collision-free naming, folder leases, streaming writes.
//! - [`clipboard`]: clipboard text, HTML and file read/write and change notices.
//! - [`drag`]: synthesized native file drags into the app under the cursor (macOS; on Linux
//!   and Windows every drop takes the caller's clipboard fallback).
//! - [`probe`]: finding the drop target under the cursor, and paste-at-point (macOS and X11; on
//!   Wayland and Windows the probe answers Downloads and paste-at-point is refused).
//!
//! Windows shares the Linux clipboard sync (`src/linux/clipboard.rs`) over a clipboard backend
//! of `polter-win-system` (`src/windows.rs`) and the Linux probe.
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(target_os = "macos")]
pub mod ax;
pub mod cancel;
pub mod clipboard;
pub mod drag;
#[cfg(target_os = "macos")]
mod drag_live;
mod drop_target;
pub mod error;
mod geometry;
mod json;
#[cfg(any(target_os = "linux", target_os = "windows"))]
mod linux;
pub mod paths;
#[cfg(target_os = "macos")]
pub mod probe;
#[cfg(not(target_os = "macos"))]
#[path = "probe_linux.rs"]
pub mod probe;
pub mod upload;
#[cfg(target_os = "windows")]
mod windows;

pub use cancel::CancelToken;
pub use clipboard::{ClipboardEvent, ClipboardSync, DownloadRegistry, OutboundFile};
pub use drag::{
    DragEventSink, DragLayout, DragRunner, DropResult, DropVerdict, EventTimings, MouseEventKind,
    NativeFileDrag, RunReport,
};
pub use error::TransferError;
pub use polter_http::pacer;
pub use polter_http::TransferPacer;
#[cfg(target_os = "macos")]
pub use probe::{window_list, window_list_with, AttrValue, PasteHooks, WindowInfo};
pub use probe::{DropTargetProbe, DropTargetResult};
pub use upload::{
    FolderLease, PastedFile, PlatformTransfer, UploadRequest, UploadTarget, UploadWriter,
};

/// Geometry types used by the drag and probe APIs.
pub use geometry::{CGPoint, CGRect, CGSize};
