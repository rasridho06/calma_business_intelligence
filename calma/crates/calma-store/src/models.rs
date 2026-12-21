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

/// Sync execution mode stored in `sync_pipelines.mode` (`FR-12`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncMode {
    FullSnapshot,
    Incremental,
}

impl SyncMode {
    /// Canonical snake_case representation stored in SQLite.
    pub fn as_str(&self) -> &'static str {
        match self {
            SyncMode::FullSnapshot => "full_snapshot",
            SyncMode::Incremental => "incremental",
        }
    }
}

impl FromStr for SyncMode {
    type Err = ApiError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "full_snapshot" => Ok(SyncMode::FullSnapshot),
            "incremental" => Ok(SyncMode::Incremental),
            other => Err(ApiError::new(
                400,
                ErrorCode::ValidationError,
                format!("unknown sync mode: {other:?}"),
            )),
        }
    }
}

/// Cursor data kind stored in `sync_pipelines.cursor_type` (`FR-12`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorType {
    Timestamp,
    Int64,
    Text,
}

impl CursorType {
    /// Canonical snake_case representation stored in SQLite.
    pub fn as_str(&self) -> &'static str {
        match self {
            CursorType::Timestamp => "timestamp",
            CursorType::Int64 => "int64",
            CursorType::Text => "text",
        }
    }
}

impl FromStr for CursorType {
    type Err = ApiError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "timestamp" => Ok(CursorType::Timestamp),
            "int64" => Ok(CursorType::Int64),
            "text" => Ok(CursorType::Text),
            other => Err(ApiError::new(
                400,
                ErrorCode::ValidationError,
                format!("unknown cursor type: {other:?}"),
            )),
        }
    }
}

/// Schema drift policy stored in `sync_pipelines.schema_policy` (`FR-13`, `AC-9`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SchemaPolicy {
    AutoAddNullable,
    PauseAndWarn,
}

impl SchemaPolicy {
    /// Canonical snake_case representation stored in SQLite.
    pub fn as_str(&self) -> &'static str {
        match self {
            SchemaPolicy::AutoAddNullable => "auto_add_nullable",
            SchemaPolicy::PauseAndWarn => "pause_and_warn",
        }
    }
}

impl FromStr for SchemaPolicy {
    type Err = ApiError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "auto_add_nullable" => Ok(SchemaPolicy::AutoAddNullable),
            "pause_and_warn" => Ok(SchemaPolicy::PauseAndWarn),
            other => Err(ApiError::new(
                400,
                ErrorCode::ValidationError,
                format!("unknown schema policy: {other:?}"),
            )),
        }
    }
}

/// Lifecycle state stored in `sync_runs.status` (`FR-12`, `FR-19`, `AC-9`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncRunStatus {
    Queued,
    Running,
    Success,
    Failed,
    PausedSchemaDrift,
}

impl SyncRunStatus {
    /// Canonical snake_case representation stored in SQLite.
    pub fn as_str(&self) -> &'static str {
        match self {
            SyncRunStatus::Queued => "queued",
            SyncRunStatus::Running => "running",
            SyncRunStatus::Success => "success",
            SyncRunStatus::Failed => "failed",
            SyncRunStatus::PausedSchemaDrift => "paused_schema_drift",
        }
    }

    /// Returns `true` for terminal states (`success`, `failed`, `paused_schema_drift`).
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            SyncRunStatus::Success | SyncRunStatus::Failed | SyncRunStatus::PausedSchemaDrift
        )
    }
}

impl FromStr for SyncRunStatus {
    type Err = ApiError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "queued" => Ok(SyncRunStatus::Queued),
            "running" => Ok(SyncRunStatus::Running),
            "success" => Ok(SyncRunStatus::Success),
            "failed" => Ok(SyncRunStatus::Failed),
            "paused_schema_drift" => Ok(SyncRunStatus::PausedSchemaDrift),
            other => Err(ApiError::new(
                400,
                ErrorCode::ValidationError,
                format!("unknown sync run status: {other:?}"),
            )),
        }
    }
}

/// A `sync_pipelines` row (`FR-11`–`FR-13`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPipeline {
    pub id: String,
    pub name: String,
    pub source_connector_id: String,
    pub source_schema: String,
    pub source_table: String,
    pub target_connector_id: String,
    pub target_database: String,
    pub target_table: String,
    pub primary_key: Vec<String>,
    pub mode: SyncMode,
    pub cursor_column: Option<String>,
    pub cursor_type: Option<CursorType>,
    pub last_cursor_value: Option<String>,
    pub schema_policy: SchemaPolicy,
    pub target_schema_snapshot_json: Option<String>,
    pub batch_size: i64,
    pub cursor_lookback_seconds: i64,
    pub cursor_safety_lag_seconds: i64,
    pub exclude_columns: Vec<String>,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
}

/// A `sync_runs` row (`FR-12`, `FR-19`, `EC-10`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRun {
    pub id: String,
    pub pipeline_id: String,
    pub run_seq: i64,
    pub status: SyncRunStatus,
    pub rows_read: i64,
    pub rows_written: i64,
    pub bytes_written: i64,
    pub rows_skipped_null_cursor: i64,
    pub worker_id: Option<String>,
    pub heartbeat_at: Option<String>,
    pub cursor_before: Option<String>,
    pub cursor_after: Option<String>,
    pub error_summary: Option<String>,
    pub triggered_by: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub created_at: String,
}

/// Terminal outcome recorded by `SyncRepo::complete_sync_run`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRunCompletion {
    pub run_id: String,
    pub status: SyncRunStatus,
    pub rows_read: i64,
    pub rows_written: i64,
    pub bytes_written: i64,
    pub rows_skipped_null_cursor: i64,
    pub cursor_after: Option<String>,
    pub error_summary: Option<String>,
    pub target_schema_snapshot_json: Option<String>,
    pub finished_at: String,
}
