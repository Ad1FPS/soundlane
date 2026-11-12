//! Update checking, verification, and installer launching for Soundlane.
//!
//! The flow is:
//!
//! 1. [`check_latest`] downloads a Tauri-style `latest.json` from GitHub
//!    Releases (or from [`ENV_ENDPOINT`]) and returns an [`UpdateInfo`] when the
//!    release is newer and has a Windows installer.
//! 2. [`download_and_verify`] streams the installer into the local update
//!    directory, verifies its minisign signature with
//!    [`UPDATER_PUBKEY_BASE64`], and renames it into place.
//! 3. [`launch_installer`] starts `msiexec` (or the `.exe`) detached.
//! 4. The application exits so the installer can replace it.
//!
//! All network requests use native TLS (SChannel on Windows). Signatures use
//! the same Tauri/minisign release format as the owner's other applications.
//!
//! ```
//! use mixer_updater::{crate_name, DAILY};
//!
//! assert_eq!(crate_name(), "mixer-updater");
//! assert_eq!(DAILY, 86_400);
//! ```

pub mod check;
pub mod download;
pub mod error;
pub mod install;
pub mod keys;
pub mod manifest;
mod net;
pub mod schedule;
pub mod verify;
pub mod version;

pub use check::{check_at, check_latest, evaluate, UpdateInfo, MAX_MANIFEST_BYTES};
pub use download::{
    cleanup_old_downloads, default_update_dir, download_and_verify, MAX_DOWNLOAD_BYTES,
};
pub use error::{Error, Result};
pub use install::{installer_command, launch_installer};
pub use keys::{DEFAULT_ENDPOINT, ENV_ENDPOINT, UPDATER_PUBKEY_BASE64};
pub use manifest::{Manifest, PlatformEntry};
pub use schedule::{should_check, DAILY};
pub use verify::verify_signature;
pub use version::is_newer;

/// Returns the name of this crate.
pub fn crate_name() -> &'static str {
    env!("CARGO_PKG_NAME")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_name_is_mixer_updater() {
        assert_eq!(crate_name(), "mixer-updater");
    }
}
