//! Cursor shapes on Windows: the capture reports the CSS name of a stock system cursor
//! (`default` for an application's own image), and the viewer shows it as its local cursor.
//! Desktop Duplication never draws the cursor into the picture, so the cursor is never in the
//! video.

use std::sync::Mutex;

static LAST_SHAPE: Mutex<&'static str> = Mutex::new("default");

/// Records the shape the newest capture reported.
pub(crate) fn note_shape(shape: &'static str) {
    *LAST_SHAPE.lock().unwrap_or_else(|p| p.into_inner()) = shape;
}

/// CSS cursor name of the cursor last reported by a capture (`default` when none runs).
pub fn sample_cursor() -> &'static str {
    *LAST_SHAPE.lock().unwrap_or_else(|p| p.into_inner())
}
