//! What a session captures and drives: a whole display, or one window with the display the
//! session falls back to when the window goes away; and the window watch that follows the
//! shared window's size, visibility and lifetime.

/// What a session captures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureSource {
    /// A whole display.
    Display(u32),
    /// One window (`CGWindowID` on macOS); `display` is the fallback display.
    Window {
        /// Window number.
        window: u32,
        /// Display the session returns to when the window closes.
        display: u32,
    },
}

impl CaptureSource {
    /// The captured display, or the fallback display of a window.
    pub fn display_id(self) -> u32 {
        match self {
            CaptureSource::Display(display) | CaptureSource::Window { display, .. } => display,
        }
    }

    /// The shared window, if any.
    pub fn window_id(self) -> Option<u32> {
        match self {
            CaptureSource::Display(_) => None,
            CaptureSource::Window { window, .. } => Some(window),
        }
    }
}

/// Where a window is, in global points (top-left origin), and whether it is on screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowGeometry {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
    /// Shown on screen (false while minimised, hidden or on another Space).
    pub on_screen: bool,
}

/// A change of the shared window the viewer is told about.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WindowChange {
    /// The window is gone.
    Closed,
    /// The window left the screen.
    Hidden,
    /// The window is back on screen.
    Visible,
    /// The window has a new size, in points.
    Resized(f64, f64),
}

impl WindowChange {
    /// The data-channel message for the viewer.
    pub fn message(self) -> String {
        match self {
            WindowChange::Closed => r#"{"type":"window","state":"closed"}"#.to_string(),
            WindowChange::Hidden => r#"{"type":"window","state":"hidden"}"#.to_string(),
            WindowChange::Visible => r#"{"type":"window","state":"visible"}"#.to_string(),
            WindowChange::Resized(width, height) => format!(
                r#"{{"type":"window","state":"resized","width":{},"height":{}}}"#,
                width.round() as i64,
                height.round() as i64
            ),
        }
    }
}

/// Looks the window up this many times in a row without finding it before calling it closed.
const CLOSED_AFTER_MISSES: u32 = 2;

/// Follows one shared window from periodic lookups and reports what changed.
#[derive(Debug, Clone)]
pub(crate) struct WindowTracker {
    size: (f64, f64),
    on_screen: bool,
    misses: u32,
}

impl WindowTracker {
    /// A tracker for a window last seen at `size` points and on screen.
    pub(crate) fn new(size: (f64, f64)) -> WindowTracker {
        WindowTracker {
            size,
            on_screen: true,
            misses: 0,
        }
    }

    /// Takes one lookup (`None`: not found) and returns the changes since the previous one.
    pub(crate) fn observe(&mut self, seen: Option<WindowGeometry>) -> Vec<WindowChange> {
        let Some(seen) = seen else {
            self.misses += 1;
            return if self.misses == CLOSED_AFTER_MISSES {
                vec![WindowChange::Closed]
            } else {
                Vec::new()
            };
        };
        self.misses = 0;
        let mut changes = Vec::new();
        if seen.on_screen != self.on_screen {
            self.on_screen = seen.on_screen;
            changes.push(if seen.on_screen {
                WindowChange::Visible
            } else {
                WindowChange::Hidden
            });
        }
        let resized =
            (seen.width - self.size.0).abs() >= 1.0 || (seen.height - self.size.1).abs() >= 1.0;
        if resized && seen.width > 0.0 && seen.height > 0.0 {
            self.size = (seen.width, seen.height);
            changes.push(WindowChange::Resized(seen.width, seen.height));
        }
        changes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(width: f64, height: f64, on_screen: bool) -> Option<WindowGeometry> {
        Some(WindowGeometry {
            x: 10.0,
            y: 20.0,
            width,
            height,
            on_screen,
        })
    }

    #[test]
    fn sources_name_their_display_and_window() {
        assert_eq!(CaptureSource::Display(3).display_id(), 3);
        assert_eq!(CaptureSource::Display(3).window_id(), None);
        let window = CaptureSource::Window {
            window: 42,
            display: 1,
        };
        assert_eq!(window.display_id(), 1);
        assert_eq!(window.window_id(), Some(42));
    }

    #[test]
    fn tracker_reports_resizes_visibility_and_closing() {
        let mut tracker = WindowTracker::new((800.0, 600.0));
        assert!(tracker.observe(at(800.0, 600.0, true)).is_empty());
        assert!(tracker.observe(at(800.4, 600.0, true)).is_empty());
        assert_eq!(
            tracker.observe(at(390.0, 844.0, true)),
            vec![WindowChange::Resized(390.0, 844.0)]
        );
        assert_eq!(
            tracker.observe(at(390.0, 844.0, false)),
            vec![WindowChange::Hidden]
        );
        assert_eq!(
            tracker.observe(at(500.0, 844.0, true)),
            vec![WindowChange::Visible, WindowChange::Resized(500.0, 844.0)]
        );
        // One missed lookup is not enough; the second is, and it is reported once.
        assert!(tracker.observe(None).is_empty());
        assert_eq!(tracker.observe(None), vec![WindowChange::Closed]);
        assert!(tracker.observe(None).is_empty());
    }

    #[test]
    fn a_found_window_resets_the_misses() {
        let mut tracker = WindowTracker::new((800.0, 600.0));
        assert!(tracker.observe(None).is_empty());
        assert!(tracker.observe(at(800.0, 600.0, true)).is_empty());
        assert!(tracker.observe(None).is_empty());
    }

    #[test]
    fn window_messages() {
        assert_eq!(
            WindowChange::Closed.message(),
            r#"{"type":"window","state":"closed"}"#
        );
        assert_eq!(
            WindowChange::Hidden.message(),
            r#"{"type":"window","state":"hidden"}"#
        );
        assert_eq!(
            WindowChange::Visible.message(),
            r#"{"type":"window","state":"visible"}"#
        );
        assert_eq!(
            WindowChange::Resized(390.4, 843.6).message(),
            r#"{"type":"window","state":"resized","width":390,"height":844}"#
        );
    }
}
