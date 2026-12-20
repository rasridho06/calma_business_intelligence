//! RBAC-gated route boundaries of Milestones M2–M4.
//!
//! The routes exist so that the role matrix of `AC-4` is enforced from the
//! very first milestone: an anonymous caller gets `401 UNAUTHORIZED`, a
//! `viewer` gets `403 FORBIDDEN` and an `admin`/`editor` gets an explicit
//! `501` answer until the matching milestone implements the feature.

use axum::response::{IntoResponse, Response};
use calma_core::{ApiError, ErrorCode};
use calma_store::UserRole;

use crate::middleware::{require_role, AuthUser};
use crate::{ApiFailure, ApiResult};

/// The roles that may use the M2–M4 write plane.
const WRITE_ROLES: [UserRole; 2] = [UserRole::Admin, UserRole::Editor];

/// `POST /api/v1/query/execute` — implemented in M2.
pub async fn query_execute(auth: AuthUser) -> ApiResult<Response> {
    require_role(auth.user.role, &WRITE_ROLES)?;
    Ok(not_implemented(
        "query execution is implemented in Milestone M2",
    ))
}

/// `POST /api/v1/sync-pipelines` — implemented in M2/M3.
pub async fn sync_pipelines(auth: AuthUser) -> ApiResult<Response> {
    require_role(auth.user.role, &WRITE_ROLES)?;
    Ok(not_implemented(
        "sync pipelines are implemented in Milestone M2/M3",
    ))
}

/// `GET /api/v1/commits` — implemented in M4.
pub async fn list_commits(auth: AuthUser) -> ApiResult<Response> {
    require_role(auth.user.role, &WRITE_ROLES)?;
    Ok(not_implemented("commits are implemented in Milestone M4"))
}

/// `POST /api/v1/commits` — implemented in M4.
pub async fn create_commit(auth: AuthUser) -> ApiResult<Response> {
    require_role(auth.user.role, &WRITE_ROLES)?;
    Ok(not_implemented("commits are implemented in Milestone M4"))
}

/// The explicit "not implemented yet" answer.
fn not_implemented(message: &str) -> Response {
    ApiFailure::from(ApiError::new(501, ErrorCode::NotImplemented, message)).into_response()
}
