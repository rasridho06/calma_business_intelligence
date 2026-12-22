//! Authentication routes: first-run bootstrap, login, logout and the current
//! user profile (`FR-4`, `FR-5`, `AC-3`, `EC-12`).

use std::net::SocketAddr;
use std::time::Instant;

use axum::extract::{ConnectInfo, Extension, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use calma_auth::{
    burn_password_verification, generate_session_token, hash_password, normalize_email,
    verify_password,
};
use calma_core::{ApiError, ErrorCode};
use calma_store::{AuditEvent, AuditRepo, Session, SessionRepo, User, UserRepo, UserRole};
use serde::Deserialize;
use uuid::Uuid;

use crate::middleware::{
    cleared_session_cookie, client_ip, constant_time_eq, session_cookie, unauthorized, AuthUser,
    ValidJson,
};
use crate::routes::UserDto;
use crate::state::{hash_bootstrap_token, now_rfc3339, AppState};
use crate::{ApiFailure, ApiResult};

/// Minimum length of a user password.
pub const MIN_PASSWORD_LEN: usize = 8;

/// The body of `POST /api/v1/auth/bootstrap`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapRequest {
    /// Email address of the first administrator (normalized before use).
    pub email: String,
    /// Display name.
    pub name: String,
    /// The password of the first administrator.
    pub password: String,
    /// The one-time bootstrap token printed by the server on startup.
    pub bootstrap_token: String,
}

/// The body of `POST /api/v1/auth/login`.
#[derive(Debug, Clone, Deserialize)]
pub struct LoginRequest {
    /// Email address (normalized before use).
    pub email: String,
    /// The password.
    pub password: String,
}

/// Create the first administrator — only while the `users` table is empty and
/// only with the correct one-time bootstrap token (`FR-5`, `AC-3`).
///
/// There is no hardcoded default account: without the startup token the
/// endpoint always fails with `401 UNAUTHORIZED`.
pub async fn bootstrap(
    State(state): State<AppState>,
    body: ValidJson<BootstrapRequest>,
) -> ApiResult<(StatusCode, Json<UserDto>)> {
    let body = body.0;

    let Some(expected_hash) = state.bootstrap_token_hash().map(str::to_string) else {
        return Err(ApiFailure::from(ApiError::new(
            401,
            ErrorCode::Unauthorized,
            "bootstrap is not available",
        )));
    };

    if !constant_time_eq(&hash_bootstrap_token(&body.bootstrap_token), &expected_hash) {
        return Err(ApiFailure::from(ApiError::new(
            401,
            ErrorCode::Unauthorized,
            "invalid bootstrap token",
        )));
    }

    if !state
        .store()
        .list_users(None, 0)
        .await
        .map_err(ApiFailure::from)?
        .is_empty()
    {
        return Err(crate::middleware::conflict(
            "the bootstrap has already been performed",
        ));
    }

    let email = normalize_email(&body.email);
    if email.is_empty() {
        return Err(crate::middleware::validation(
            "the email address must not be empty",
        ));
    }
    if body.password.chars().count() < MIN_PASSWORD_LEN {
        return Err(crate::middleware::validation(
            "the password must be at least 8 characters long",
        ));
    }
    let name = body.name.trim().to_string();
    if name.is_empty() {
        return Err(crate::middleware::validation("the name must not be empty"));
    }

    // The email is normalized, so a case or whitespace variant of an existing
    // account can never create a second one (Review Focus #2).
    if state
        .store()
        .get_user_by_email(&email)
        .await
        .map_err(ApiFailure::from)?
        .is_some()
    {
        return Err(crate::middleware::conflict(
            "a user with this email address already exists",
        ));
    }

    let password_hash = hash_password(&body.password).map_err(ApiFailure::from)?;
    let now = now_rfc3339();
    let user = User {
        id: Uuid::new_v4().to_string(),
        email: email.clone(),
        name,
        password_hash,
        role: UserRole::Admin,
        disabled: false,
        created_at: now.clone(),
        updated_at: now,
    };

    state
        .store()
        .create_user(&user)
        .await
        .map_err(ApiFailure::from)?;
    insert_audit(
        &state,
        Some(&user.id),
        "auth.bootstrap",
        "user",
        Some(&user.id),
        None,
    )
    .await?;

    Ok((StatusCode::CREATED, Json(UserDto::from(&user))))
}

/// Exchange credentials for a session cookie (`FR-4`, `EC-12`).
///
/// The order of the checks matters:
///
/// 1. the email is normalized,
/// 2. the rate limiter is consulted **before** the credentials, so a blocked
///    caller gets `429 RATE_LIMITED` even with the correct password,
/// 3. an empty email is rejected with `400 VALIDATION_ERROR` — but the
///    attempt is counted, so a caller cannot probe the endpoint with invalid
///    input without hitting the limit,
/// 4. the user is loaded and a disabled account is rejected,
/// 5. the password is verified,
/// 6. on success the rate-limit bucket is cleared and a session is issued.
pub async fn login(
    State(state): State<AppState>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    body: ValidJson<LoginRequest>,
) -> ApiResult<Response> {
    let body = body.0;
    let email = normalize_email(&body.email);

    let ip = client_ip(&connect_info);
    let now = Instant::now();

    if let Err(retry_after) = state.rate_limiter().check(&email, ip, now) {
        return Err(ApiFailure::from(ApiError::new(
            429,
            ErrorCode::RateLimited,
            "too many failed login attempts",
        ))
        .retry_after(retry_after));
    }

    if email.is_empty() {
        // The attempt counts: an invalid request must not be a free attempt.
        state.rate_limiter().record_failure(&email, ip, now);
        return Err(crate::middleware::validation(
            "the email address must not be empty",
        ));
    }

    let user = state
        .store()
        .get_user_by_email(&email)
        .await
        .map_err(ApiFailure::from)?;

    let Some(user) = user else {
        state.rate_limiter().record_failure(&email, ip, now);
        // The account does not exist: spend the same time as a real
        // verification, so that the duration of the answer does not reveal
        // which email addresses are registered (Review Focus #1).
        burn_password_verification(&body.password);
        return Err(unauthorized());
    };

    if user.disabled {
        // Same message, same duration and the same rate-limit bookkeeping
        // as for an unknown account: no account enumeration (Review Focus #1).
        state.rate_limiter().record_failure(&email, ip, now);
        burn_password_verification(&body.password);
        return Err(unauthorized());
    }

    if !verify_password(&body.password, &user.password_hash) {
        state.rate_limiter().record_failure(&email, ip, now);
        return Err(unauthorized());
    }

    state.rate_limiter().clear_email(&email);

    let issued = generate_session_token();
    let issued_at = chrono::Utc::now();
    let ttl = i64::try_from(state.config().session_ttl_secs).unwrap_or(86_400);
    let session = Session {
        id: issued.token_sha256.clone(),
        user_id: user.id.clone(),
        expires_at: (issued_at + chrono::Duration::seconds(ttl))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        created_at: issued_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    };
    state
        .store()
        .create_session(&session)
        .await
        .map_err(ApiFailure::from)?;

    insert_audit(
        &state,
        Some(&user.id),
        "auth.login",
        "user",
        Some(&user.id),
        None,
    )
    .await?;

    let cookie = session_cookie(&issued.raw_cookie_value, state.config());
    let mut response = (StatusCode::OK, Json(UserDto::from(&user))).into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }

    Ok(response)
}

/// Revoke the current session and clear the cookie (`FR-4`).
pub async fn logout(State(state): State<AppState>, auth: AuthUser) -> ApiResult<Response> {
    state
        .store()
        .delete_session(&auth.session_id)
        .await
        .map_err(ApiFailure::from)?;

    insert_audit(
        &state,
        Some(&auth.user.id),
        "auth.logout",
        "user",
        Some(&auth.user.id),
        None,
    )
    .await?;

    let cookie = cleared_session_cookie(state.config());
    let mut response = StatusCode::NO_CONTENT.into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }

    Ok(response)
}

/// The profile of the authenticated user (`FR-4`).
pub async fn me(auth: AuthUser) -> Json<UserDto> {
    Json(UserDto::from(&auth.user))
}

/// Append an audit event.
///
/// The details never contain secrets — only identifiers and non-sensitive
/// metadata (`NFR-1`).
pub(crate) async fn insert_audit(
    state: &AppState,
    actor_id: Option<&str>,
    action: &str,
    target_type: &str,
    target_id: Option<&str>,
    details: Option<serde_json::Value>,
) -> ApiResult<()> {
    let event = AuditEvent {
        id: Uuid::new_v4().to_string(),
        actor_id: actor_id.map(str::to_string),
        action: action.to_string(),
        target_type: target_type.to_string(),
        target_id: target_id.map(str::to_string),
        details_json: details.map(|value| value.to_string()),
        created_at: now_rfc3339(),
    };

    state
        .store()
        .insert_audit_event(&event)
        .await
        .map_err(ApiFailure::from)?;

    Ok(())
}
