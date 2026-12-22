//! User administration: list, create and update users (admin only, `FR-4`).

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use calma_auth::{hash_password, normalize_email};
use calma_store::{SessionRepo, User, UserRepo, UserRole};
use serde::Deserialize;
use uuid::Uuid;

use crate::middleware::{conflict, not_found, require_role, validation, AuthUser, ValidJson};
use crate::routes::auth::MIN_PASSWORD_LEN;
use crate::routes::UserDto;
use crate::state::{now_rfc3339, AppState};
use crate::{ApiFailure, ApiResult};

/// The body of `POST /api/v1/users`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateUserRequest {
    /// Email address (normalized before use).
    pub email: String,
    /// Display name.
    pub name: String,
    /// The password of the new user.
    pub password: String,
    /// `admin`, `editor` or `viewer`.
    pub role: String,
}

/// The body of `PATCH /api/v1/users/{id}`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateUserRequest {
    /// A new role, if it should change.
    pub role: Option<String>,
    /// A new disabled flag, if it should change.
    pub disabled: Option<bool>,
}

/// The default number of users returned by `GET /api/v1/users`.
const DEFAULT_USER_PAGE_SIZE: i64 = 100;
/// The largest number of users `GET /api/v1/users` returns in one answer.
const MAX_USER_PAGE_SIZE: i64 = 500;

/// The query parameters of `GET /api/v1/users`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListUsersQuery {
    /// The number of users to return (at most `MAX_USER_PAGE_SIZE`).
    pub limit: Option<i64>,
    /// The number of users to skip.
    pub offset: Option<i64>,
}

/// List the users (admin only).
///
/// The answer is **paged**: without `limit` the endpoint returns at most
/// `DEFAULT_USER_PAGE_SIZE` users, so the list cannot grow without bound.
pub async fn list_users(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ListUsersQuery>,
) -> ApiResult<Json<Vec<UserDto>>> {
    require_role(auth.user.role, &[UserRole::Admin])?;

    let limit = query
        .limit
        .unwrap_or(DEFAULT_USER_PAGE_SIZE)
        .clamp(1, MAX_USER_PAGE_SIZE);
    let offset = query.offset.unwrap_or(0).max(0);

    let users = state
        .store()
        .list_users(Some(limit), offset)
        .await
        .map_err(ApiFailure::from)?;
    Ok(Json(users.iter().map(UserDto::from).collect()))
}

/// Create a user (admin only).
pub async fn create_user(
    State(state): State<AppState>,
    auth: AuthUser,
    body: ValidJson<CreateUserRequest>,
) -> ApiResult<(StatusCode, Json<UserDto>)> {
    require_role(auth.user.role, &[UserRole::Admin])?;

    let body = body.0;
    let email = normalize_email(&body.email);
    if email.is_empty() {
        return Err(validation("the email address must not be empty"));
    }
    if body.password.chars().count() < MIN_PASSWORD_LEN {
        return Err(validation(
            "the password must be at least 8 characters long",
        ));
    }
    let name = body.name.trim().to_string();
    if name.is_empty() {
        return Err(validation("the name must not be empty"));
    }
    let role: UserRole = body.role.parse().map_err(ApiFailure::from)?;

    // The email is normalized, so a case or whitespace variant cannot create
    // a duplicate account (Review Focus #2).
    if state
        .store()
        .get_user_by_email(&email)
        .await
        .map_err(ApiFailure::from)?
        .is_some()
    {
        return Err(conflict("a user with this email address already exists"));
    }

    let password_hash = hash_password(&body.password).map_err(ApiFailure::from)?;
    let now = now_rfc3339();
    let user = User {
        id: Uuid::new_v4().to_string(),
        email,
        name,
        password_hash,
        role,
        disabled: false,
        created_at: now.clone(),
        updated_at: now,
    };

    state
        .store()
        .create_user(&user)
        .await
        .map_err(ApiFailure::from)?;
    crate::routes::auth::insert_audit(
        &state,
        Some(&auth.user.id),
        "user.create",
        "user",
        Some(&user.id),
        Some(serde_json::json!({ "role": user.role.as_str() })),
    )
    .await?;

    Ok((StatusCode::CREATED, Json(UserDto::from(&user))))
}

/// Update a user (admin only).
///
/// Disabling a user immediately revokes every session of that user, so an
/// already issued cookie stops working at once (Review Focus #4).
///
/// Two lockout guards answer `409 CONFLICT`:
///
/// * an administrator must not disable or demote their **own** account, and
/// * the **last** remaining enabled administrator must not be disabled or
///   demoted — otherwise the control plane could no longer be administered.
pub async fn update_user(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    body: ValidJson<UpdateUserRequest>,
) -> ApiResult<Json<UserDto>> {
    require_role(auth.user.role, &[UserRole::Admin])?;

    let body = body.0;
    let mut user = state
        .store()
        .get_user_by_id(&id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| not_found("the user does not exist"))?;

    let new_role = match &body.role {
        Some(role) => role
            .parse::<UserRole>()
            .map_err(|err: calma_core::ApiError| ApiFailure::from(err))?,
        None => user.role,
    };
    let new_disabled = body.disabled.unwrap_or(user.disabled);

    // Last-administrator protection: the account would lose the admin role
    // or be disabled while no other enabled admin is left.
    let loses_admin = user.role == UserRole::Admin
        && !user.disabled
        && (new_disabled || new_role != UserRole::Admin);
    if loses_admin {
        let others = state
            .store()
            .list_users(None, 0)
            .await
            .map_err(ApiFailure::from)?;
        let remaining = others
            .iter()
            .filter(|other| other.id != user.id && other.role == UserRole::Admin && !other.disabled)
            .count();
        if remaining == 0 {
            return Err(conflict(
                "the last enabled administrator must not be disabled or demoted",
            ));
        }
    }

    // Self-protection: an administrator must not lock themselves out.
    if user.id == auth.user.id && (new_disabled || new_role != UserRole::Admin) {
        return Err(conflict(
            "an administrator must not disable or demote their own account",
        ));
    }

    user.role = new_role;
    user.disabled = new_disabled;
    user.updated_at = now_rfc3339();

    state
        .store()
        .update_user(&user)
        .await
        .map_err(ApiFailure::from)?;

    if user.disabled {
        let revoked = state
            .store()
            .revoke_user_sessions(&user.id)
            .await
            .map_err(ApiFailure::from)?;
        tracing::info!(user_id = %user.id, revoked_sessions = revoked, "disabled user: sessions revoked");
    }

    crate::routes::auth::insert_audit(
        &state,
        Some(&auth.user.id),
        "user.update",
        "user",
        Some(&user.id),
        Some(serde_json::json!({
            "role": user.role.as_str(),
            "disabled": user.disabled,
        })),
    )
    .await?;

    Ok(Json(UserDto::from(&user)))
}
