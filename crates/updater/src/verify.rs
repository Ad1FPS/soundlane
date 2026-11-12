//! Minisign signature verification for update payloads.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use minisign_verify::{PublicKey, Signature};

use crate::error::{Error, Result};

/// Verify a base64-encoded Tauri minisign signature over `data`.
///
/// `signature_b64` and `pubkey_b64` are the base64 encodings of the entire
/// `.sig` and public key text files, matching Tauri's `latest.json` format.
/// The signature must be a pre-hashed (non-legacy) minisign signature.
pub fn verify_signature(data: &[u8], signature_b64: &str, pubkey_b64: &str) -> Result<()> {
    if data.is_empty() {
        return Err(Error::Signature("the payload is empty".to_string()));
    }
    if signature_b64.trim().is_empty() {
        return Err(Error::Signature("the signature is empty".to_string()));
    }
    if pubkey_b64.trim().is_empty() {
        return Err(Error::Signature("the public key is empty".to_string()));
    }

    let signature_text = decode_base64_text(signature_b64, "signature")?;
    let pubkey_text = decode_base64_text(pubkey_b64, "public key")?;

    // The public key text has an untrusted comment line followed by the key
    // line. minisign-verify 0.3's `decode` wants both lines, while
    // `from_base64` takes exactly the key line, so pick the last non-empty
    // line and use that constructor.
    let pubkey_line = pubkey_text
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .ok_or_else(|| Error::Signature("the public key is empty".to_string()))?;

    let public_key = PublicKey::from_base64(pubkey_line)
        .map_err(|err| Error::Signature(format!("invalid public key: {err}")))?;
    let signature = Signature::decode(&signature_text)
        .map_err(|err| Error::Signature(format!("invalid signature: {err}")))?;
    public_key
        .verify(data, &signature, false)
        .map_err(|err| Error::Signature(err.to_string()))
}

fn decode_base64_text(encoded: &str, label: &str) -> Result<String> {
    // Base64 produced by `tauri signer` is normally one line, but tolerating
    // line wrapping makes hand-edited test manifests less brittle.
    let compact: String = encoded
        .chars()
        .filter(|ch| !ch.is_ascii_whitespace())
        .collect();
    let bytes = STANDARD
        .decode(compact)
        .map_err(|_| Error::Signature(format!("the {label} is not valid base64")))?;
    String::from_utf8(bytes)
        .map_err(|_| Error::Signature(format!("the {label} is not valid UTF-8")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::UPDATER_PUBKEY_BASE64;

    const PAYLOAD: &[u8] = include_bytes!("../tests/fixtures/payload.bin");
    const SIGNATURE_B64: &str = include_str!("../tests/fixtures/payload.bin.sig");
    const PUBKEY_B64: &str = include_str!("../tests/fixtures/test-pubkey.txt");

    fn signature() -> &'static str {
        SIGNATURE_B64.trim()
    }

    fn pubkey() -> &'static str {
        PUBKEY_B64.trim()
    }

    #[test]
    fn verifies_valid_signature() {
        verify_signature(PAYLOAD, signature(), pubkey()).expect("fixture signature must verify");
    }

    #[test]
    fn rejects_flipped_payload_byte() {
        let mut tampered = PAYLOAD.to_vec();
        tampered[0] ^= 0x01;
        assert!(matches!(
            verify_signature(&tampered, signature(), pubkey()),
            Err(Error::Signature(_))
        ));
    }

    #[test]
    fn rejects_signature_for_different_data() {
        let mut other = PAYLOAD.to_vec();
        other.extend_from_slice(b"different");
        assert!(matches!(
            verify_signature(&other, signature(), pubkey()),
            Err(Error::Signature(_))
        ));
    }

    #[test]
    fn rejects_wrong_public_key() {
        assert!(matches!(
            verify_signature(PAYLOAD, signature(), UPDATER_PUBKEY_BASE64),
            Err(Error::Signature(_))
        ));
    }

    #[test]
    fn rejects_garbage_base64() {
        assert!(matches!(
            verify_signature(PAYLOAD, "%%% not base64 %%%", pubkey()),
            Err(Error::Signature(_))
        ));
        assert!(matches!(
            verify_signature(PAYLOAD, signature(), "%%% not base64 %%%"),
            Err(Error::Signature(_))
        ));
    }

    #[test]
    fn rejects_empty_inputs() {
        assert!(matches!(
            verify_signature(&[], signature(), pubkey()),
            Err(Error::Signature(_))
        ));
        assert!(matches!(
            verify_signature(PAYLOAD, "", pubkey()),
            Err(Error::Signature(_))
        ));
        assert!(matches!(
            verify_signature(PAYLOAD, signature(), ""),
            Err(Error::Signature(_))
        ));
    }

    #[test]
    fn rejects_valid_base64_that_is_not_text() {
        assert!(matches!(
            verify_signature(PAYLOAD, "////", pubkey()),
            Err(Error::Signature(_))
        ));
    }
}
