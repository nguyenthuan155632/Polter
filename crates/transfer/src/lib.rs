//! File transfer, clipboard sync, transfer pacing and native drag-and-drop for the macOS host.
//!
//! - [`pacer`]: the process-wide transfer pacer of `polter-http`, re-exported.
//! - [`paths`]: transfer id and relative path validation, file name sanitizing.
//! - [`upload`]: upload destinations, collision-free naming, folder leases, streaming writes.
//! - [`clipboard`]: pasteboard text, HTML and file read/write and change polling.
//! - [`drag`]: synthesized native file drags into the app under the cursor.
//! - [`probe`]: finding the drop target under the cursor, and paste-at-point.
#![deny(unsafe_op_in_unsafe_fn)]

mod ax;
pub mod cancel;
pub mod clipboard;
pub mod drag;
mod drag_live;
pub mod error;
mod json;
pub mod paths;
pub mod probe;
pub mod upload;

pub use cancel::CancelToken;
pub use clipboard::{ClipboardEvent, ClipboardSync, DownloadRegistry, OutboundFile};
pub use drag::{
    DragEventSink, DragLayout, DragRunner, DropResult, DropVerdict, EventTimings, MouseEventKind,
    NativeFileDrag, RunReport,
};
pub use error::TransferError;
pub use polter_http::pacer;
pub use polter_http::TransferPacer;
pub use probe::{AttrValue, DropTargetProbe, DropTargetResult, PasteHooks, WindowInfo};
pub use upload::{
    FolderLease, PastedFile, PlatformTransfer, UploadRequest, UploadTarget, UploadWriter,
};

/// Re-exported geometry types used by the drag and probe APIs.
pub use objc2_core_foundation::{CGPoint, CGRect, CGSize};
