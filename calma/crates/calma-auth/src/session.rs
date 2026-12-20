//! Opaque session tokens.
//!
//! A session token is 32 cryptographically random bytes. Only the SHA-256
//! hex digest of the token is stored server-side (`sessions.id`), so a
//! leaked database cannot be replayed against the API and any session can
//! be revoked by deleting its row.

use sha2::{Digest, Sha256};

/// Name of the `HttpOnly` session cookie (`FR-4`).
pub const SESSION_COOKIE_NAME: &str = "calma_session";

/// Number of random bytes in an opaque session token.
const TOKEN_BYTES: usize = 32;

/// A freshly issued session token.
///
/// `raw_cookie_value` is the value placed in the `HttpOnly` cookie; it must
/// never be logged. `token_sha256` is the lowercase hex SHA-256 digest of
/// `raw_cookie_value` and is the value stored in `sessions.id`.
#[derive(Clone, PartialEq, Eq)]
pub struct IssuedToken {
    pub raw_cookie_value: String,
    pub token_sha256: String,
}

/// The raw cookie value is a bearer credential and must never reach a log
/// sink, so `Debug` redacts it. The SHA-256 digest is safe to show.
impl std::fmt::Debug for IssuedToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedToken")
            .field("raw_cookie_value", &"[REDACTED]")
            .field("token_sha256", &self.token_sha256)
            .finish()
    }
}

/// Issue a new opaque session token.
///
/// The raw cookie value is the **lowercase hex** encoding of the 32 random
/// bytes (64 characters, cookie-safe, no padding or reserved characters).
pub fn generate_session_token() -> IssuedToken {
    let mut bytes = [0u8; TOKEN_BYTES];
    crate::fill_random(&mut bytes);

    let raw_cookie_value = hex::encode(bytes);
    let token_sha256 = hash_session_token(&raw_cookie_value);

    IssuedToken {
        raw_cookie_value,
        token_sha256,
    }
}

/// Lowercase hex SHA-256 digest (64 characters) of a raw session token.
pub fn hash_session_token(raw: &str) -> String {
    hex::encode(Sha256::digest(raw.as_bytes()))
}
