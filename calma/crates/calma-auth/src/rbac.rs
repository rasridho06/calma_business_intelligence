//! Role based access control (`FR-4`, `FR-6`).
//!
//! A thin wrapper around [`calma_store::UserRole`]: an action is allowed when
//! the caller's role is part of the allowed role set.

use calma_core::{ApiError, ErrorCode};
use calma_store::UserRole;

/// Ensure `actual` is one of `allowed`.
///
/// Returns `Ok(())` when the role is permitted and a `403 FORBIDDEN`
/// [`ApiError`] otherwise.
pub fn require_role(actual: UserRole, allowed: &[UserRole]) -> Result<(), ApiError> {
    if allowed.contains(&actual) {
        return Ok(());
    }

    Err(ApiError::new(
        403,
        ErrorCode::Forbidden,
        "the authenticated role is not allowed to perform this action",
    ))
}
