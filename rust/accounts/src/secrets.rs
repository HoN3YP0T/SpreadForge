//! AES-256-GCM encryption for credentials at rest, keyed by a master key
//! sourced from an environment variable. Nothing in this module ever
//! logs or serializes a decrypted plaintext value - `decrypt()` returns a
//! plain `String` to the caller (the future order-signing code path) and
//! it is that caller's sole responsibility not to let it escape (log it,
//! put it in an API response, send it to the frontend). Everywhere else
//! in this crate and in dashboard-bridge/dashboard-api, only
//! `mask_secret`'s output (last 4 characters) is ever held or serialized.

use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EncryptedSecret {
    pub ciphertext_b64: String,
    pub nonce_b64: String,
}

#[derive(Debug, thiserror::Error)]
pub enum SecretsError {
    #[error("master key env var {0} is not set")]
    MasterKeyMissing(String),
    #[error("encryption failed")]
    EncryptFailed,
    #[error("decryption failed - wrong key or corrupted ciphertext")]
    DecryptFailed,
    #[error("invalid base64 in encrypted secret")]
    InvalidEncoding,
}

pub struct SecretsManager {
    cipher: Aes256Gcm,
}

impl SecretsManager {
    /// Reads the master key from `var_name` (e.g. `SPREADFORGE_SECRETS_MASTER_KEY`).
    /// Never logs the key value itself, only the variable name on failure.
    pub fn from_env(var_name: &str) -> Result<Self, SecretsError> {
        let key_material = std::env::var(var_name)
            .map_err(|_| SecretsError::MasterKeyMissing(var_name.to_string()))?;
        Ok(Self::from_key_material(&key_material))
    }

    /// Derives a 32-byte AES-256 key from arbitrary-length key material via
    /// SHA-256, so any master-key string (env var) works safely regardless
    /// of its raw length.
    pub fn from_key_material(key_material: &str) -> Self {
        let key_bytes = Sha256::digest(key_material.as_bytes());
        let key = Key::<Aes256Gcm>::from_slice(&key_bytes);
        Self {
            cipher: Aes256Gcm::new(key),
        }
    }

    pub fn encrypt(&self, plaintext: &str) -> Result<EncryptedSecret, SecretsError> {
        let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
        let ciphertext = self
            .cipher
            .encrypt(&nonce, plaintext.as_bytes())
            .map_err(|_| SecretsError::EncryptFailed)?;
        Ok(EncryptedSecret {
            ciphertext_b64: STANDARD.encode(ciphertext),
            nonce_b64: STANDARD.encode(nonce),
        })
    }

    pub fn decrypt(&self, secret: &EncryptedSecret) -> Result<String, SecretsError> {
        let ciphertext = STANDARD
            .decode(&secret.ciphertext_b64)
            .map_err(|_| SecretsError::InvalidEncoding)?;
        let nonce_bytes = STANDARD
            .decode(&secret.nonce_b64)
            .map_err(|_| SecretsError::InvalidEncoding)?;
        let nonce = Nonce::from_slice(&nonce_bytes);
        let plaintext = self
            .cipher
            .decrypt(nonce, ciphertext.as_ref())
            .map_err(|_| SecretsError::DecryptFailed)?;
        String::from_utf8(plaintext).map_err(|_| SecretsError::InvalidEncoding)
    }
}

/// Masks a secret to its last 4 characters (e.g. `"****9f2a"`), the only
/// form of a credential ever allowed in logs, API responses, or frontend
/// state. Assumes ASCII input (API keys/secrets are hex/base64/alphanumeric
/// in practice) and masks by byte, not by grapheme.
pub fn mask_secret(plaintext: &str) -> String {
    let len = plaintext.len();
    if len <= 4 {
        "*".repeat(len)
    } else {
        format!("{}{}", "*".repeat(len - 4), &plaintext[len - 4..])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypt_then_decrypt_round_trips() {
        let mgr = SecretsManager::from_key_material("test-master-key");
        let secret = mgr.encrypt("super-secret-api-key-12345").unwrap();
        let decrypted = mgr.decrypt(&secret).unwrap();
        assert_eq!(decrypted, "super-secret-api-key-12345");
    }

    #[test]
    fn ciphertext_never_contains_the_plaintext() {
        let mgr = SecretsManager::from_key_material("test-master-key");
        let plaintext = "super-secret-api-key-12345";
        let secret = mgr.encrypt(plaintext).unwrap();
        assert!(!secret.ciphertext_b64.contains(plaintext));
        let json = serde_json::to_string(&secret).unwrap();
        assert!(!json.contains(plaintext));
    }

    #[test]
    fn decrypting_with_the_wrong_key_fails() {
        let mgr_a = SecretsManager::from_key_material("key-a");
        let mgr_b = SecretsManager::from_key_material("key-b");
        let secret = mgr_a.encrypt("plaintext").unwrap();
        assert!(mgr_b.decrypt(&secret).is_err());
    }

    #[test]
    fn two_encryptions_of_the_same_plaintext_produce_different_ciphertext() {
        // A fresh random nonce each time - proves nonces aren't reused,
        // which would be a real AES-GCM security bug.
        let mgr = SecretsManager::from_key_material("test-master-key");
        let a = mgr.encrypt("same-plaintext").unwrap();
        let b = mgr.encrypt("same-plaintext").unwrap();
        assert_ne!(a.ciphertext_b64, b.ciphertext_b64);
        assert_ne!(a.nonce_b64, b.nonce_b64);
    }

    #[test]
    fn missing_master_key_env_var_is_a_typed_error_not_a_panic() {
        std::env::remove_var("SPREADFORGE_TEST_NONEXISTENT_KEY_VAR");
        let result = SecretsManager::from_env("SPREADFORGE_TEST_NONEXISTENT_KEY_VAR");
        match result {
            Err(SecretsError::MasterKeyMissing(_)) => {}
            _ => panic!("expected MasterKeyMissing error"),
        }
    }

    #[test]
    fn mask_secret_reveals_only_last_four_characters() {
        assert_eq!(mask_secret("abcd1234efgh"), "********efgh");
        assert_eq!(mask_secret("ab"), "**");
        assert_eq!(mask_secret(""), "");
        assert_eq!(mask_secret("abcd"), "****");
    }

    #[test]
    fn mask_secret_output_never_contains_the_original_prefix() {
        let secret = "sk_live_abcdefghijklmnop9f2a";
        let masked = mask_secret(secret);
        assert!(!masked.contains("abcdefghijklmnop"));
        assert!(masked.ends_with("9f2a"));
    }
}
