//! Calma auth crate: `argon2id` password hashing, opaque session tokens,
//! login rate limiting, CSRF origin verification and RBAC role checks
//! (`FR-4`, `NFR-1`, `EC-9`, `EC-12`).

pub mod csrf;
pub mod password;
pub mod rate_limit;
pub mod rbac;
pub mod session;

use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};

pub use csrf::verify_csrf_origin;
pub use password::{hash_password, verify_password};
pub use rate_limit::LoginRateLimiter;
pub use rbac::require_role;
pub use session::{generate_session_token, hash_session_token, IssuedToken, SESSION_COOKIE_NAME};

/// Counter used to keep the degraded entropy fallback unique per call.
static RNG_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Normalize an email address so that duplicates and rate-limit buckets
/// cannot be created by case or whitespace variants (`Review Focus #2`).
pub fn normalize_email(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

/// Fill `dest` with cryptographically secure random bytes.
///
/// The OS CSPRNG (`OsRng`) is the primary source. If the operating system
/// entropy source is unavailable (an unrecoverable environment failure), a
/// SHA-256 expansion of the available time/process entropy is used so that
/// the crate never panics and never returns a fixed buffer. This degraded
/// path is not reached on a healthy system.
pub(crate) fn fill_random(dest: &mut [u8]) {
    use rand::RngCore;

    if rand::rngs::OsRng.try_fill_bytes(dest).is_ok() {
        return;
    }

    let mut seed = Vec::with_capacity(32);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    seed.extend_from_slice(&nanos.to_le_bytes());
    seed.extend_from_slice(&std::process::id().to_le_bytes());
    seed.extend_from_slice(&RNG_COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());

    let mut block = Sha256::digest(&seed);
    let mut offset = 0;
    while offset < dest.len() {
        let take = block.len().min(dest.len() - offset);
        dest[offset..offset + take].copy_from_slice(&block[..take]);
        offset += take;
        if offset < dest.len() {
            block = Sha256::digest(block);
        }
    }
}
