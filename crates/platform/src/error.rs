//! Error type shared by the platform crate.

use thiserror::Error;

/// Errors returned by the platform crate.
#[derive(Debug, Error)]
pub enum PlatformError {
    /// A Windows API call failed.
    #[error(transparent)]
    Windows(#[from] windows::core::Error),

    /// A domain-specific error without a Windows error code.
    #[error("{0}")]
    Other(String),
}

/// Convenience alias for results produced by the platform crate.
pub type Result<T> = std::result::Result<T, PlatformError>;
