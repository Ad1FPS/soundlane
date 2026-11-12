//! Checking GitHub Releases for a newer version.

use std::env;

pub use crate::error::{Error, Result};
use crate::keys::{DEFAULT_ENDPOINT, ENV_ENDPOINT};
use crate::manifest::Manifest;
use crate::net;
use crate::version::is_newer;

/// Maximum accepted `latest.json` size.
pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

/// A newer release selected for this platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    /// Candidate version from the manifest.
    pub version: String,
    /// Optional release notes.
    pub notes: Option<String>,
    /// Optional publication timestamp.
    pub pub_date: Option<String>,
    /// Installer URL.
    pub url: String,
    /// Base64 of the installer's minisign `.sig` text.
    pub signature: String,
    /// Manifest platform key that supplied the installer.
    pub platform: String,
}

/// Turn a parsed manifest into an update decision.
///
/// This is pure: it performs no I/O and does not validate the installer URL
/// beyond selecting a platform entry.
pub fn evaluate(manifest: &Manifest, current_version: &str) -> Result<Option<UpdateInfo>> {
    if !is_newer(current_version, &manifest.version)? {
        return Ok(None);
    }

    let (platform, entry) = manifest.select_platform().ok_or(Error::NoPlatform)?;
    Ok(Some(UpdateInfo {
        version: manifest.version.clone(),
        notes: manifest.notes.clone(),
        pub_date: manifest.pub_date.clone(),
        url: entry.url.clone(),
        signature: entry.signature.clone(),
        platform: platform.to_string(),
    }))
}

/// Check the configured endpoint for a newer release.
///
/// The endpoint comes from [`ENV_ENDPOINT`] when set, otherwise from
/// [`DEFAULT_ENDPOINT`].
pub fn check_latest(current_version: &str) -> Result<Option<UpdateInfo>> {
    let endpoint = env::var(ENV_ENDPOINT)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_ENDPOINT.to_string());
    check_at(&endpoint, current_version)
}

/// Check a specific manifest URL for a newer release.
pub fn check_at(endpoint: &str, current_version: &str) -> Result<Option<UpdateInfo>> {
    let url = net::validate_url(endpoint)?;
    let response = net::get_ok(&url)?;
    let body = net::read_capped(response, MAX_MANIFEST_BYTES)?;
    let json = String::from_utf8(body)
        .map_err(|_| Error::Parse("response body is not valid UTF-8".to_string()))?;
    let manifest = Manifest::parse(&json)?;
    evaluate(&manifest, current_version)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::PlatformEntry;
    use std::collections::BTreeMap;

    fn manifest(version: &str) -> Manifest {
        let mut platforms = BTreeMap::new();
        platforms.insert(
            "windows-x86_64-msi".to_string(),
            PlatformEntry {
                signature: "c2ln".to_string(),
                url: "https://example.test/app.msi".to_string(),
            },
        );
        Manifest {
            version: version.to_string(),
            notes: Some("notes".to_string()),
            pub_date: Some("2026-11-09T12:00:00Z".to_string()),
            platforms,
        }
    }

    #[test]
    fn newer_release_is_an_update() {
        let info = evaluate(&manifest("0.2.0"), "0.1.0")
            .expect("valid")
            .expect("an update");
        assert_eq!(info.version, "0.2.0");
        assert_eq!(info.notes.as_deref(), Some("notes"));
        assert_eq!(info.pub_date.as_deref(), Some("2026-11-09T12:00:00Z"));
        assert_eq!(info.url, "https://example.test/app.msi");
        assert_eq!(info.platform, "windows-x86_64-msi");
    }

    #[test]
    fn same_version_is_not_an_update() {
        assert_eq!(evaluate(&manifest("0.1.0"), "0.1.0").expect("valid"), None);
    }

    #[test]
    fn older_version_is_not_an_update() {
        assert_eq!(evaluate(&manifest("0.1.0"), "0.2.0").expect("valid"), None);
    }

    #[test]
    fn newer_release_without_platform_is_an_error() {
        let mut manifest = manifest("0.2.0");
        manifest.platforms.clear();
        assert!(matches!(
            evaluate(&manifest, "0.1.0"),
            Err(Error::NoPlatform)
        ));
    }

    #[test]
    fn invalid_current_version_is_an_error() {
        assert!(matches!(
            evaluate(&manifest("0.2.0"), "nope"),
            Err(Error::Version(_))
        ));
    }

    #[test]
    fn rejects_non_https_remote_endpoint_before_network_access() {
        assert!(matches!(
            check_at("http://example.test/latest.json", "0.1.0"),
            Err(Error::Network(_))
        ));
    }
}
