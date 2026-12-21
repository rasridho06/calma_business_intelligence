//! Password hashing with `argon2id`.
//!
//! Parameters satisfy the `NFR-1` minimums: memory `>= 19456` KiB (19 MiB),
//! iterations `>= 2`, parallelism `>= 1`. The stored value is the standard
//! PHC string (`$argon2id$v=19$m=19456,t=2,p=1$<salt>$<hash>`); the
//! plaintext password is never logged, stored or embedded in an error
//! message.

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use calma_core::{ApiError, ErrorCode};

/// Memory cost in KiB blocks (19 MiB) — the `NFR-1` minimum.
const M_COST_KIB: u32 = 19_456;
/// Iteration count — the `NFR-1` minimum.
const T_COST: u32 = 2;
/// Degree of parallelism — the `NFR-1` minimum.
const P_COST: u32 = 1;
/// Length of the random salt in bytes.
const SALT_LEN: usize = 16;

/// A `argon2id` hash of a secret that was generated once and thrown away.
///
/// The plaintext of this hash is unknown to everybody — including the
/// author of this file — so no password can ever match it. It carries the
/// **same** parameters as a real password hash, which is what makes it
/// usable as a timing equalizer (see [`burn_password_verification`]).
pub const DUMMY_PASSWORD_HASH: &str =
    "$argon2id$v=19$m=19456,t=2,p=1$Mc3tYWDquQj278IcUvFmog$RwhGDDPLM70soVz7RwfNzAf+K5QADyyR2ZkGBTvZFPU";

/// Build the `argon2id` hasher with the mandated parameters.
fn argon2_hasher() -> Result<Argon2<'static>, ApiError> {
    let params = Params::new(M_COST_KIB, T_COST, P_COST, None).map_err(|_| {
        ApiError::new(
            500,
            ErrorCode::InternalError,
            "argon2id parameters are not usable",
        )
    })?;
    Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
}

/// Hash `password` with `argon2id` and return the PHC string.
///
/// The error message never contains the password or the resulting hash.
pub fn hash_password(password: &str) -> Result<String, ApiError> {
    let argon2 = argon2_hasher()?;

    let mut salt_bytes = [0u8; SALT_LEN];
    crate::fill_random(&mut salt_bytes);
    let salt = SaltString::encode_b64(&salt_bytes).map_err(|_| {
        ApiError::new(
            500,
            ErrorCode::InternalError,
            "argon2id salt could not be encoded",
        )
    })?;

    let hash = argon2
        .hash_password(password.as_bytes(), &salt)
        .map_err(|_| {
            ApiError::new(
                500,
                ErrorCode::InternalError,
                "argon2id password hashing failed",
            )
        })?;

    Ok(hash.to_string())
}

/// Verify `password` against a stored PHC string.
///
/// Returns `false` for a wrong password and for any malformed or
/// non-`argon2id` hash; it never panics and never echoes the hash.
pub fn verify_password(password: &str, phc_hash: &str) -> bool {
    let parsed = match PasswordHash::new(phc_hash) {
        Ok(parsed) => parsed,
        Err(_) => return false,
    };

    // Fail closed on anything that is not an `argon2id` v0x13 hash.
    if parsed.algorithm.as_str() != Algorithm::Argon2id.ident().as_str() {
        return false;
    }
    if parsed.version != Some(u32::from(Version::V0x13)) {
        return false;
    }

    // The stored parameters must not be weaker than the `NFR-1` minimums.
    let params = match Params::try_from(&parsed) {
        Ok(params) => params,
        Err(_) => return false,
    };
    if params.m_cost() < M_COST_KIB || params.t_cost() < T_COST || params.p_cost() < P_COST {
        return false;
    }

    let argon2 = match argon2_hasher() {
        Ok(argon2) => argon2,
        Err(_) => return false,
    };

    argon2.verify_password(password.as_bytes(), &parsed).is_ok()
}

/// Spend the same amount of time as a real password verification.
///
/// The verification runs against [`DUMMY_PASSWORD_HASH`], whose plaintext
/// nobody knows, so the result is always `false`. The caller uses it to give
/// the *same* answer — and the same duration — for an unknown account, a
/// disabled account and a wrong password, so that the response time cannot
/// be used to enumerate the accounts (Review Focus #1).
///
/// The result is passed through `std::hint::black_box` so that the optimizer
/// cannot remove the (side-effect free) `argon2id` computation and turn this
/// guard into a no-op.
pub fn burn_password_verification(password: &str) {
    let verified = verify_password(password, DUMMY_PASSWORD_HASH);
    let _ = std::hint::black_box(verified);
}
