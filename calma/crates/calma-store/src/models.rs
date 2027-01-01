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

/// Why a sync run failed (`Spec 03 FR-11`). Only `Transient` and `WorkerLost`
/// are worth a retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncErrorClass {
    /// Lost or refused connections, timeouts, and an overloaded server.
    Transient,
    Authentication,
    Validation,
    SchemaDrift,
    Upstream,
    Store,
    WorkerLost,
}

impl SyncErrorClass {
    pub fn as_str(&self) -> &'static str {
        match self {
            SyncErrorClass::Transient => "transient",
            SyncErrorClass::Authentication => "authentication",
            SyncErrorClass::Validation => "validation",
            SyncErrorClass::SchemaDrift => "schema_drift",
            SyncErrorClass::Upstream => "upstream",
            SyncErrorClass::Store => "store",
            SyncErrorClass::WorkerLost => "worker_lost",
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
    /// What the process is for (`Spec 01B FR-1`).
    pub description: String,
    /// The user responsible for the process (`Spec 01B FR-1`).
    pub owner_id: String,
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
    pub error_class: Option<SyncErrorClass>,
    pub target_schema_snapshot_json: Option<String>,
    pub finished_at: String,
}

/// Kind of versioned BI asset stored in VCS (`FR-17`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AssetKind {
    Dataset,
    Metric,
    Chart,
    Dashboard,
}

impl AssetKind {
    /// Canonical lowercase representation stored in SQLite.
    pub fn as_str(&self) -> &'static str {
        match self {
            AssetKind::Dataset => "dataset",
            AssetKind::Metric => "metric",
            AssetKind::Chart => "chart",
            AssetKind::Dashboard => "dashboard",
        }
    }
}

impl FromStr for AssetKind {
    type Err = ApiError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "dataset" => Ok(AssetKind::Dataset),
            "metric" => Ok(AssetKind::Metric),
            "chart" => Ok(AssetKind::Chart),
            "dashboard" => Ok(AssetKind::Dashboard),
            other => Err(ApiError::new(
                400,
                ErrorCode::ValidationError,
                format!("unknown asset kind: {other:?}"),
            )),
        }
    }
}

/// Action recorded in `workspace_asset_changes.action` (`FR-17`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeAction {
    Create,
    Update,
    Delete,
}

impl ChangeAction {
    /// Canonical lowercase representation stored in SQLite.
    pub fn as_str(&self) -> &'static str {
        match self {
            ChangeAction::Create => "create",
            ChangeAction::Update => "update",
            ChangeAction::Delete => "delete",
        }
    }
}

impl FromStr for ChangeAction {
    type Err = ApiError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "create" => Ok(ChangeAction::Create),
            "update" => Ok(ChangeAction::Update),
            "delete" => Ok(ChangeAction::Delete),
            other => Err(ApiError::new(
                400,
                ErrorCode::ValidationError,
                format!("unknown change action: {other:?}"),
            )),
        }
    }
}

/// Immutable content-addressed row in `asset_blobs` (`FR-17`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetBlobRecord {
    pub hash: String,
    pub asset_type: AssetKind,
    pub canonical_json: String,
}

/// One entry in a commit's tree (`commit_tree_entries`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeEntry {
    pub asset_type: AssetKind,
    pub asset_id: String,
    pub blob_hash: String,
}

/// Computes the deterministic SHA-256 hex content hash over a commit tree (`FR-17`, `AC-12`).
///
/// Entries are sorted by `(asset_type.as_str(), asset_id.as_str())`, and each
/// entry contributes `"<asset_type>:<asset_id>:<blob_hash>\n"`. An empty slice
/// hashes the empty string `""`.
pub fn compute_tree_content_hash(entries: &[TreeEntry]) -> String {
    use sha2::{Digest, Sha256};

    let mut sorted: Vec<&TreeEntry> = entries.iter().collect();
    sorted.sort_by(|a, b| {
        (a.asset_type.as_str(), a.asset_id.as_str())
            .cmp(&(b.asset_type.as_str(), b.asset_id.as_str()))
    });

    let mut hasher = Sha256::new();
    for entry in sorted {
        hasher.update(entry.asset_type.as_str().as_bytes());
        hasher.update(b":");
        hasher.update(entry.asset_id.as_bytes());
        hasher.update(b":");
        hasher.update(entry.blob_hash.as_bytes());
        hasher.update(b"\n");
    }
    hex::encode(hasher.finalize())
}

/// One validated asset mutation ready to be persisted inside a commit transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreparedAssetChange {
    pub asset_type: AssetKind,
    pub asset_id: String,
    pub action: ChangeAction,
    pub base_blob_hash: Option<String>,
    pub after_blob: Option<AssetBlobRecord>,
    pub head_name: Option<String>,
    pub connector_id: Option<String>,
}

/// Request passed to `WorkspaceRepo::append_workspace_commit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewWorkspaceCommit {
    pub id: String,
    pub branch: String,
    pub expected_parent_commit_id: Option<String>,
    pub author_id: String,
    pub message: String,
    pub created_at: String,
    pub changes: Vec<PreparedAssetChange>,
}

/// Summary of one asset change attached to a `WorkspaceCommitRecord`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetChangeSummary {
    pub asset_type: AssetKind,
    pub asset_id: String,
    pub action: ChangeAction,
}

/// Commit metadata returned by `WorkspaceRepo` queries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceCommitRecord {
    pub id: String,
    pub branch: String,
    pub parent_commit_id: Option<String>,
    pub author_id: String,
    pub author_email: String,
    pub message: String,
    pub content_hash: String,
    pub changed_assets: Vec<AssetChangeSummary>,
    pub created_at: String,
}

/// One newest-to-oldest change record for an asset, used by field blame (`FR-18`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetChangeHistoryRow {
    pub commit_id: String,
    pub author_email: String,
    pub message: String,
    pub created_at: String,
    pub action: ChangeAction,
    pub before_canonical_json: Option<String>,
    pub after_canonical_json: Option<String>,
}

/// Materialized asset row from `datasets`, `metrics`, `charts`, or `dashboards`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterializedAssetRow {
    pub id: String,
    pub asset_type: AssetKind,
    pub name: String,
    pub definition_json: String,
    pub blob_hash: String,
    pub head_commit_id: String,
    pub published_commit_id: Option<String>,
    pub updated_by: String,
    pub updated_at: String,
}

// ---------------------------------------------------------------------------
// Spec 02 — `dbt` projects, runs, parsed catalog nodes & contract checks.
// ---------------------------------------------------------------------------

/// Source provisioning mode for a `dbt` project (`Spec 02 FR-2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DbtSourceMode {
    ManagedBundle,
    LocalPath,
}

impl DbtSourceMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            DbtSourceMode::ManagedBundle => "managed_bundle",
            DbtSourceMode::LocalPath => "local_path",
        }
    }
}

impl FromStr for DbtSourceMode {
    type Err = ApiError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "managed_bundle" => Ok(DbtSourceMode::ManagedBundle),
            "local_path" => Ok(DbtSourceMode::LocalPath),
            other => Err(ApiError::new(
                400,
                ErrorCode::ValidationError,
                format!("unknown dbt source mode: {other:?}"),
            )),
        }
    }
}

/// Supported `dbt` run commands (`Spec 02 FR-5`, `FR-8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DbtCommand {
    Parse,
    Compile,
    Run,
    Test,
    Build,
    Seed,
    ArtifactImport,
}

impl DbtCommand {
    pub fn as_str(&self) -> &'static str {
        match self {
            DbtCommand::Parse => "parse",
            DbtCommand::Compile => "compile",
            DbtCommand::Run => "run",
            DbtCommand::Test => "test",
            DbtCommand::Build => "build",
            DbtCommand::Seed => "seed",
            DbtCommand::ArtifactImport => "artifact_import",
        }
    }
}

impl FromStr for DbtCommand {
    type Err = ApiError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "parse" => Ok(DbtCommand::Parse),
            "compile" => Ok(DbtCommand::Compile),
            "run" => Ok(DbtCommand::Run),
            "test" => Ok(DbtCommand::Test),
            "build" => Ok(DbtCommand::Build),
            "seed" => Ok(DbtCommand::Seed),
            "artifact_import" => Ok(DbtCommand::ArtifactImport),
            other => Err(ApiError::new(
                400,
                ErrorCode::ValidationError,
                format!("unknown dbt command: {other:?}"),
            )),
        }
    }
}

/// Lifecycle status stored in `dbt_runs.status` (`Spec 02 FR-5`, `FR-9`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DbtRunStatus {
    Queued,
    Running,
    Success,
    Failed,
    Cancelled,
}

impl DbtRunStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            DbtRunStatus::Queued => "queued",
            DbtRunStatus::Running => "running",
            DbtRunStatus::Success => "success",
            DbtRunStatus::Failed => "failed",
            DbtRunStatus::Cancelled => "cancelled",
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            DbtRunStatus::Success | DbtRunStatus::Failed | DbtRunStatus::Cancelled
        )
    }
}

impl FromStr for DbtRunStatus {
    type Err = ApiError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "queued" => Ok(DbtRunStatus::Queued),
            "running" => Ok(DbtRunStatus::Running),
            "success" => Ok(DbtRunStatus::Success),
            "failed" => Ok(DbtRunStatus::Failed),
            "cancelled" => Ok(DbtRunStatus::Cancelled),
            other => Err(ApiError::new(
                400,
                ErrorCode::ValidationError,
                format!("unknown dbt run status: {other:?}"),
            )),
        }
    }
}

/// Resource kind parsed from `manifest.json` (`Spec 02 FR-7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DbtResourceType {
    Model,
    Source,
    Seed,
    Snapshot,
    Test,
}

impl DbtResourceType {
    pub fn as_str(&self) -> &'static str {
        match self {
            DbtResourceType::Model => "model",
            DbtResourceType::Source => "source",
            DbtResourceType::Seed => "seed",
            DbtResourceType::Snapshot => "snapshot",
            DbtResourceType::Test => "test",
        }
    }
}

impl FromStr for DbtResourceType {
    type Err = ApiError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "model" => Ok(DbtResourceType::Model),
            "source" => Ok(DbtResourceType::Source),
            "seed" => Ok(DbtResourceType::Seed),
            "snapshot" => Ok(DbtResourceType::Snapshot),
            "test" => Ok(DbtResourceType::Test),
            other => Err(ApiError::new(
                400,
                ErrorCode::ValidationError,
                format!("unknown dbt resource type: {other:?}"),
            )),
        }
    }
}

/// A `dbt_projects` row (`Spec 02 FR-1`, `FR-2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbtProjectRecord {
    pub id: String,
    pub name: String,
    pub source_mode: DbtSourceMode,
    pub local_path: Option<String>,
    pub bundle_hash: Option<String>,
    pub dbt_project_name: Option<String>,
    pub target_connector_id: String,
    pub target_schema: String,
    pub threads: i64,
    pub timeout_secs: i64,
    pub allow_network_packages: bool,
    pub last_manifest_hash: Option<String>,
    pub last_manifest_at: Option<String>,
    /// What the process is for (`Spec 01B FR-1`).
    pub description: String,
    /// The user responsible for the process (`Spec 01B FR-1`).
    pub owner_id: String,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
}

/// Summary row for `GET /api/v1/dbt-projects` fetched in a single query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbtProjectSummary {
    pub project: DbtProjectRecord,
    pub target_connector_type: String,
    pub node_count: i64,
    pub last_run_status: Option<String>,
}

/// Request payload for `DbtRepo::enqueue_dbt_run` (`Spec 02 FR-5`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDbtRun {
    pub id: String,
    pub project_id: String,
    pub command: DbtCommand,
    pub select_expr: Option<String>,
    pub exclude_expr: Option<String>,
    pub full_refresh: bool,
    pub timeout_secs: i64,
    pub triggered_by: String,
    pub created_at: String,
}

/// Parsed `manifest.json` catalog snapshot persisted atomically on run completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbtManifestSnapshot {
    pub manifest_hash: String,
    pub updated_at: String,
    pub nodes: Vec<DbtNodeRecord>,
    pub columns: Vec<DbtNodeColumnRecord>,
}

/// Terminal completion payload for `DbtRepo::complete_dbt_run` (`Spec 02 FR-9`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbtRunCompletion {
    pub run_id: String,
    pub project_id: String,
    pub status: DbtRunStatus,
    pub log_tail: String,
    pub error_summary: Option<String>,
    pub finished_at: String,
    pub manifest_snapshot: Option<DbtManifestSnapshot>,
    pub node_results: Vec<DbtRunNodeResultRecord>,
}

/// A `dbt_runs` row (`Spec 02 FR-5`, `FR-8`, `FR-9`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbtRunRecord {
    pub id: String,
    pub project_id: String,
    pub run_seq: i64,
    pub command: DbtCommand,
    pub select_expr: Option<String>,
    pub exclude_expr: Option<String>,
    pub full_refresh: bool,
    pub timeout_secs: i64,
    pub status: DbtRunStatus,
    pub cancel_requested: bool,
    pub worker_id: Option<String>,
    pub heartbeat_at: Option<String>,
    pub models_succeeded: i64,
    pub models_failed: i64,
    pub tests_passed: i64,
    pub tests_failed: i64,
    pub log_tail: String,
    pub error_summary: Option<String>,
    pub triggered_by: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub created_at: String,
}

/// A `dbt_nodes` row (`Spec 02 FR-7`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbtNodeRecord {
    pub project_id: String,
    pub unique_id: String,
    pub resource_type: DbtResourceType,
    pub package_name: String,
    pub name: String,
    pub database_name: Option<String>,
    pub schema_name: String,
    pub relation_name: String,
    pub materialization: Option<String>,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub contract_enforced: bool,
    pub raw_sql: Option<String>,
    pub compiled_sql: Option<String>,
    pub depends_on: Vec<String>,
    pub updated_at: String,
}

/// A `dbt_node_columns` row (`Spec 02 FR-7`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbtNodeColumnRecord {
    pub project_id: String,
    pub unique_id: String,
    pub column_name: String,
    pub ordinal: i64,
    pub data_type: Option<String>,
    pub description: Option<String>,
    pub not_null: bool,
    pub is_unique: bool,
    pub accepted_values: Option<Vec<String>>,
}

/// A `dbt_run_node_results` row (`Spec 02 FR-7`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbtRunNodeResultRecord {
    pub run_id: String,
    pub unique_id: String,
    pub resource_type: String,
    pub status: String,
    pub execution_time_ms: i64,
    pub rows_affected: Option<i64>,
    pub failures: Option<i64>,
    pub message: Option<String>,
}

/// Target kind for warehouse Data Contract verification (`Spec 02 FR-13`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContractTargetType {
    Dataset,
    DbtModel,
}

impl ContractTargetType {
    pub fn as_str(&self) -> &'static str {
        match self {
            ContractTargetType::Dataset => "dataset",
            ContractTargetType::DbtModel => "dbt_model",
        }
    }
}

impl FromStr for ContractTargetType {
    type Err = ApiError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "dataset" => Ok(ContractTargetType::Dataset),
            "dbt_model" => Ok(ContractTargetType::DbtModel),
            other => Err(ApiError::new(
                400,
                ErrorCode::ValidationError,
                format!("unknown contract target type: {other:?}"),
            )),
        }
    }
}

/// One contract violation persisted inside `contract_check_runs.violations_json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContractViolationRecord {
    pub column: Option<String>,
    pub rule: String,
    pub expected: String,
    pub actual: String,
    pub violation_count: i64,
}

/// A `contract_check_runs` row (`Spec 02 FR-13`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractCheckRunRecord {
    pub id: String,
    pub target_type: ContractTargetType,
    pub target_id: String,
    pub commit_id: Option<String>,
    pub dbt_run_id: Option<String>,
    pub passed: bool,
    pub row_count_checked: i64,
    pub violations: Vec<ContractViolationRecord>,
    pub elapsed_ms: i64,
    pub checked_by: String,
    pub checked_at: String,
}

/// A user as shown in the history (`Spec 01B FR-11`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityUser {
    pub id: String,
    pub name: String,
    pub disabled: bool,
}

/// Which changes to return, newest first. `before` is the last row of the
/// previous page.
#[derive(Debug, Clone, Default)]
pub struct ChangeFilter {
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub user_id: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub before: Option<(String, i64)>,
    pub limit: i64,
}

/// One recorded change of a tracked object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRow {
    /// Insertion order, which separates events of the same millisecond.
    pub seq: i64,
    pub id: String,
    pub created_at: String,
    pub user: Option<ActivityUser>,
    pub action: String,
    pub target_type: String,
    pub target_id: String,
    pub target_name: String,
    pub target_deleted: bool,
    pub details_json: Option<String>,
}

/// The kind of process that a run belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunKind {
    Sync,
    Dbt,
}

impl RunKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RunKind::Sync => "sync",
            RunKind::Dbt => "dbt",
        }
    }
}

/// Which runs to return, newest first. `before` is the last row of the
/// previous page.
#[derive(Debug, Clone, Default)]
pub struct RunFilter {
    pub kind: Option<RunKind>,
    pub process_id: Option<String>,
    pub status: Option<String>,
    pub user_id: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub before: Option<(String, String)>,
    pub limit: i64,
}

/// One run of any process. Fields of the other kind are zero or empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRow {
    pub kind: RunKind,
    pub id: String,
    pub process_id: String,
    pub process_name: String,
    pub process_deleted: bool,
    pub run_seq: i64,
    pub status: String,
    pub started_by: ActivityUser,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub error_summary: Option<String>,
    pub definition_json: Option<String>,
    pub rows_read: i64,
    pub rows_written: i64,
    pub bytes_written: i64,
    pub cursor_before: Option<String>,
    pub cursor_after: Option<String>,
    pub added_columns_json: String,
    pub command: String,
    pub models_succeeded: i64,
    pub models_failed: i64,
    pub tests_passed: i64,
    pub tests_failed: i64,
    /// The schedule that started the run (`Spec 03 FR-19`).
    pub schedule: Option<RunSchedule>,
}

/// The schedule behind a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSchedule {
    pub id: String,
    pub name: String,
    pub deleted: bool,
    pub fire_id: String,
    pub attempt: i64,
}

/// The `dbt` command that a schedule runs after its syncs (`Spec 03 FR-1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleDbtTarget {
    pub project_id: String,
    pub command: DbtCommand,
    pub select: Option<String>,
    pub exclude: Option<String>,
}

/// What a schedule runs. A fire keeps a copy as `targets_json` (`Spec 03 EC-5`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleTargets {
    pub sync_pipeline_ids: Vec<String>,
    pub dbt: Option<ScheduleDbtTarget>,
}

/// One row of `schedules` with its targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    pub id: String,
    pub name: String,
    pub description: String,
    pub cron: String,
    pub timezone: String,
    pub targets: ScheduleTargets,
    pub paused: bool,
    pub alerts_enabled: bool,
    /// Minutes until an open fire counts as late, 1–1440.
    pub late_after_minutes: Option<i64>,
    /// `None` while paused.
    pub next_fire_at: Option<String>,
    pub owner_id: String,
    pub created_at: String,
    pub updated_at: String,
}

/// Which fires to return, newest first.
#[derive(Debug, Clone, Default)]
pub struct FireFilter {
    pub schedule_id: Option<String>,
    pub status: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub before: Option<(String, String)>,
    pub limit: i64,
}

/// One time a schedule was due or started by hand (`Spec 03 FR-19`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FireRow {
    pub id: String,
    pub schedule_id: String,
    pub schedule_name: String,
    pub schedule_deleted: bool,
    pub scheduled_for: String,
    pub trigger_kind: String,
    pub started_by: ActivityUser,
    pub status: String,
    pub error_code: Option<String>,
    pub runs: Vec<FireRunRow>,
    pub created_at: String,
    pub finished_at: Option<String>,
}

/// One run that a fire started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FireRunRow {
    pub kind: RunKind,
    pub id: String,
    pub target_id: String,
    pub target_name: String,
    pub attempt: i64,
    pub status: String,
    pub error_summary: Option<String>,
    /// `SyncErrorClass` of a sync run.
    pub error_class: Option<String>,
}

/// One row of `alert_destinations` (`Spec 03 FR-13`).
#[derive(Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct AlertDestination {
    pub id: String,
    pub name: String,
    /// `webhook` or `slack`.
    #[sqlx(rename = "type")]
    pub kind: String,
    pub url_ciphertext: Vec<u8>,
    pub url_nonce: Vec<u8>,
    pub secret_ciphertext: Option<Vec<u8>>,
    pub secret_nonce: Option<Vec<u8>>,
    pub url_host: String,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// One alert for one destination, without its content.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct AlertDelivery {
    pub id: String,
    pub destination_id: String,
    pub destination_name: String,
    pub fire_id: String,
    pub schedule_name: String,
    pub event: String,
    pub status: String,
    pub attempts: i64,
    pub last_error: Option<String>,
    pub created_at: String,
}

/// An alert that this process must send now.
#[derive(Clone)]
pub struct DueAlert {
    pub id: String,
    /// The exact body of every attempt.
    pub payload_json: String,
    /// Counts from 1.
    pub attempt: i64,
    pub destination: AlertDestination,
}

/// How an attempt to send an alert ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlertResult {
    Sent,
    Retry { error: String, at: String },
    Failed { error: String },
}

/// One row of `query_history` (`Spec 04 FR-13`).
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct QueryHistoryEntry {
    pub id: String,
    pub user_id: String,
    pub connector_id: Option<String>,
    pub sql: String,
    pub status: String,
    pub error_code: Option<String>,
    pub elapsed_ms: i64,
    pub row_count: Option<i64>,
    pub truncated: bool,
    pub started_at: String,
}

/// Filter for listing query history (`Spec 04 FR-15`, `FR-16`).
#[derive(Debug, Clone, Default)]
pub struct QueryHistoryFilter {
    /// When `Some`, restricts rows to this user (always set for non-admins).
    pub user_id: Option<String>,
    pub connector_id: Option<String>,
    pub status: Option<String>,
    /// Keyset cursor formatted as `<started_at>|<id>`.
    pub cursor: Option<(String, String)>,
    pub limit: i64,
}

/// One row of `saved_queries` (`Spec 04 FR-17`–`FR-19`).
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct SavedQuery {
    pub id: String,
    pub name: String,
    pub description: String,
    pub connector_id: Option<String>,
    pub sql: String,
    pub owner_id: String,
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
}

/// Fields to update an existing saved query with optimistic concurrency (`FR-18`).
#[derive(Debug, Clone)]
pub struct SavedQueryUpdate {
    pub name: String,
    pub description: String,
    pub connector_id: Option<String>,
    pub sql: String,
    pub version: i64,
    pub updated_at: String,
}
