//! Shared HTTP client and URL policy.
//!
//! The updater uses `reqwest` with its native-tls backend (SChannel on
//! Windows) and deliberately follows no cookie store.

use std::io::Read;
use std::time::Duration;

use reqwest::blocking::{Client, Response};
use reqwest::redirect::Policy;
use reqwest::Url;

use crate::error::{Error, Result};

/// Total request timeout, including connection setup and the response body.
pub(crate) const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum number of redirects to follow (GitHub's `latest/download` needs
/// one).
pub(crate) const MAX_REDIRECTS: usize = 5;

/// Build a client with the updater's fixed policy.
pub(crate) fn client() -> Result<Client> {
    Client::builder()
        .timeout(HTTP_TIMEOUT)
        .connect_timeout(HTTP_TIMEOUT)
        .redirect(Policy::limited(MAX_REDIRECTS))
        .user_agent(format!("Soundlane-updater/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|err| Error::Network(err.to_string()))
}

/// Validate an update URL.
///
/// HTTPS is required in production. Plain HTTP is accepted only for loopback
/// hosts so integration tests can use a local server.
pub(crate) fn validate_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|err| Error::Network(format!("invalid URL: {err}")))?;
    if url.host_str().is_none() {
        return Err(Error::Network("URL has no host".to_string()));
    }
    match url.scheme() {
        "https" => Ok(url),
        "http" if is_loopback(&url) => Ok(url),
        "http" => Err(Error::Network(
            "plain HTTP is only allowed for localhost test servers".to_string(),
        )),
        scheme => Err(Error::Network(format!("unsupported URL scheme {scheme:?}"))),
    }
}

fn is_loopback(url: &Url) -> bool {
    matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
}

/// Send a GET request and turn non-success statuses into [`Error::Http`].
pub(crate) fn get_ok(url: &Url) -> Result<Response> {
    let response = client()?
        .get(url.clone())
        .send()
        .map_err(|err| Error::Network(err.to_string()))?;
    let status = response.status();
    if !status.is_success() {
        return Err(Error::Http(status.as_u16()));
    }
    Ok(response)
}

/// Read a response body, failing with [`Error::TooLarge`] past `max` bytes.
pub(crate) fn read_capped(response: Response, max: u64) -> Result<Vec<u8>> {
    if let Some(length) = response.content_length() {
        if length > max {
            return Err(Error::TooLarge);
        }
    }

    let mut body = Vec::new();
    response
        .take(max.saturating_add(1))
        .read_to_end(&mut body)
        .map_err(|err| Error::Network(err.to_string()))?;
    if body.len() as u64 > max {
        return Err(Error::TooLarge);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_https() {
        assert!(validate_url("https://example.test/latest.json").is_ok());
    }

    #[test]
    fn accepts_loopback_http() {
        assert!(validate_url("http://127.0.0.1:8080/latest.json").is_ok());
        assert!(validate_url("http://localhost:8080/latest.json").is_ok());
        assert!(validate_url("http://LOCALHOST:8080/latest.json").is_ok());
    }

    #[test]
    fn rejects_remote_http_and_other_schemes() {
        assert!(matches!(
            validate_url("http://example.test/latest.json"),
            Err(Error::Network(_))
        ));
        assert!(matches!(
            validate_url("http://localhost.example.test/latest.json"),
            Err(Error::Network(_))
        ));
        assert!(matches!(
            validate_url("ftp://example.test/latest.json"),
            Err(Error::Network(_))
        ));
    }

    #[test]
    fn rejects_garbage_urls() {
        assert!(matches!(validate_url(""), Err(Error::Network(_))));
        assert!(matches!(validate_url("not a url"), Err(Error::Network(_))));
    }
}
