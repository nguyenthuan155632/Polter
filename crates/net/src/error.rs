//! Error types shared by the network helpers.

use std::fmt;

/// Message of the transient "reconnecting" access error.
pub const RECONNECTING_MESSAGE: &str = "Waiting for Tailscale to reconnect...";

/// A Tailscale access failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailnetFault {
    /// User-facing description.
    pub message: String,
    /// True for failures that may clear up on retry (reconnecting, CLI errors).
    pub is_temporary: bool,
}

impl TailnetFault {
    /// Non-transient error with `message`.
    pub fn new(message: impl Into<String>) -> Self {
        TailnetFault {
            message: message.into(),
            is_temporary: false,
        }
    }

    /// Error with an explicit transient flag.
    pub fn with_transient(message: impl Into<String>, is_temporary: bool) -> Self {
        TailnetFault {
            message: message.into(),
            is_temporary,
        }
    }

    /// The transient "Waiting for Tailscale to reconnect..." error.
    pub fn reconnecting() -> Self {
        TailnetFault::with_transient(RECONNECTING_MESSAGE, true)
    }
}

/// A failure carrying the HTTP status the host answers with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformError {
    /// User-facing description.
    pub message: String,
    /// HTTP status code.
    pub status: u16,
}

impl PlatformError {
    /// Error with `message` and `status`.
    pub fn new(message: impl Into<String>, status: u16) -> Self {
        PlatformError {
            message: message.into(),
            status,
        }
    }
}

/// Any error raised by this crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Tailscale access failure.
    Access(TailnetFault),
    /// Failure with an HTTP status.
    Platform(PlatformError),
    /// Operating-system or transport failure (process launch, HTTP request), with its description.
    Io(String),
}

impl Error {
    /// User-facing description.
    pub fn message(&self) -> &str {
        match self {
            Error::Access(e) => &e.message,
            Error::Platform(e) => &e.message,
            Error::Io(m) => m,
        }
    }

    /// True for transient access errors.
    pub fn is_temporary(&self) -> bool {
        matches!(self, Error::Access(e) if e.is_temporary)
    }

    /// HTTP status of a platform error.
    pub fn status(&self) -> Option<u16> {
        match self {
            Error::Platform(e) => Some(e.status),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for Error {}

impl From<TailnetFault> for Error {
    fn from(e: TailnetFault) -> Self {
        Error::Access(e)
    }
}

impl From<PlatformError> for Error {
    fn from(e: PlatformError) -> Self {
        Error::Platform(e)
    }
}

/// Description of an OS error without Rust's " (os error N)" suffix (C `strerror` text).
pub(crate) fn os_error_text(err: &std::io::Error) -> String {
    let text = err.to_string();
    match text.rfind(" (os error ") {
        Some(p) => text[..p].to_owned(),
        None => text,
    }
}

/// Parses a body as a JSON object; anything else is a status-400 error.
pub fn decode_object(data: &[u8]) -> Result<polter_json::Object, PlatformError> {
    polter_json::parse_object(data)
        .ok_or_else(|| PlatformError::new(polter_json::INVALID_OBJECT_MESSAGE, 400))
}
