//! CSRF origin guard (`FR-4`, `EC-9`).
//!
//! Mutating requests to cookie-authenticated endpoints must carry an `Origin`
//! header (or a `Referer` header when `Origin` is absent) that matches the
//! server's own origin or an entry of `CALMA_ALLOWED_ORIGINS`. Requests
//! without either header are rejected — the check fails closed.

use calma_core::{ApiError, ErrorCode};
use http::header::{ORIGIN, REFERER};
use http::{HeaderMap, Method};

/// Methods that never mutate state and therefore need no origin check.
const SAFE_METHODS: [Method; 3] = [Method::GET, Method::HEAD, Method::OPTIONS];

/// Verify that a mutating request originates from the server itself or from
/// an explicitly allowed origin.
///
/// * `server_host` is the authority the server is reachable under (for
///   example `localhost:8080`); both `http://` and `https://` variants are
///   accepted.
/// * `allowed_origins` holds the configured `CALMA_ALLOWED_ORIGINS` entries.
pub fn verify_csrf_origin(
    method: &Method,
    headers: &HeaderMap,
    server_host: Option<&str>,
    allowed_origins: &[String],
) -> Result<(), ApiError> {
    if SAFE_METHODS.iter().any(|safe| safe == method) {
        return Ok(());
    }

    let origin = request_origin(headers).ok_or_else(forbidden)?;

    if let Some(host) = server_host {
        let host = host.trim();
        if !host.is_empty()
            && (origin == format!("http://{host}") || origin == format!("https://{host}"))
        {
            return Ok(());
        }
    }

    if allowed_origins
        .iter()
        .any(|allowed| normalize_origin(allowed) == origin)
    {
        return Ok(());
    }

    Err(forbidden())
}

/// Build the `403 FORBIDDEN` error. The rejected origin is not echoed back.
fn forbidden() -> ApiError {
    ApiError::new(403, ErrorCode::Forbidden, "cross-origin request rejected")
}

/// Extract the request origin from `Origin`, falling back to `Referer`.
fn request_origin(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers.get(ORIGIN) {
        let raw = value.to_str().ok()?.trim();
        if raw.is_empty() || raw.eq_ignore_ascii_case("null") {
            return None;
        }
        return Some(normalize_origin(raw));
    }

    if let Some(value) = headers.get(REFERER) {
        let raw = value.to_str().ok()?.trim();
        return origin_of_url(raw);
    }

    None
}

/// Extract the `scheme://authority` part of an absolute URL.
fn origin_of_url(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme.is_empty() || rest.is_empty() {
        return None;
    }
    let authority = authority_of(rest);
    if authority.is_empty() {
        return None;
    }
    Some(format!(
        "{}://{}",
        scheme.to_ascii_lowercase(),
        authority.to_ascii_lowercase()
    ))
}

/// The authority part of a URL: everything up to the first `/`, `?` or `#`.
fn authority_of(rest: &str) -> &str {
    match rest.split(['/', '?', '#']).next() {
        Some(authority) => authority,
        None => rest,
    }
}

/// Normalize an origin for comparison: lowercase scheme and authority, no
/// trailing slash.
fn normalize_origin(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    match trimmed.split_once("://") {
        Some((scheme, rest)) => {
            let authority = authority_of(rest);
            format!(
                "{}://{}",
                scheme.to_ascii_lowercase(),
                authority.to_ascii_lowercase()
            )
        }
        None => trimmed.to_ascii_lowercase(),
    }
}
