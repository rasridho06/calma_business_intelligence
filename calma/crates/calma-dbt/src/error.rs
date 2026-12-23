//! Error types for `calma-dbt` mapped onto `calma_core::ApiError`.

use std::fmt;

use calma_core::{ApiError, ErrorCode};

/// Domain errors produced by `calma-dbt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbtError {
    Validation(String),
    ByteLimitExceeded(String),
    UnsupportedArtifactVersion(String),
    NotFound(String),
    Forbidden(String),
    RuntimeUnavailable(String),
    Upstream(String),
    Engine(ApiError),
}

impl DbtError {
    pub fn into_api_error(self) -> ApiError {
        match self {
            DbtError::Validation(msg) => ApiError::new(400, ErrorCode::ValidationError, msg),
            DbtError::ByteLimitExceeded(msg) => {
                ApiError::new(413, ErrorCode::ByteLimitExceeded, msg)
            }
            DbtError::UnsupportedArtifactVersion(msg) => {
                ApiError::new(400, ErrorCode::UnsupportedDbtArtifactVersion, msg)
            }
            DbtError::NotFound(msg) => ApiError::new(404, ErrorCode::NotFound, msg),
            DbtError::Forbidden(msg) => ApiError::new(403, ErrorCode::Forbidden, msg),
            DbtError::RuntimeUnavailable(msg) => {
                ApiError::new(503, ErrorCode::DbtRuntimeUnavailable, msg)
            }
            DbtError::Upstream(msg) => ApiError::new(502, ErrorCode::UpstreamError, msg),
            DbtError::Engine(err) => err,
        }
    }
}

impl From<DbtError> for ApiError {
    fn from(value: DbtError) -> Self {
        value.into_api_error()
    }
}

impl fmt::Display for DbtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DbtError::Validation(m)
            | DbtError::ByteLimitExceeded(m)
            | DbtError::UnsupportedArtifactVersion(m)
            | DbtError::NotFound(m)
            | DbtError::Forbidden(m)
            | DbtError::RuntimeUnavailable(m)
            | DbtError::Upstream(m) => f.write_str(m),
            DbtError::Engine(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for DbtError {}
