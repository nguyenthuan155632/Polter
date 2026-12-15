//! Error type shared by capture, encoding and the engine.

use std::fmt;

/// Failure of a capture, encode or session operation; `Display` gives the user-facing message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaError {
    /// "Session closed."
    SessionClosed,
    /// "The selected display is no longer available."
    DisplayUnavailable,
    /// "Capture stream is not configured."
    CaptureNotConfigured,
    /// "Capture stream is not active."
    CaptureNotActive,
    /// "Display not found."
    DisplayNotFound,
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
            MediaError::SessionClosed => f.write_str("Session closed."),
            MediaError::DisplayUnavailable => {
                f.write_str("The selected display is no longer available.")
            }
            MediaError::CaptureNotConfigured => f.write_str("Capture stream is not configured."),
            MediaError::CaptureNotActive => f.write_str("Capture stream is not active."),
            MediaError::DisplayNotFound => f.write_str("Display not found."),
            MediaError::Cancelled => f.write_str("The operation was cancelled."),
            MediaError::BackendNotRegistered(kind) => {
                write!(f, "Media backend '{kind}' is not registered.")
            }
            MediaError::System(text) | MediaError::Message(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for MediaError {}
