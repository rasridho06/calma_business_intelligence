//! Calma auth crate: `argon2id` password hashing, opaque session tokens,
//! login rate limiting, CSRF origin verification and RBAC role checks
//! (`FR-4`, `NFR-1`, `EC-9`, `EC-12`).

pub mod csrf;
pub mod password;
pub mod rate_limit;
pub mod rbac;
pub mod session;

pub use csrf::verify_csrf_origin;
pub use password::{
    burn_password_verification, hash_password, verify_password, DUMMY_PASSWORD_HASH,
};
pub use rate_limit::LoginRateLimiter;
pub use rbac::require_role;
pub use session::{generate_session_token, hash_session_token, IssuedToken, SESSION_COOKIE_NAME};

/// Normalize an email address so that duplicates and rate-limit buckets
/// cannot be created by case or whitespace variants (`Review Focus #2`).
pub fn normalize_email(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

/// Fill `dest` with cryptographically secure random bytes from the OS CSPRNG.
///
/// The only accepted entropy source is the operating system CSPRNG
/// (`OsRng`). There is deliberately **no** fallback: a degraded, guessable
/// entropy source would silently produce forgeable session tokens and
/// predictable `argon2id` salts, which is strictly worse than a crash.
///
/// If the OS entropy source is unavailable we fail closed by aborting the
/// process after writing a diagnostic to stderr — a crashed process is
/// recoverable, a forgeable credential is not.
pub(crate) fn fill_random(dest: &mut [u8]) {
    use rand::RngCore;

    if let Err(err) = rand::rngs::OsRng.try_fill_bytes(dest) {
        eprintln!(
            "calma-auth: the OS CSPRNG is unavailable ({err}); aborting instead of \
             generating a predictable credential"
        );
        // Fail closed: aborting is preferable to generating a predictable
        // credential.
        std::process::abort();
    }
}
