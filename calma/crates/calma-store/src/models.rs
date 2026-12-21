//! Row models for the Calma Spec 01 Milestone M1 schema.
//!
//! The field names mirror the approved spec's "Data Models" section
//! (`docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md`).

use std::str::FromStr;

use calma_core::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};

/// Role of a Calma user (`FR-4`/`FR-6`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UserRole {
    Admin,
    Editor,
    Viewer,
}

impl UserRole {
    /// Canonical lowercase representation stored in the `users.role` column.
    pub fn as_str(&self) -> &'static str {
        match self {
            UserRole::Admin => "admin",
            UserRole::Editor => "editor",
            UserRole::Viewer => "viewer",
        }
    }
}

impl FromStr for UserRole {
    type Err = ApiError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "admin" => Ok(UserRole::Admin),
            "editor" => Ok(UserRole::Editor),
            "viewer" => Ok(UserRole::Viewer),
            other => Err(ApiError::new(
                400,
                ErrorCode::ValidationError,
                format!("unknown user role: {other:?}"),
            )),
        }
    }
}

/// A `users` row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    pub email: String,
    pub name: String,
    /// Never serialized: the argon2id PHC string must not leak into an HTTP
    /// response (`NFR-1`). `default` keeps `Deserialize` working when the
    /// field is absent from the payload.
    #[serde(skip_serializing, default)]
    pub password_hash: String,
    pub role: UserRole,
    pub disabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// A `sessions` row (`id` is the SHA-256 hex of the opaque session token).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub user_id: String,
    pub expires_at: String,
    pub created_at: String,
}

/// An `audit_events` row (`details_json` holds redacted JSON).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEvent {
    pub id: String,
    pub actor_id: Option<String>,
    pub action: String,
    pub target_type: String,
    pub target_id: Option<String>,
    pub details_json: Option<String>,
    pub created_at: String,
}

/// A `connectors` row. `password_ciphertext`/`password_nonce`/`key_id` hold the
/// `AES-256-GCM` ciphertext, the 12-byte nonce and the master key fingerprint —
/// never a plaintext secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectorRecord {
    pub id: String,
    pub name: String,
    /// Stored in the `connectors.type` column (`postgres`/`clickhouse`/`local_file`).
    pub connector_type: String,
    pub host: Option<String>,
    pub port: Option<i64>,
    pub database_name: Option<String>,
    pub schema_name: Option<String>,
    pub username: Option<String>,
    /// Secret material is never serialized (`NFR-1`); it stays readable in
    /// Rust and in the DB layer.
    #[serde(skip_serializing, default)]
    pub password_ciphertext: Option<Vec<u8>>,
    #[serde(skip_serializing, default)]
    pub password_nonce: Option<Vec<u8>>,
    #[serde(skip_serializing, default)]
    pub key_id: Option<String>,
    pub tls: bool,
    pub status: String,
    pub last_error: Option<String>,
    pub last_tested_at: Option<String>,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
}

/// Read model of a published `dashboards` row (`FR-15`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedDashboardSummary {
    pub id: String,
    pub name: String,
    pub published_commit_id: Option<String>,
    pub updated_at: String,
}

/// One column of a discovered table (`FR-7`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredColumn {
    /// The column name.
    pub name: String,
    /// The data type as reported by the source system.
    pub data_type: String,
    /// Whether the column accepts `NULL`.
    pub nullable: bool,
    /// Whether the column is part of the primary key.
    pub is_primary_key: bool,
}

/// A `data_source_tables` row: one table, view or Parquet file that was
/// discovered on a connector (`FR-7`, `FR-8`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredTable {
    pub id: String,
    /// The connector this table belongs to.
    pub connector_id: String,
    /// The schema (PostgreSQL) or database (ClickHouse) of the table.
    pub schema_name: String,
    /// The table name.
    pub name: String,
    /// `table`, `view`, `materialized_view` or `parquet`.
    pub table_type: String,
    /// The path of the materialized Parquet file (local files only).
    pub file_path: Option<String>,
    /// Whether an editor may query this table (`FR-10`).
    pub is_queryable: bool,
    /// The number of rows, when the source reported one.
    pub row_count: Option<i64>,
    /// The columns of the table.
    pub columns: Vec<DiscoveredColumn>,
    pub updated_at: String,
}
