//! The answer of a drop-target probe, shared by every system.

use crate::json::push_string;

/// Shortcut the viewer shows for pasting.
#[cfg(target_os = "macos")]
pub const DEFAULT_PASTE_SHORTCUT: &str = "\u{2318}V";
/// Shortcut the viewer shows for pasting.
#[cfg(not(target_os = "macos"))]
pub const DEFAULT_PASTE_SHORTCUT: &str = "Ctrl+V";

/// What lies under a point: `kind` is `folder`, `desktop`, `app` or `downloads`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropTargetResult {
    /// `folder`, `desktop`, `app` or `downloads`.
    pub kind: String,
    /// Folder or app name shown to the user.
    pub label: String,
    /// Absolute folder path, for `folder`.
    pub path: Option<String>,
    /// Paste shortcut shown to the user.
    pub paste_keys: String,
}

impl DropTargetResult {
    /// A result without a path and with the default paste shortcut.
    pub fn new(kind: &str, label: &str) -> Self {
        Self {
            kind: kind.to_string(),
            label: label.to_string(),
            path: None,
            paste_keys: DEFAULT_PASTE_SHORTCUT.to_string(),
        }
    }

    /// A result with a path.
    pub fn with_path(kind: &str, label: &str, path: &str) -> Self {
        Self {
            path: Some(path.to_string()),
            ..Self::new(kind, label)
        }
    }

    /// The `/api/drop-target` JSON body: `kind`, `label`, `pasteShortcut` and optional `path`.
    pub fn to_json(&self) -> String {
        let mut out = String::from("{\"kind\":");
        push_string(&mut out, &self.kind);
        out.push_str(",\"label\":");
        push_string(&mut out, &self.label);
        out.push_str(",\"pasteShortcut\":");
        push_string(&mut out, &self.paste_keys);
        if let Some(path) = &self.path {
            out.push_str(",\"path\":");
            push_string(&mut out, path);
        }
        out.push('}');
        out
    }

    pub(crate) fn downloads() -> Self {
        Self::new("downloads", "Downloads")
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn desktop() -> Self {
        Self::new("desktop", "Desktop")
    }
}
