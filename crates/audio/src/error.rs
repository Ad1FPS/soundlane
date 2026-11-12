//! Error type shared by the audio crate.

use thiserror::Error;

/// Errors returned by the audio crate.
#[derive(Debug, Error)]
pub enum AudioError {
    /// A Windows API call failed.
    #[error(transparent)]
    Windows(#[from] windows::core::Error),

    /// A domain-specific error without a Windows error code.
    #[error("{0}")]
    Other(String),
}

/// Convenience alias for results produced by the audio crate.
pub type Result<T> = std::result::Result<T, AudioError>;
