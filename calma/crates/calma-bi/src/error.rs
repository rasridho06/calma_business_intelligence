//! Domain error type for `calma-bi` and mapping into `calma_core::ApiError`.

use std::fmt;

use calma_core::{ApiError, ErrorCode};
use serde_json::Value;

/// Errors returned by BI asset validation, canonicalization, diff/blame, and integrity checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BiError {
    Validation(String),
    NotFound(String),
    Conflict { message: String, details: Value },
    HeadMoved { message: String, details: Value },
    NotReadOnly(String),
    Forbidden(String),
    Engine(ApiError),
    Store(ApiError),
}

impl fmt::Display for BiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BiError::Validation(msg) => write!(f, "validation error: {msg}"),
            BiError::NotFound(msg) => write!(f, "not found: {msg}"),
            BiError::Conflict { message, .. } => write!(f, "conflict: {message}"),
            BiError::HeadMoved { message, .. } => write!(f, "head moved: {message}"),
            BiError::NotReadOnly(msg) => write!(f, "query not read-only: {msg}"),
            BiError::Forbidden(msg) => write!(f, "forbidden: {msg}"),
            BiError::Engine(err) => write!(f, "{err}"),
            BiError::Store(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for BiError {}

impl From<BiError> for ApiError {
    fn from(err: BiError) -> Self {
        match err {
            BiError::Validation(msg) => ApiError::new(400, ErrorCode::ValidationError, msg),
            BiError::NotFound(msg) => ApiError::new(404, ErrorCode::NotFound, msg),
            BiError::Conflict { message, details } => {
                ApiError::new(409, ErrorCode::Conflict, message).with_details(details)
            }
            BiError::HeadMoved { message, details } => {
                ApiError::new(409, ErrorCode::HeadMoved, message).with_details(details)
            }
            BiError::NotReadOnly(msg) => ApiError::new(400, ErrorCode::QueryNotReadOnly, msg),
            BiError::Forbidden(msg) => ApiError::new(403, ErrorCode::Forbidden, msg),
            BiError::Engine(err) | BiError::Store(err) => err,
        }
    }
}
