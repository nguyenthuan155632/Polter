//! Drop-target probing on Linux and Windows. No Linux desktop offers a portable way to ask
//! which folder or application lies under a point (and the Windows host does not ask yet), so
//! every probe answers Downloads (where the viewer's files then go) and paste-at-point reports
//! that it did not paste.

pub use crate::drop_target::{DropTargetResult, DEFAULT_PASTE_SHORTCUT};

/// Drop-target detector and paste-at-point dispatcher. Safe to share between threads.
#[derive(Debug, Default)]
pub struct DropTargetProbe;

impl DropTargetProbe {
    /// Creates a probe.
    pub fn new() -> Self {
        Self
    }

    /// What is under normalized `(unit_x, unit_y)` of `display_id`: always Downloads here.
    pub fn probe(&self, _unit_x: f64, _unit_y: f64, _display_id: u32) -> DropTargetResult {
        DropTargetResult::downloads()
    }

    /// Pasting at a point is not supported here; the files stay on the clipboard.
    pub fn paste_at(&self, _unit_x: f64, _unit_y: f64, _display_id: u32) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_answers_downloads_and_paste_is_refused() {
        let probe = DropTargetProbe::new();
        let found = probe.probe(0.5, 0.5, 0);
        assert_eq!(found.kind, "downloads");
        assert_eq!(found.path, None);
        assert_eq!(
            found.to_json(),
            "{\"kind\":\"downloads\",\"label\":\"Downloads\",\"pasteShortcut\":\"Ctrl+V\"}"
        );
        assert!(!probe.paste_at(0.5, 0.5, 0));
    }
}
