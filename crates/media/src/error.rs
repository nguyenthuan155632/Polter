//! Error type shared by capture, encoding and the engine.

use std::fmt;

/// Failure of a capture, encode or session operation; `Display` gives the user-facing message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaError {
    /// "The session has ended."
    SessionClosed,
    /// "That display has been disconnected."
    DisplayUnavailable,
    /// "Screen capture has not been set up."
    CaptureNotConfigured,
    /// "Screen capture is not running."
    CaptureNotActive,
    /// "No such display."
    DisplayNotFound,
    /// "That window is no longer open."
    WindowNotFound,
    /// The surrounding operation was cancelled before it finished.
    Cancelled,
    /// "Media backend '<kind>' is not registered."
    BackendNotRegistered(String),
    /// A system framework reported an error; holds its localized description.
    System(String),
    /// Any other message, e.g. raised by a transport or an engine hook.
    Message(String),
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MediaError::SessionClosed => f.write_str("The session has ended."),
            MediaError::DisplayUnavailable => f.write_str("That display has been disconnected."),
            MediaError::CaptureNotConfigured => f.write_str("Screen capture has not been set up."),
            MediaError::CaptureNotActive => f.write_str("Screen capture is not running."),
            MediaError::DisplayNotFound => f.write_str("No such display."),
            MediaError::WindowNotFound => f.write_str("That window is no longer open."),
            MediaError::Cancelled => f.write_str("The operation was cancelled."),
            MediaError::BackendNotRegistered(kind) => {
                write!(f, "Media backend '{kind}' is not registered.")
            }
            MediaError::System(text) | MediaError::Message(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for MediaError {}
