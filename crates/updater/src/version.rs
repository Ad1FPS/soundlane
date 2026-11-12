//! Version comparison for update candidates.

use crate::error::{Error, Result};

/// Return `true` when `candidate` is a strictly newer semantic version than
/// `current`.
///
/// A single leading `v`/`V` is accepted because Git tags commonly carry one.
/// Pre-release versions sort before the matching release, and invalid versions
/// produce an error instead of being guessed at.
pub fn is_newer(current: &str, candidate: &str) -> Result<bool> {
    let current = parse_version(current)?;
    let candidate = parse_version(candidate)?;
    Ok(candidate > current)
}

fn parse_version(raw: &str) -> Result<semver::Version> {
    let text = raw.strip_prefix('v').unwrap_or(raw);
    semver::Version::parse(text)
        .map_err(|err| Error::Version(format!("{raw:?} is not a semantic version: {err}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_numbers_compare_numerically() {
        assert!(is_newer("0.1.9", "0.1.10").expect("valid versions"));
        assert!(!is_newer("0.1.10", "0.1.9").expect("valid versions"));
    }

    #[test]
    fn accepts_v_prefix() {
        assert!(is_newer("v0.1.0", "v0.2.0").expect("valid versions"));
        assert!(is_newer("0.1.0", "v0.2.0").expect("valid versions"));
        assert!(!is_newer("v0.2.0", "0.2.0").expect("valid versions"));
    }

    #[test]
    fn release_is_newer_than_its_prerelease() {
        assert!(is_newer("1.0.0-beta.1", "1.0.0").expect("valid versions"));
        assert!(!is_newer("1.0.0", "1.0.0-beta.1").expect("valid versions"));
        assert!(is_newer("1.0.0-beta.1", "1.0.0-beta.2").expect("valid versions"));
    }

    #[test]
    fn equal_versions_are_not_newer() {
        assert!(!is_newer("0.2.0", "0.2.0").expect("valid versions"));
        assert!(!is_newer("v0.2.0", "0.2.0").expect("valid versions"));
    }

    #[test]
    fn older_candidate_is_not_newer() {
        assert!(!is_newer("0.2.0", "0.1.9").expect("valid versions"));
    }

    #[test]
    fn invalid_current_version_errors() {
        assert!(matches!(
            is_newer("not-a-version", "1.0.0"),
            Err(Error::Version(_))
        ));
    }

    #[test]
    fn invalid_candidate_version_errors() {
        assert!(matches!(is_newer("1.0.0", "1.0"), Err(Error::Version(_))));
        assert!(matches!(is_newer("", "1.0.0"), Err(Error::Version(_))));
    }
}
