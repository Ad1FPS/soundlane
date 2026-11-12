//! Streaming download and signature verification.

use std::env;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use reqwest::Url;

use crate::check::UpdateInfo;
pub use crate::error::{Error, Result};
use crate::net;
use crate::verify::verify_signature;

/// Maximum installer size accepted by the updater.
pub const MAX_DOWNLOAD_BYTES: u64 = 150 * 1024 * 1024;

/// Downloads older than this are removed by [`cleanup_old_downloads`].
const OLD_DOWNLOAD_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

const READ_BUFFER_SIZE: usize = 64 * 1024;

/// Download an installer and verify its minisign signature.
///
/// The response streams into `<dest_dir>/<file>.part`, with progress reported
/// as `(bytes_so_far, total)`. After the signature verifies, the file is
/// renamed to its final name. On any failure both the partial and final paths
/// are removed.
pub fn download_and_verify(
    info: &UpdateInfo,
    dest_dir: &Path,
    pubkey_b64: &str,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<PathBuf> {
    let url = net::validate_url(&info.url)?;
    let file_name = installer_file_name(&url)?;
    fs::create_dir_all(dest_dir)?;

    let final_path = dest_dir.join(&file_name);
    let part_path = dest_dir.join(format!("{file_name}.part"));

    // Do not leave a previous download behind if this attempt fails.
    let _ = fs::remove_file(&final_path);

    let result = download_to_part(&url, &part_path, progress)
        .and_then(|()| fs::read(&part_path).map_err(Error::from))
        .and_then(|bytes| verify_signature(&bytes, &info.signature, pubkey_b64))
        .and_then(|()| fs::rename(&part_path, &final_path).map_err(Error::from));

    if result.is_err() {
        let _ = fs::remove_file(&part_path);
        let _ = fs::remove_file(&final_path);
    }
    result.map(|()| final_path)
}

fn download_to_part(
    url: &Url,
    part_path: &Path,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<()> {
    let response = net::get_ok(url)?;
    let total = response.content_length();
    if total.is_some_and(|length| length > MAX_DOWNLOAD_BYTES) {
        return Err(Error::TooLarge);
    }

    progress(0, total);
    let mut file = File::create(part_path)?;
    let mut reader = response.take(MAX_DOWNLOAD_BYTES.saturating_add(1));
    let mut buffer = [0u8; READ_BUFFER_SIZE];
    let mut written = 0u64;

    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|err| Error::Network(err.to_string()))?;
        if read == 0 {
            break;
        }
        written = written.checked_add(read as u64).ok_or(Error::TooLarge)?;
        if written > MAX_DOWNLOAD_BYTES {
            return Err(Error::TooLarge);
        }
        file.write_all(&buffer[..read])?;
        progress(written, total);
    }
    file.flush()?;

    if let Some(total) = total {
        if written != total {
            return Err(Error::Network(format!(
                "download was truncated: expected {total} bytes, got {written}"
            )));
        }
    }
    Ok(())
}

/// Extract and validate an installer file name from its URL.
///
/// Only the last path segment is used. It must consist of ASCII letters,
/// digits, `.`, `_`, and `-`, and must end in `.msi` or `.exe`.
fn installer_file_name(url: &Url) -> Result<String> {
    let name = url
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .unwrap_or("");
    if name.is_empty() {
        return Err(Error::Network(
            "installer URL does not contain a file name".to_string(),
        ));
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        return Err(Error::Network(
            "installer file name contains unsupported characters".to_string(),
        ));
    }
    if !name.ends_with(".msi") && !name.ends_with(".exe") {
        return Err(Error::Network(
            "installer file name must end with .msi or .exe".to_string(),
        ));
    }
    Ok(name.to_string())
}

/// Default directory for staged installers:
/// `%LOCALAPPDATA%\Soundlane\updates`.
pub fn default_update_dir() -> Option<PathBuf> {
    let local_app_data = env::var_os("LOCALAPPDATA")?;
    if local_app_data.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(local_app_data)
            .join("Soundlane")
            .join("updates"),
    )
}

/// Remove files in `dir` older than seven days, ignoring all errors.
pub fn cleanup_old_downloads(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        let Ok(age) = now.duration_since(modified) else {
            continue;
        };
        if age > OLD_DOWNLOAD_AGE {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(raw: &str) -> Url {
        Url::parse(raw).expect("valid test URL")
    }

    #[test]
    fn accepts_msi_and_exe_file_names() {
        assert_eq!(
            installer_file_name(&url(
                "https://example.test/releases/Soundlane_0.1.0_x64.msi"
            ))
            .expect("valid"),
            "Soundlane_0.1.0_x64.msi"
        );
        assert_eq!(
            installer_file_name(&url("https://example.test/releases/app_1.2.3-x64.msi"))
                .expect("valid"),
            "app_1.2.3-x64.msi"
        );
        assert_eq!(
            installer_file_name(&url("https://example.test/setup.exe?download=1")).expect("valid"),
            "setup.exe"
        );
    }

    #[test]
    fn ignores_query_and_earlier_segments() {
        assert_eq!(
            installer_file_name(&url("https://example.test/v1.0/win/My.App.msi?token=x"))
                .expect("valid"),
            "My.App.msi"
        );
    }

    #[test]
    fn rejects_other_extensions() {
        assert!(installer_file_name(&url("https://example.test/payload.bin")).is_err());
        assert!(installer_file_name(&url("https://example.test/app.msi.sha256")).is_err());
    }

    #[test]
    fn rejects_missing_or_unsafe_names() {
        assert!(installer_file_name(&url("https://example.test/")).is_err());
        assert!(installer_file_name(&url("https://example.test/releases/")).is_err());
        assert!(installer_file_name(&url("https://example.test/..%5Cevil.msi")).is_err());
        assert!(installer_file_name(&url("https://example.test/bad%20name.msi")).is_err());
    }

    #[test]
    fn cleanup_missing_directory_is_harmless() {
        let path = Path::new(r"target\test-tmp\updater-does-not-exist");
        cleanup_old_downloads(path);
    }

    #[test]
    fn default_update_dir_uses_local_app_data() {
        if let Some(path) = default_update_dir() {
            assert!(path.ends_with(Path::new("Soundlane").join("updates")));
        }
    }
}
