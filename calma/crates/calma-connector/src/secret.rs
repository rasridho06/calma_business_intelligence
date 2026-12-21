//! The secret of a connector (`FR-3`, `EC-2`).
//!
//! The password of a connector is stored as `AES-256-GCM` ciphertext with
//! the connector id bound as AEAD associated data. The engines receive the
//! **decrypted** secret and nothing else.

use calma_core::{EncryptedSecret, SecretCipher, SecretString};
use calma_store::ConnectorRecord;

use crate::error::{EngineError, EngineResult};

/// Decrypt the password of a connector.
///
/// The connector id is the associated data, so a ciphertext that was copied
/// into another row cannot be decrypted (`FR-3`). A connector without a
/// secret yields an empty secret; a broken ciphertext or a rotated master
/// key yields [`EngineError::SecretDecryptionFailed`] (`EC-2`) — never a
/// panic and never a leaked key or ciphertext.
pub fn decrypt_secret(
    cipher: &SecretCipher,
    connector: &ConnectorRecord,
) -> EngineResult<SecretString> {
    let (Some(ciphertext), Some(nonce)) =
        (&connector.password_ciphertext, &connector.password_nonce)
    else {
        return Ok(SecretString::new(String::new()));
    };

    if ciphertext.is_empty() {
        return Ok(SecretString::new(String::new()));
    }

    if nonce.len() != 12 {
        return Err(EngineError::SecretDecryptionFailed);
    }

    let mut nonce_bytes = [0u8; 12];
    nonce_bytes.copy_from_slice(nonce);

    let encrypted = EncryptedSecret {
        ciphertext: ciphertext.clone(),
        nonce: nonce_bytes,
        key_id: connector.key_id.clone().unwrap_or_default(),
    };

    cipher
        .decrypt(&connector.id, &encrypted)
        .map_err(|_| EngineError::SecretDecryptionFailed)
}
