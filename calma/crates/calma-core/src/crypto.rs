use std::fmt;

use aes_gcm::{
    aead::{Aead, Payload},
    Aes256Gcm, KeyInit, Nonce,
};
use rand::{rngs::OsRng, RngCore};
use sha2::{Digest, Sha256};

use crate::{ApiError, ErrorCode, SecretString};

#[derive(Clone, PartialEq, Eq)]
pub struct EncryptedSecret {
    pub ciphertext: Vec<u8>,
    pub nonce: [u8; 12],
    pub key_id: String,
}

impl fmt::Debug for EncryptedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncryptedSecret")
            .field("ciphertext", &"[REDACTED]")
            .field("ciphertext_len", &self.ciphertext.len())
            .field("nonce", &"[REDACTED]")
            .field("key_id", &self.key_id)
            .finish()
    }
}

pub struct SecretCipher {
    cipher: Aes256Gcm,
    key_id: String,
}

impl fmt::Debug for SecretCipher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretCipher")
            .field("key_id", &self.key_id)
            .finish()
    }
}

impl SecretCipher {
    pub fn from_key_bytes(key: [u8; 32]) -> Self {
        let digest = Sha256::digest(key);
        let key_id = hex::encode(&digest[..8]);
        let cipher = Aes256Gcm::new(&key.into());
        Self { cipher, key_id }
    }

    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    pub fn encrypt(&self, aad: &str, plaintext: &str) -> Result<EncryptedSecret, ApiError> {
        let mut nonce = [0u8; 12];
        OsRng.fill_bytes(&mut nonce);

        let ciphertext = self
            .cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: plaintext.as_bytes(),
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| {
                ApiError::new(
                    500,
                    ErrorCode::SecretDecryptionFailed,
                    "failed to encrypt secret",
                )
            })?;

        Ok(EncryptedSecret {
            ciphertext,
            nonce,
            key_id: self.key_id.clone(),
        })
    }

    pub fn decrypt(&self, aad: &str, enc: &EncryptedSecret) -> Result<SecretString, ApiError> {
        let bytes = self
            .cipher
            .decrypt(
                Nonce::from_slice(&enc.nonce),
                Payload {
                    msg: &enc.ciphertext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| {
                ApiError::new(
                    500,
                    ErrorCode::SecretDecryptionFailed,
                    "failed to decrypt secret",
                )
            })?;

        let plaintext = String::from_utf8(bytes).map_err(|_| {
            ApiError::new(
                500,
                ErrorCode::SecretDecryptionFailed,
                "failed to decrypt secret",
            )
        })?;

        Ok(SecretString::new(plaintext))
    }
}
