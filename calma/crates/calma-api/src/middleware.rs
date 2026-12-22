//! Cross-cutting HTTP concerns: request logging, cookie handling, the
//! session-authenticated extractor and the CSRF origin guard.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::extract::{ConnectInfo, Extension, FromRequestParts, OriginalUri, Request, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderValue, Method};
use axum::middleware::Next;
use axum::response::Response;
use calma_auth::{hash_session_token, verify_csrf_origin, SESSION_COOKIE_NAME};
use calma_core::{ApiError, AppConfig, EnvMode, ErrorCode};
use calma_store::{SessionRepo, User, UserRepo, UserRole};
use serde::de::DeserializeOwned;

use crate::state::AppState;
use crate::{ApiFailure, ApiResult};

/// The message returned for every failed authentication.
///
/// The same message is used for an unknown account, a disabled account and a
/// wrong password so that the API never enumerates accounts (`NFR-1`).
pub const UNAUTHORIZED_MESSAGE: &str = "authentication required";

/// Parse a `Cookie` header into name/value pairs.
pub fn parse_cookies(header_value: &str) -> HashMap<String, String> {
    let mut cookies = HashMap::new();
    for part in header_value.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some((name, value)) = part.split_once('=') else {
            continue;
        };
        cookies.insert(name.trim().to_string(), value.trim().to_string());
    }
    cookies
}

/// Read a single cookie value from the request headers.
pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|raw| parse_cookies(raw).get(name).cloned())
}

/// Build the `Set-Cookie` value of the session cookie.
///
/// `FR-4`: `HttpOnly`, `SameSite=Lax`, `Path=/` and `Secure` in production.
pub fn session_cookie(raw_value: &str, config: &AppConfig) -> String {
    let mut cookie = format!("{SESSION_COOKIE_NAME}={raw_value}; HttpOnly; SameSite=Lax; Path=/");
    if config.env == EnvMode::Production {
        cookie.push_str("; Secure");
    }
    cookie
}

/// Build the `Set-Cookie` value that clears the session cookie.
pub fn cleared_session_cookie(config: &AppConfig) -> String {
    let mut cookie = format!("{SESSION_COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0");
    if config.env == EnvMode::Production {
        cookie.push_str("; Secure");
    }
    cookie
}

/// The origins that count as "this server" for the CSRF check.
///
/// The server's own origin is derived from the **configuration** (host and
/// port), never from the request's `Host` header.
pub fn server_origins(config: &AppConfig) -> Vec<String> {
    let mut origins = Vec::new();
    for host in ["localhost", "127.0.0.1"] {
        let origin = format!("http://{host}:{}", config.port);
        if !origins.contains(&origin) {
            origins.push(origin);
        }
    }
    for allowed in &config.allowed_origins {
        if !origins.contains(allowed) {
            origins.push(allowed.clone());
        }
    }
    origins
}

/// Verify the CSRF origin of a mutating, cookie-authenticated request
/// (`FR-4`, `EC-9`).
///
/// The server's own origin is derived from the CONFIGURATION
/// (`http://localhost:<config.port>`, `http://127.0.0.1:<config.port>` plus
/// the configured `CALMA_ALLOWED_ORIGINS`).
///
/// The request's `Host` header is deliberately **not** trusted: an attacker
/// who controls DNS (DNS rebinding) can send an arbitrary `Host` header, and
/// a check that compares the `Origin` against that header would then accept
/// a forged origin. The configured origin is the only trustworthy reference.
pub fn verify_csrf(
    config: &AppConfig,
    method: &Method,
    headers: &HeaderMap,
) -> Result<(), ApiFailure> {
    let origins = server_origins(config);
    verify_csrf_origin(method, headers, None, &origins).map_err(ApiFailure::from)
}

/// The authenticated user of a request, together with the session row id.
#[derive(Debug, Clone)]
pub struct AuthUser {
    /// The authenticated user.
    pub user: User,
    /// The id of the session row (the SHA-256 hex of the session token).
    pub session_id: String,
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = ApiFailure;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        // A role guard may have authenticated the request already.
        if let Some(cached) = parts.extensions.get::<AuthUser>() {
            return Ok(cached.clone());
        }

        let auth = authenticate(state, &parts.headers, &parts.method).await?;

        if let Some(context) = parts.extensions.get::<RequestContext>() {
            context.set_user_id(&auth.user.id);
        }

        Ok(auth)
    }
}

/// Authenticate a request with the session cookie.
///
/// The session row is looked up by the SHA-256 hex of the cookie value (only
/// that digest is stored), the expiry and the disabled flag are checked, and
/// mutating requests must pass the CSRF guard.
pub async fn authenticate(
    state: &AppState,
    headers: &HeaderMap,
    method: &Method,
) -> Result<AuthUser, ApiFailure> {
    let Some(raw_token) = cookie_value(headers, SESSION_COOKIE_NAME) else {
        return Err(unauthorized());
    };

    // Only the SHA-256 hex of the token is stored server-side.
    let token_sha256 = hash_session_token(&raw_token);
    let session = state
        .store()
        .get_session(&token_sha256)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(unauthorized)?;

    if session_expired(&session.expires_at) {
        // Expired sessions are dropped so the table does not grow.
        let _ = state.store().delete_session(&session.id).await;
        return Err(unauthorized());
    }

    let user = state
        .store()
        .get_user_by_id(&session.user_id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(unauthorized)?;

    if user.disabled {
        // A disabled user must not be able to keep using an already issued
        // session cookie (Review Focus #4).
        return Err(unauthorized());
    }

    // Mutating, cookie-authenticated requests must pass the CSRF guard.
    verify_csrf(state.config(), method, headers)?;

    Ok(AuthUser {
        user,
        session_id: session.id,
    })
}

/// Guard a route with the `admin` role.
pub async fn guard_admin(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiFailure> {
    guard(&state, &[UserRole::Admin], request, next).await
}

/// Guard a route with the `admin` or `editor` role.
pub async fn guard_writer(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiFailure> {
    guard(&state, &[UserRole::Admin, UserRole::Editor], request, next).await
}

/// Authenticate a request and check its role before the handler runs.
///
/// The role is checked *before* the request body is parsed, so a forbidden
/// caller always receives `403 FORBIDDEN` — never a `400` about the body
/// (`AC-4`).
async fn guard(
    state: &AppState,
    allowed: &[UserRole],
    mut request: Request,
    next: Next,
) -> Result<Response, ApiFailure> {
    let auth = authenticate(state, request.headers(), request.method()).await?;
    require_role(auth.user.role, allowed)?;

    if let Some(context) = request.extensions().get::<RequestContext>() {
        context.set_user_id(&auth.user.id);
    }
    // The handler reuses the authenticated user instead of looking the
    // session up a second time.
    request.extensions_mut().insert(auth);

    Ok(next.run(request).await)
}

/// Build the `401 UNAUTHORIZED` failure.
pub fn unauthorized() -> ApiFailure {
    ApiFailure::from(ApiError::new(
        401,
        ErrorCode::Unauthorized,
        UNAUTHORIZED_MESSAGE,
    ))
}

/// Build a `400 VALIDATION_ERROR` failure.
pub fn validation(message: impl Into<String>) -> ApiFailure {
    ApiFailure::from(ApiError::new(400, ErrorCode::ValidationError, message))
}

/// Build a `404 NOT_FOUND` failure.
pub fn not_found(message: &str) -> ApiFailure {
    ApiFailure::from(ApiError::new(404, ErrorCode::NotFound, message))
}

/// Build a `409 CONFLICT` failure.
pub fn conflict(message: &str) -> ApiFailure {
    ApiFailure::from(ApiError::new(409, ErrorCode::Conflict, message))
}

/// Build a `403 FORBIDDEN` failure.
pub fn forbidden(message: &str) -> ApiFailure {
    ApiFailure::from(ApiError::new(403, ErrorCode::Forbidden, message))
}

/// Whether a session expiry timestamp lies in the past.
///
/// An unparsable timestamp is treated as expired (fail closed).
pub fn session_expired(expires_at: &str) -> bool {
    match chrono::DateTime::parse_from_rfc3339(expires_at) {
        Ok(expires) => expires <= chrono::Utc::now(),
        Err(_) => true,
    }
}

/// A JSON body extractor that renders malformed bodies with the Calma error
/// envelope instead of axum's plain-text rejection.
#[derive(Debug, Clone, Copy)]
pub struct ValidJson<T>(pub T);

impl<T, S> axum::extract::FromRequest<S> for ValidJson<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiFailure;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match axum::Json::<T>::from_request(req, state).await {
            Ok(axum::Json(value)) => Ok(ValidJson(value)),
            Err(rejection) => Err(ApiFailure::from(
                ApiError::new(
                    400,
                    ErrorCode::ValidationError,
                    "request body is missing or malformed",
                )
                .with_details(serde_json::json!({ "reason": rejection.body_text() })),
            )),
        }
    }
}

/// Per-request context shared between the logging middleware and the
/// authentication extractor.
#[derive(Clone)]
pub struct RequestContext {
    request_id: String,
    user_id: Arc<Mutex<Option<String>>>,
}

impl RequestContext {
    /// The id of the current request (propagated `x-request-id` or a new UUID).
    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    /// Remember the id of the authenticated user for the access log.
    pub fn set_user_id(&self, user_id: &str) {
        if let Ok(mut guard) = self.user_id.lock() {
            *guard = Some(user_id.to_string());
        }
    }

    /// The id of the authenticated user, if the request was authenticated.
    fn user_id(&self) -> Option<String> {
        self.user_id.lock().ok().and_then(|guard| guard.clone())
    }
}

/// Assign a request id, log the request in a structured way and echo the id
/// back to the client (`NFR-6`).
pub async fn request_logging(mut request: Request, next: Next) -> Response {
    let request_id = request
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
        .filter(|value| !value.is_empty() && value.len() <= 128)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    let context = RequestContext {
        request_id: request_id.clone(),
        user_id: Arc::new(Mutex::new(None)),
    };
    request.extensions_mut().insert(context.clone());

    let method = request.method().clone();
    // The client-visible path: a nested router strips its prefix before the
    // middleware sees the request, so the original URI is preferred.
    let path = request
        .extensions()
        .get::<OriginalUri>()
        .map(|original| original.0.path().to_string())
        .unwrap_or_else(|| request.uri().path().to_string());
    let started = Instant::now();

    let mut response = next.run(request).await;

    let duration_ms = started.elapsed().as_millis() as u64;
    let user_id = context.user_id();

    if let Ok(value) = HeaderValue::from_str(&request_id) {
        response.headers_mut().insert("x-request-id", value);
    }

    tracing::info!(
        request_id = %request_id,
        user_id = user_id.as_deref().unwrap_or("-"),
        method = %method,
        path = %path,
        status = response.status().as_u16(),
        duration_ms,
        "http_request"
    );

    response
}

/// The client IP of a login attempt.
///
/// The peer address of the connection is used when the server provides it;
/// otherwise the loopback address is assumed. Forwarded headers are ignored
/// on purpose: they are trivially spoofed and would let an attacker dodge
/// the per-IP rate limit (`EC-12`).
pub fn client_ip(connect_info: &Option<Extension<ConnectInfo<SocketAddr>>>) -> IpAddr {
    match connect_info {
        Some(Extension(ConnectInfo(addr))) => addr.ip(),
        None => IpAddr::V4(Ipv4Addr::LOCALHOST),
    }
}

/// Compare two secrets without leaking their contents through timing.
pub fn constant_time_eq(left: &str, right: &str) -> bool {
    let (left, right) = (left.as_bytes(), right.as_bytes());
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Enforce the RBAC role matrix (`FR-4`).
pub fn require_role(
    actual: calma_store::UserRole,
    allowed: &[calma_store::UserRole],
) -> ApiResult<()> {
    calma_auth::require_role(actual, allowed).map_err(ApiFailure::from)
}
