//! Clipboard text, HTML and file read/write, change notices and download tokens.
//!
//! On macOS [`ClipboardSync`] owns AppKit objects and is not `Send`: create it and call it on
//! one thread (the main thread in the app, where its poll timer runs on the main run loop).
//! On Linux it is `Send` and announces changes from its own thread.
//! [`DownloadRegistry`] is the thread-safe half the download route reads.

use crate::json::push_string;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Text up to this many UTF-8 bytes is sent inline in `clipboard-text` events.
pub const MAX_INLINE_EVENT_TEXT_BYTES: usize = 64 * 1024;
/// Most download tokens kept (oldest dropped first).
pub const MAX_DOWNLOAD_TOKENS: usize = 8;
/// Pasteboard poll interval while watching, in seconds.
pub const POLL_INTERVAL_SECONDS: f64 = 0.5;

/// A host file offered to the viewer for download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutboundFile {
    /// Absolute path of the file.
    pub path: PathBuf,
    /// File name shown to the viewer.
    pub name: String,
    /// Size in bytes when offered.
    pub size: i64,
}

#[derive(Default)]
struct DownloadsState {
    entries: HashMap<String, OutboundFile>,
    order: VecDeque<String>,
}

/// Thread-safe token-to-file map behind `GET /api/files/download?token=`.
#[derive(Clone, Default)]
pub struct DownloadRegistry(Arc<Mutex<DownloadsState>>);

impl DownloadRegistry {
    /// Looks up a download token.
    pub fn get(&self, token: &str) -> Option<OutboundFile> {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.entries.get(token).cloned()
    }

    /// Stores an entry under `token`, keeping at most 8 tokens in FIFO order.
    pub fn insert(&self, token: String, entry: OutboundFile) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        while state.order.len() >= MAX_DOWNLOAD_TOKENS {
            if let Some(oldest) = state.order.pop_front() {
                state.entries.remove(&oldest);
            }
        }
        state.entries.insert(token.clone(), entry);
        state.order.push_back(token);
    }
}

/// A pasteboard change reported to viewers over the data channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardEvent {
    /// A single file was copied; downloadable with `token`.
    File {
        /// File name.
        name: String,
        /// Size in bytes.
        size: i64,
        /// Download token.
        token: String,
    },
    /// Images, rich HTML with media, or other non-text content.
    Rich,
    /// Plain text up to 64 KiB, sent inline.
    Text(String),
    /// Plain text over 64 KiB; the viewer fetches it with `GET /api/clipboard`.
    TextFetch,
}

impl ClipboardEvent {
    /// The JSON message sent to viewers.
    pub fn to_json(&self) -> String {
        let mut out = String::from("{\"type\":");
        match self {
            ClipboardEvent::File { name, size, token } => {
                push_string(&mut out, "clipboard-file");
                out.push_str(",\"name\":");
                push_string(&mut out, name);
                out.push_str(&format!(",\"size\":{size},\"token\":"));
                push_string(&mut out, token);
            }
            ClipboardEvent::Rich => push_string(&mut out, "clipboard-rich"),
            ClipboardEvent::Text(text) => {
                push_string(&mut out, "clipboard-text");
                out.push_str(",\"text\":");
                push_string(&mut out, text);
            }
            ClipboardEvent::TextFetch => {
                push_string(&mut out, "clipboard-text");
                out.push_str(",\"fetch\":true");
            }
        }
        out.push('}');
        out
    }
}

/// Whether `html` holds an `<img`, `<svg`, `<picture`, `<canvas`, `<video` or `<object` tag
/// or a `data:image/` URL (case-insensitive).
pub fn markup_embeds_media(html: &str) -> bool {
    const TAGS: [&str; 6] = ["img", "svg", "picture", "canvas", "video", "object"];
    let lower = html.to_ascii_lowercase();
    if lower.contains("data:image/") {
        return true;
    }
    for (i, _) in lower.match_indices('<') {
        let rest = &lower[i + 1..];
        for tag in TAGS {
            if let Some(after) = rest.strip_prefix(tag) {
                let boundary = match after.chars().next() {
                    None => true,
                    Some(c) => !(c.is_alphanumeric() || c == '_'),
                };
                if boundary {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(target_os = "macos")]
#[path = "clipboard_mac.rs"]
mod platform;
#[cfg(any(target_os = "linux", target_os = "windows"))]
#[path = "linux/clipboard.rs"]
mod platform;

pub use platform::*;
