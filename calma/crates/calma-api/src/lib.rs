//! Calma HTTP API crate: the Axum control-plane router for health, first-run
//! bootstrap, authentication, users, RBAC and encrypted connectors
//! (Calma Spec 01, Milestone M1).
//!
//! The crate owns the HTTP surface only: storage lives in `calma-store`, the
//! cryptographic primitives in `calma-core` and the auth primitives in
//! `calma-auth`.

pub mod middleware;
pub mod path_guard;
pub mod routes;
pub mod state;

use axum::http::{header::HeaderName, header::HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use calma_core::ApiError;

pub use path_guard::is_api_path;
pub use routes::build_api_router;
pub use state::{hash_bootstrap_token, AppState};

/// The result type of every handler: either a value or the single error
/// envelope of the spec (`{"error": {"code", "message", "details"?}}`).
pub type ApiResult<T> = Result<T, ApiFailure>;

/// A failed request: the Calma error plus optional extra response headers
/// (e.g. `Retry-After`).
///
/// The error body is rendered by `calma_core::ApiError`, which already
/// serializes into the spec's error envelope, so every route renders errors
/// identically.
#[derive(Debug)]
pub struct ApiFailure {
    /// The error to render.
    pub error: ApiError,
    /// Extra headers to attach to the error response.
    pub headers: Vec<(HeaderName, HeaderValue)>,
}

impl ApiFailure {
    /// Build a failure from a Calma error.
    pub fn new(error: ApiError) -> Self {
        Self {
            error,
            headers: Vec::new(),
        }
    }

    /// Attach an extra header to the error response.
    pub fn with_header(mut self, name: HeaderName, value: HeaderValue) -> Self {
        self.headers.push((name, value));
        self
    }

    /// Attach the `Retry-After` header (`EC-12`).
    pub fn retry_after(self, seconds: u64) -> Self {
        let value = HeaderValue::from_str(&seconds.to_string())
            .unwrap_or_else(|_| HeaderValue::from_static("1"));
        self.with_header(axum::http::header::RETRY_AFTER, value)
    }
}

impl From<ApiError> for ApiFailure {
    fn from(error: ApiError) -> Self {
        Self::new(error)
    }
}

impl IntoResponse for ApiFailure {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.error.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut response = (status, Json(self.error)).into_response();
        for (name, value) in self.headers {
            response.headers_mut().insert(name, value);
        }
        response
    }
}
