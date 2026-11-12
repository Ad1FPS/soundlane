//! Release signing key and default update endpoint.
//!
//! The public key is safe to embed in the application. It is the base64 of the
//! minisign public key text file produced by `tauri signer` for the release
//! key. The matching private key never lives in this repository.

/// Base64 of the minisign public key text used to verify release signatures.
pub const UPDATER_PUBKEY_BASE64: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDgwQ0I1NUQ3NDdBNUE4NTUKUldSVnFLVkgxMVhMZ0hJU3I3K01KTERjN3FSa3Y0aEZpTUhmMkwrS1p4bVpxUW8vMjc0UmNlSHEK";

/// Default Tauri-style `latest.json` manifest.
///
/// Releases are looked up through the GitHub `latest/download` redirect so no
/// API token or version number is needed.
pub const DEFAULT_ENDPOINT: &str =
    "https://github.com/Ad1FPS/soundlane/releases/latest/download/latest.json";

/// Environment variable that overrides [`DEFAULT_ENDPOINT`].
///
/// This exists for local testing and for pointing development builds at a
/// staging endpoint. Production code should leave it unset.
pub const ENV_ENDPOINT: &str = "RSM_UPDATE_URL";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_endpoint_points_at_the_soundlane_repository() {
        assert_eq!(
            DEFAULT_ENDPOINT,
            "https://github.com/Ad1FPS/soundlane/releases/latest/download/latest.json"
        );
    }

    #[test]
    fn environment_override_name_stays_internal() {
        assert_eq!(ENV_ENDPOINT, "RSM_UPDATE_URL");
    }
}
