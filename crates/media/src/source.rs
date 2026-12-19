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

/// What a lookup of the shared window found.
#[derive(Debug, Clone, PartialEq)]
pub enum WindowLookup {
    /// The window, on screen or set aside (minimised, hidden app, another Space).
    Present(WindowGeometry),
    /// The window left the screen and another window took its place (the user switched to,
    /// opened or closed a native tab).
    Moved(WindowSuccessor),
    /// The window is closed.
    Gone,
}

/// The window that took the shared window's place.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowSuccessor {
    /// Window number.
    pub window: u32,
    /// Owning app's name.
    pub app: String,
    /// Title (untrusted text).
    pub title: String,
    /// Where it is.
    pub geometry: WindowGeometry,
}

/// A change of the shared window the viewer is told about.
#[derive(Debug, Clone, PartialEq)]
pub enum WindowChange {
    /// The window is gone.
    Closed,
    /// The window left the screen.
    Hidden,
    /// The window is back on screen.
    Visible,
    /// The window has a new size, in points.
    Resized(f64, f64),
    /// The session now shows another window in the shared window's place.
    Moved {
        /// The window shown before.
        from: u32,
        /// The window shown now.
        to: WindowSuccessor,
    },
}

/// `text` as a JSON string.
fn json_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

impl WindowChange {
    /// The data-channel message for the viewer.
    pub fn message(&self) -> String {
        match self {
            WindowChange::Closed => r#"{"type":"window","state":"closed"}"#.to_string(),
            WindowChange::Hidden => r#"{"type":"window","state":"hidden"}"#.to_string(),
            WindowChange::Visible => r#"{"type":"window","state":"visible"}"#.to_string(),
            WindowChange::Resized(width, height) => format!(
                r#"{{"type":"window","state":"resized","width":{},"height":{}}}"#,
                width.round() as i64,
                height.round() as i64
            ),
            WindowChange::Moved { from, to } => format!(
                r#"{{"type":"window","state":"moved","from":"{from}","window":{{"id":"{}","app":{},"title":{},"width":{},"height":{}}}}}"#,
                to.window,
                json_text(&to.app),
                json_text(&to.title),
                to.geometry.width.round() as i64,
                to.geometry.height.round() as i64
            ),
        }
    }
}

/// The lock screen or screen saver came or went while a window is shared: the session shows
/// its fallback display meanwhile, so the lock screen can be seen and typed into, and keeps the
/// window to return to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum CoverChange {
    /// The screen is locked or shows the screen saver; the fallback display is shown.
    Locked,
    /// The screen is open again and the window is shown, at its size in points when known.
    Unlocked(Option<(f64, f64)>),
}

impl CoverChange {
    /// The data-channel message for the viewer.
    pub(crate) fn message(&self) -> String {
        match self {
            CoverChange::Locked => r#"{"type":"window","state":"locked"}"#.to_string(),
            CoverChange::Unlocked(Some((width, height))) if *width > 0.0 && *height > 0.0 => {
                format!(
                    r#"{{"type":"window","state":"unlocked","width":{},"height":{}}}"#,
                    width.round() as i64,
                    height.round() as i64
                )
            }
            CoverChange::Unlocked(_) => r#"{"type":"window","state":"unlocked"}"#.to_string(),
        }
    }
}

/// What the capture of a session should show: its source, or the fallback display of a shared
/// window while the screen is covered.
pub(crate) fn wanted_capture(source: CaptureSource, covered: bool) -> CaptureSource {
    if covered {
        CaptureSource::Display(source.display_id())
    } else {
        source
    }
}

/// Whether a data-channel message may switch tabs (a button or key, or any JSON message), so
/// that the window watch looks again at once.
pub(crate) fn wakes_window_watch(data: &[u8]) -> bool {
    matches!(data.first(), Some(0x02 | 0x03 | 0x05 | 0x06 | b'{'))
}

/// Looks the window up this many times in a row without finding it before calling it closed.
const CLOSED_AFTER_MISSES: u32 = 2;
/// Sees the window off screen this many times in a row before calling it hidden: a tab switch
/// shows the next tab a moment after the old one left the screen.
const HIDDEN_AFTER: u32 = 2;

/// Follows one shared window from periodic lookups and reports what changed.
#[derive(Debug, Clone)]
pub(crate) struct WindowTracker {
    window: u32,
    size: (f64, f64),
    on_screen: bool,
    misses: u32,
    off_screen: u32,
}

impl WindowTracker {
    /// A tracker for window `window` last seen at `size` points and on screen.
    pub(crate) fn new(window: u32, size: (f64, f64)) -> WindowTracker {
        WindowTracker {
            window,
            size,
            on_screen: true,
            misses: 0,
            off_screen: 0,
        }
    }

    /// The window followed now.
    pub(crate) fn window(&self) -> u32 {
        self.window
    }

    /// Takes one lookup and returns the changes since the previous one.
    pub(crate) fn observe(&mut self, seen: WindowLookup) -> Vec<WindowChange> {
        let seen = match seen {
            WindowLookup::Gone => {
                self.misses += 1;
                return if self.misses == CLOSED_AFTER_MISSES {
                    vec![WindowChange::Closed]
                } else {
                    Vec::new()
                };
            }
            WindowLookup::Moved(to) => {
                self.misses = 0;
                self.off_screen = 0;
                self.on_screen = true;
                self.size = (to.geometry.width, to.geometry.height);
                let from = std::mem::replace(&mut self.window, to.window);
                return vec![WindowChange::Moved { from, to }];
            }
            WindowLookup::Present(seen) => seen,
        };
        self.misses = 0;
        let mut changes = Vec::new();
        if seen.on_screen {
            self.off_screen = 0;
            if !self.on_screen {
                self.on_screen = true;
                changes.push(WindowChange::Visible);
            }
        } else {
            self.off_screen += 1;
            if self.on_screen && self.off_screen >= HIDDEN_AFTER {
                self.on_screen = false;
                changes.push(WindowChange::Hidden);
            }
            return changes;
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

    fn at(width: f64, height: f64, on_screen: bool) -> WindowLookup {
        WindowLookup::Present(WindowGeometry {
            x: 10.0,
            y: 20.0,
            width,
            height,
            on_screen,
        })
    }

    fn tab(window: u32, width: f64, height: f64) -> WindowSuccessor {
        WindowSuccessor {
            window,
            app: "Ghostty".into(),
            title: "~/work".into(),
            geometry: WindowGeometry {
                x: 0.0,
                y: 39.0,
                width,
                height,
                on_screen: true,
            },
        }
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
        let mut tracker = WindowTracker::new(1, (800.0, 600.0));
        assert!(tracker.observe(at(800.0, 600.0, true)).is_empty());
        assert!(tracker.observe(at(800.4, 600.0, true)).is_empty());
        assert_eq!(
            tracker.observe(at(390.0, 844.0, true)),
            vec![WindowChange::Resized(390.0, 844.0)]
        );
        // Off screen once is not hidden yet (a tab switch looks like that for a moment).
        assert!(tracker.observe(at(390.0, 844.0, false)).is_empty());
        assert_eq!(
            tracker.observe(at(390.0, 844.0, false)),
            vec![WindowChange::Hidden]
        );
        assert!(tracker.observe(at(390.0, 844.0, false)).is_empty());
        assert_eq!(
            tracker.observe(at(500.0, 844.0, true)),
            vec![WindowChange::Visible, WindowChange::Resized(500.0, 844.0)]
        );
        // One missed lookup is not enough; the second is, and it is reported once.
        assert!(tracker.observe(WindowLookup::Gone).is_empty());
        assert_eq!(
            tracker.observe(WindowLookup::Gone),
            vec![WindowChange::Closed]
        );
        assert!(tracker.observe(WindowLookup::Gone).is_empty());
    }

    #[test]
    fn a_found_window_resets_the_misses() {
        let mut tracker = WindowTracker::new(1, (800.0, 600.0));
        assert!(tracker.observe(WindowLookup::Gone).is_empty());
        assert!(tracker.observe(at(800.0, 600.0, true)).is_empty());
        assert!(tracker.observe(WindowLookup::Gone).is_empty());
    }

    #[test]
    fn tab_switches_move_without_hidden_or_closed() {
        let mut tracker = WindowTracker::new(1, (420.0, 879.0));
        assert!(tracker.observe(at(420.0, 879.0, false)).is_empty());
        assert_eq!(
            tracker.observe(WindowLookup::Moved(tab(2, 420.0, 879.0))),
            vec![WindowChange::Moved {
                from: 1,
                to: tab(2, 420.0, 879.0)
            }]
        );
        // Rapid switching: each move starts from the window shown last.
        assert_eq!(
            tracker.observe(WindowLookup::Moved(tab(3, 420.0, 851.0))),
            vec![WindowChange::Moved {
                from: 2,
                to: tab(3, 420.0, 851.0)
            }]
        );
        // The new tab's size is the baseline: no resize reported for it.
        assert!(tracker.observe(at(420.0, 851.0, true)).is_empty());
        assert!(tracker.observe(at(420.0, 851.0, false)).is_empty());
        assert_eq!(
            tracker.observe(WindowLookup::Moved(tab(1, 420.0, 851.0))),
            vec![WindowChange::Moved {
                from: 3,
                to: tab(1, 420.0, 851.0)
            }]
        );
    }

    #[test]
    fn presses_and_keys_wake_the_watch() {
        assert!(wakes_window_watch(&[0x02, 0]));
        assert!(wakes_window_watch(&[0x06, 0]));
        assert!(wakes_window_watch(br#"{"type":"text"}"#));
        assert!(!wakes_window_watch(&[0x01, 0]));
        assert!(!wakes_window_watch(&[0x04, 0]));
        assert!(!wakes_window_watch(b"video-ready"));
        assert!(!wakes_window_watch(b""));
    }

    #[test]
    fn a_covered_screen_shows_the_fallback_display() {
        let window = CaptureSource::Window {
            window: 42,
            display: 1,
        };
        assert_eq!(wanted_capture(window, true), CaptureSource::Display(1));
        assert_eq!(wanted_capture(window, false), window);
        assert_eq!(
            wanted_capture(CaptureSource::Display(3), true),
            CaptureSource::Display(3)
        );
    }

    #[test]
    fn cover_messages() {
        assert_eq!(
            CoverChange::Locked.message(),
            r#"{"type":"window","state":"locked"}"#
        );
        assert_eq!(
            CoverChange::Unlocked(Some((390.4, 843.6))).message(),
            r#"{"type":"window","state":"unlocked","width":390,"height":844}"#
        );
        assert_eq!(
            CoverChange::Unlocked(None).message(),
            r#"{"type":"window","state":"unlocked"}"#
        );
        assert_eq!(
            CoverChange::Unlocked(Some((0.0, 0.0))).message(),
            r#"{"type":"window","state":"unlocked"}"#
        );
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
        let mut to = tab(456, 420.2, 879.0);
        to.title = "say \"hi\"\\\n".into();
        assert_eq!(
            WindowChange::Moved { from: 123, to }.message(),
            r#"{"type":"window","state":"moved","from":"123","window":{"id":"456","app":"Ghostty","title":"say \"hi\"\\\n","width":420,"height":879}}"#
        );
    }
}
