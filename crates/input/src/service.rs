//! The error of registering the privileged helper, shared by every system.

/// Why the helper could not be registered or unregistered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DaemonServiceError {
    /// The service object could not be created.
    Unavailable,
    /// The system refused, with its description.
    Failed(String),
}

impl std::fmt::Display for DaemonServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DaemonServiceError::Unavailable => f.write_str("launch daemon service unavailable"),
            DaemonServiceError::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for DaemonServiceError {}
