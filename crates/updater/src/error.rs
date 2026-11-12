//! Error type shared by the updater modules.

use std::io;

/// Errors produced while checking, downloading, verifying, or launching an
/// update.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A request could not be completed (connection, TLS, timeout, ...).
    #[error("network error: {0}")]
    Network(String),

    /// The server answered with a non-success HTTP status.
    #[error("HTTP status {0}")]
    Http(u16),

    /// The response body was not a valid update manifest.
    #[error("invalid update manifest: {0}")]
    Parse(String),

    /// The manifest has no installer for this platform.
    #[error("the update has no compatible Windows installer")]
    NoPlatform,

    /// A version string could not be parsed.
    #[error("invalid version: {0}")]
    Version(String),

    /// A signature or public key was malformed or did not verify.
    #[error("signature verification failed: {0}")]
    Signature(String),

    /// A local file operation failed.
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),

    /// The response exceeded the size limit for its purpose.
    #[error("response is larger than the allowed limit")]
    TooLarge,
}

/// Convenience alias used throughout the crate.
pub type Result<T> = std::result::Result<T, Error>;
