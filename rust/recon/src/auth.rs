//! L2 request signing: HMAC-SHA256 over `timestamp + method + path + body`,
//! keyed by the base64-decoded API secret, output as URL-safe base64 with
//! padding. See docs/polymarket-api-notes.md for the caveat that this has
//! not been verified against a real Polymarket server response - no
//! authenticated call was made against production in this project.

use base64::engine::general_purpose::{STANDARD, URL_SAFE};
use base64::Engine;
use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone)]
pub struct ApiCreds {
    pub api_key: String,
    /// Base64-encoded secret as returned by the auth/api-key endpoint.
    pub secret: String,
    pub passphrase: String,
}

#[derive(Debug, Clone)]
pub struct L2Headers {
    pub poly_address: String,
    pub poly_signature: String,
    pub poly_timestamp: String,
    pub poly_api_key: String,
    pub poly_passphrase: String,
}

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("invalid base64 secret: {0}")]
    InvalidSecret(String),
    #[error("HMAC key setup failed: {0}")]
    KeySetup(String),
}

/// Builds the five POLY_* headers for one authenticated request.
pub fn sign_request(
    creds: &ApiCreds,
    address: &str,
    method: &str,
    path: &str,
    body: &str,
    timestamp: i64,
) -> Result<L2Headers, AuthError> {
    let secret_bytes = STANDARD
        .decode(&creds.secret)
        .map_err(|e| AuthError::InvalidSecret(e.to_string()))?;

    let message = format!("{timestamp}{}{path}{body}", method.to_ascii_uppercase());

    let mut mac = HmacSha256::new_from_slice(&secret_bytes)
        .map_err(|e| AuthError::KeySetup(e.to_string()))?;
    mac.update(message.as_bytes());
    let signature = URL_SAFE.encode(mac.finalize().into_bytes());

    Ok(L2Headers {
        poly_address: address.to_string(),
        poly_signature: signature,
        poly_timestamp: timestamp.to_string(),
        poly_api_key: creds.api_key.clone(),
        poly_passphrase: creds.passphrase.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn creds() -> ApiCreds {
        ApiCreds {
            api_key: "test-key".into(),
            secret: STANDARD.encode(b"test-secret-bytes"),
            passphrase: "test-pass".into(),
        }
    }

    #[test]
    fn signing_is_deterministic_for_identical_inputs() {
        let h1 =
            sign_request(&creds(), "0xaddr", "GET", "/data/orders", "", 1_700_000_000).unwrap();
        let h2 =
            sign_request(&creds(), "0xaddr", "GET", "/data/orders", "", 1_700_000_000).unwrap();
        assert_eq!(h1.poly_signature, h2.poly_signature);
    }

    #[test]
    fn different_paths_produce_different_signatures() {
        let h1 =
            sign_request(&creds(), "0xaddr", "GET", "/data/orders", "", 1_700_000_000).unwrap();
        let h2 =
            sign_request(&creds(), "0xaddr", "GET", "/data/trades", "", 1_700_000_000).unwrap();
        assert_ne!(h1.poly_signature, h2.poly_signature);
    }

    #[test]
    fn different_timestamps_produce_different_signatures() {
        let h1 =
            sign_request(&creds(), "0xaddr", "GET", "/data/orders", "", 1_700_000_000).unwrap();
        let h2 =
            sign_request(&creds(), "0xaddr", "GET", "/data/orders", "", 1_700_000_001).unwrap();
        assert_ne!(h1.poly_signature, h2.poly_signature);
    }

    #[test]
    fn signature_is_valid_url_safe_base64() {
        let h = sign_request(&creds(), "0xaddr", "GET", "/data/orders", "", 1_700_000_000).unwrap();
        assert!(URL_SAFE.decode(&h.poly_signature).is_ok());
    }

    #[test]
    fn invalid_base64_secret_is_rejected_not_panicked() {
        let mut bad = creds();
        bad.secret = "not valid base64!!".into();
        let err =
            sign_request(&bad, "0xaddr", "GET", "/data/orders", "", 1_700_000_000).unwrap_err();
        assert!(matches!(err, AuthError::InvalidSecret(_)));
    }

    #[test]
    fn headers_carry_the_supplied_identity_fields_verbatim() {
        let h = sign_request(
            &creds(),
            "0xmyaddress",
            "POST",
            "/order",
            "{}",
            1_700_000_000,
        )
        .unwrap();
        assert_eq!(h.poly_address, "0xmyaddress");
        assert_eq!(h.poly_api_key, "test-key");
        assert_eq!(h.poly_passphrase, "test-pass");
        assert_eq!(h.poly_timestamp, "1700000000");
    }
}
