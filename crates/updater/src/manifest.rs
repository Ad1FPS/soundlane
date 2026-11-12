//! Tauri-style `latest.json` update manifest.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// Platform keys preferred by the updater, most specific first.
const PREFERRED_PLATFORMS: [&str; 3] = [
    "windows-x86_64-msi",
    "windows-x86_64-nsis",
    "windows-x86_64",
];

/// A parsed `latest.json` manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Latest released version, for example `0.2.0`.
    pub version: String,
    /// Optional release notes.
    #[serde(default)]
    pub notes: Option<String>,
    /// Optional RFC 3339 publication timestamp.
    #[serde(default)]
    pub pub_date: Option<String>,
    /// Installers keyed by Tauri platform identifier.
    #[serde(default)]
    pub platforms: BTreeMap<String, PlatformEntry>,
}

/// One downloadable installer in a [`Manifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformEntry {
    /// Base64 of the whole minisign `.sig` text file.
    pub signature: String,
    /// HTTPS URL of the installer.
    pub url: String,
}

impl Manifest {
    /// Parse a manifest from JSON text.
    pub fn parse(json: &str) -> Result<Self> {
        serde_json::from_str(json).map_err(|err| Error::Parse(err.to_string()))
    }

    /// Select the best Windows installer entry.
    ///
    /// MSI is preferred over NSIS over the generic platform key.
    pub fn select_platform(&self) -> Option<(&str, &PlatformEntry)> {
        for key in PREFERRED_PLATFORMS {
            if let Some(entry) = self.platforms.get(key) {
                return Some((key, entry));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = r#"{
        "version": "0.2.0",
        "notes": "Fixes and polish",
        "pub_date": "2026-11-09T12:00:00Z",
        "platforms": {
            "windows-x86_64-msi": {
                "signature": "c2lnbmF0dXJl",
                "url": "https://example.test/app.msi"
            }
        }
    }"#;

    #[test]
    fn parses_full_manifest() {
        let manifest = Manifest::parse(FULL).expect("valid manifest");
        assert_eq!(manifest.version, "0.2.0");
        assert_eq!(manifest.notes.as_deref(), Some("Fixes and polish"));
        assert_eq!(manifest.pub_date.as_deref(), Some("2026-11-09T12:00:00Z"));
        assert_eq!(manifest.platforms.len(), 1);
    }

    #[test]
    fn notes_and_pub_date_are_optional() {
        let manifest =
            Manifest::parse(r#"{"version":"1.2.3","platforms":{}}"#).expect("valid manifest");
        assert_eq!(manifest.notes, None);
        assert_eq!(manifest.pub_date, None);
        assert!(manifest.platforms.is_empty());
    }

    #[test]
    fn rejects_malformed_json() {
        assert!(matches!(Manifest::parse("{not json"), Err(Error::Parse(_))));
    }

    #[test]
    fn rejects_missing_version() {
        assert!(matches!(
            Manifest::parse(r#"{"platforms":{}}"#),
            Err(Error::Parse(_))
        ));
    }

    #[test]
    fn prefers_msi_then_nsis_then_generic() {
        let manifest = Manifest::parse(
            r#"{
                "version": "1.0.0",
                "platforms": {
                    "windows-x86_64": {"signature": "g", "url": "https://example.test/app.exe"},
                    "windows-x86_64-nsis": {"signature": "n", "url": "https://example.test/setup.exe"},
                    "windows-x86_64-msi": {"signature": "m", "url": "https://example.test/app.msi"}
                }
            }"#,
        )
        .expect("valid manifest");
        let (key, entry) = manifest.select_platform().expect("a platform");
        assert_eq!(key, "windows-x86_64-msi");
        assert_eq!(entry.url, "https://example.test/app.msi");
    }

    #[test]
    fn falls_back_to_nsis() {
        let manifest = Manifest::parse(
            r#"{
                "version": "1.0.0",
                "platforms": {
                    "windows-x86_64": {"signature": "g", "url": "https://example.test/app.exe"},
                    "windows-x86_64-nsis": {"signature": "n", "url": "https://example.test/setup.exe"}
                }
            }"#,
        )
        .expect("valid manifest");
        let (key, _) = manifest.select_platform().expect("a platform");
        assert_eq!(key, "windows-x86_64-nsis");
    }

    #[test]
    fn falls_back_to_generic() {
        let manifest = Manifest::parse(
            r#"{
                "version": "1.0.0",
                "platforms": {
                    "windows-x86_64": {"signature": "g", "url": "https://example.test/app.exe"}
                }
            }"#,
        )
        .expect("valid manifest");
        let (key, _) = manifest.select_platform().expect("a platform");
        assert_eq!(key, "windows-x86_64");
    }

    #[test]
    fn ignores_unrelated_platforms() {
        let manifest = Manifest::parse(
            r#"{
                "version": "1.0.0",
                "platforms": {
                    "darwin-x86_64": {"signature": "g", "url": "https://example.test/app.dmg"}
                }
            }"#,
        )
        .expect("valid manifest");
        assert!(manifest.select_platform().is_none());
    }
}
