//! Error types for `calma-sync` and mapping onto `calma_core::ApiError`.

use std::fmt;

use calma_core::{ApiError, ErrorCode};
use calma_store::SyncErrorClass;
use serde::{Deserialize, Serialize};

use crate::schema::DriftReport;

/// A PostgreSQL column whose type is unsupported by the sync engine (`FR-11`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnsupportedColumn {
    pub name: String,
    pub pg_type: String,
}

/// Errors returned by `calma-sync` operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncError {
    Validation(String),
    UnsupportedColumns(Vec<UnsupportedColumn>),
    SchemaDrift(DriftReport),
    Connection(String),
    Authentication(String),
    Upstream(String),
    Store(String),
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SyncError::Validation(msg) => write!(f, "validation error: {msg}"),
            SyncError::UnsupportedColumns(cols) => {
                let list = cols
                    .iter()
                    .map(|c| format!("{} ({})", c.name, c.pg_type))
                    .collect::<Vec<_>>()
                    .join(", ");
                write!(f, "unsupported PostgreSQL column types: {list}")
            }
            SyncError::SchemaDrift(report) => {
                write!(f, "schema drift detected: {}", report.summary())
            }
            SyncError::Connection(msg) => write!(f, "connection error: {msg}"),
            SyncError::Authentication(msg) => write!(f, "authentication error: {msg}"),
            SyncError::Upstream(msg) => write!(f, "upstream error: {msg}"),
            SyncError::Store(msg) => write!(f, "store error: {msg}"),
        }
    }
}

impl std::error::Error for SyncError {}

impl SyncError {
    /// What the scheduler needs to know to decide about a retry
    /// (`Spec 03 FR-11`).
    pub fn class(&self) -> SyncErrorClass {
        match self {
            SyncError::Validation(_) | SyncError::UnsupportedColumns(_) => {
                SyncErrorClass::Validation
            }
            SyncError::SchemaDrift(_) => SyncErrorClass::SchemaDrift,
            SyncError::Connection(_) => SyncErrorClass::Transient,
            SyncError::Authentication(_) => SyncErrorClass::Authentication,
            SyncError::Upstream(_) => SyncErrorClass::Upstream,
            SyncError::Store(_) => SyncErrorClass::Store,
        }
    }
}

impl From<SyncError> for ApiError {
    fn from(err: SyncError) -> Self {
        match err {
            SyncError::Validation(msg) => ApiError::new(400, ErrorCode::ValidationError, msg),
            SyncError::UnsupportedColumns(cols) => {
                let list = cols
                    .iter()
                    .map(|c| format!("{} ({})", c.name, c.pg_type))
                    .collect::<Vec<_>>()
                    .join(", ");
                ApiError::new(
                    400,
                    ErrorCode::ValidationError,
                    format!(
                        "unsupported PostgreSQL column types (add them to excludeColumns to skip): {list}"
                    ),
                )
                .with_details(serde_json::json!({ "unsupportedColumns": cols }))
            }
            SyncError::SchemaDrift(report) => {
                ApiError::new(409, ErrorCode::SchemaDrift, report.summary())
                    .with_details(serde_json::to_value(&report).unwrap_or(serde_json::Value::Null))
            }
            SyncError::Connection(msg) => ApiError::new(502, ErrorCode::UpstreamError, msg),
            SyncError::Authentication(msg) => ApiError::new(502, ErrorCode::UpstreamError, msg),
            SyncError::Upstream(msg) => ApiError::new(502, ErrorCode::UpstreamError, msg),
            SyncError::Store(msg) => ApiError::new(500, ErrorCode::InternalError, msg),
        }
    }
}
