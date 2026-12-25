//! The errors of the data plane (`calma-connector`).
//!
//! The engines never speak HTTP: they report an [`EngineError`], and the
//! HTTP layer of `calma-api` maps it onto the single Calma error envelope
//! (`docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md:238-264`).

use calma_core::{ApiError, ErrorCode};

/// The result type of every engine operation.
pub type EngineResult<T> = Result<T, EngineError>;

/// A failure of a connector engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    /// The host of the connector is not covered by the allowlist, or it
    /// resolves to a forbidden address (`FR-6`, `EC-13`).
    HostNotAllowed(String),
    /// The host name could not be resolved for the allowlist check. A typing
    /// error for the person who saves it, a lost connection for a sync.
    HostUnresolved(String),
    /// A stored setting that can never work, for example a missing username.
    InvalidConfig(String),
    /// The connection could not be established.
    Connection(String),
    /// The credentials were rejected by the source system.
    Authentication(String),
    /// The statement is not provably read-only (`FR-10`, `FR-10a`).
    NotReadOnly(String),
    /// The statement references a table that may not be queried (`FR-10`).
    TableNotQueryable(String),
    /// The execution exceeded its timeout (`EC-5`).
    Timeout,
    /// The execution exceeded the byte cap (`EC-5`, `NFR-4`).
    ByteLimitExceeded,
    /// The stored secret could not be decrypted (`EC-2`).
    SecretDecryptionFailed,
    /// Any other failure of the source system.
    Upstream(String),
}

impl EngineError {
    /// Map the error onto the Calma error envelope.
    ///
    /// The message of an engine error is already sanitized (see
    /// [`crate::redact::sanitize_error`]), so it can be returned to the
    /// client and stored in `connectors.last_error`.
    pub fn into_api_error(self) -> ApiError {
        match self {
            EngineError::HostNotAllowed(message) | EngineError::HostUnresolved(message) => {
                ApiError::new(400, ErrorCode::ValidationError, message)
            }
            EngineError::Connection(message) | EngineError::InvalidConfig(message) => {
                ApiError::new(502, ErrorCode::UpstreamError, message)
            }
            EngineError::Authentication(message) => {
                ApiError::new(502, ErrorCode::UpstreamError, message)
            }
            EngineError::NotReadOnly(message) => {
                ApiError::new(400, ErrorCode::QueryNotReadOnly, message)
            }
            EngineError::TableNotQueryable(message) => {
                ApiError::new(403, ErrorCode::Forbidden, message)
            }
            EngineError::Timeout => ApiError::new(
                408,
                ErrorCode::QueryTimeout,
                "the query exceeded its timeout and was cancelled",
            ),
            EngineError::ByteLimitExceeded => ApiError::new(
                413,
                ErrorCode::ByteLimitExceeded,
                "the query exceeded the byte limit and was cancelled",
            ),
            EngineError::SecretDecryptionFailed => ApiError::new(
                500,
                ErrorCode::SecretDecryptionFailed,
                "the stored secret could not be decrypted with the current master key",
            ),
            EngineError::Upstream(message) => ApiError::new(502, ErrorCode::UpstreamError, message),
        }
    }
}
