//! Sync pipeline routes: CRUD, validation, run queueing, run history, and
//! schema preview (`FR-6`, `FR-11`, `FR-12`, `FR-13`, `EC-14`).

use std::collections::HashSet;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use calma_connector::decrypt_secret;
use calma_core::{ApiError, ErrorCode};
use calma_store::{
    ConnectorRecord, ConnectorRepo, CursorType, DiscoveredColumn, SchemaPolicy, SyncMode,
    SyncPipeline, SyncRepo, SyncRun, SyncRunStatus, UserRole,
};
use calma_sync::{
    build_create_table_ddl, introspect_pg_table, map_pg_columns, validate_identifier,
    ClickHouseWriter, ColumnSnapshot, PgSourceColumn, SyncError,
};
use serde::{Deserialize, Serialize};
use tokio::time::{sleep, Instant};
use uuid::Uuid;

use crate::middleware::{require_role, validation, AuthUser, ValidJson};
use crate::routes::activity::{find_owner, owner_ref, user_refs, validate_docs, UserRef};
use crate::state::{now_rfc3339, AppState};
use crate::{ApiFailure, ApiResult};

/// Roles allowed to manage and execute sync pipelines.
const WRITE_ROLES: [UserRole; 2] = [UserRole::Admin, UserRole::Editor];

/// Default batch size (rows per Arrow `RecordBatch`) for new pipelines (`NFR-3`).
const DEFAULT_BATCH_SIZE: i64 = 10_000;

/// Default lookback window (seconds) for `timestamp` incremental cursors (`FR-12`).
const DEFAULT_TIMESTAMP_LOOKBACK_SECONDS: i64 = 300;

/// Default limit, minimum, and maximum for `GET /api/v1/sync-pipelines/:id/runs`.
const DEFAULT_RUNS_LIMIT: i64 = 50;
const MIN_RUNS_LIMIT: i64 = 1;
const MAX_RUNS_LIMIT: i64 = 200;

/// Polling interval and timeout for `POST /api/v1/sync-pipelines/:id/run?wait=true`.
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(100);
const WAIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Request body of `POST /api/v1/sync-pipelines`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSyncPipelineRequest {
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
    pub schema_policy: SchemaPolicy,
    pub batch_size: Option<i64>,
    pub cursor_lookback_seconds: Option<i64>,
    pub cursor_safety_lag_seconds: Option<i64>,
    pub exclude_columns: Option<Vec<String>>,
    pub description: Option<String>,
    pub owner_id: Option<String>,
}

/// Request body of `PATCH /api/v1/sync-pipelines/:id`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSyncPipelineRequest {
    pub name: Option<String>,
    pub source_connector_id: Option<String>,
    pub source_schema: Option<String>,
    pub source_table: Option<String>,
    pub target_connector_id: Option<String>,
    pub target_database: Option<String>,
    pub target_table: Option<String>,
    pub primary_key: Option<Vec<String>>,
    pub mode: Option<SyncMode>,
    pub cursor_column: Option<String>,
    pub cursor_type: Option<CursorType>,
    pub schema_policy: Option<SchemaPolicy>,
    pub batch_size: Option<i64>,
    pub cursor_lookback_seconds: Option<i64>,
    pub cursor_safety_lag_seconds: Option<i64>,
    pub exclude_columns: Option<Vec<String>>,
    pub description: Option<String>,
    pub owner_id: Option<String>,
}

/// Public representation of a sync pipeline.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncPipelineDto {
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
    pub batch_size: i64,
    pub cursor_lookback_seconds: i64,
    pub cursor_safety_lag_seconds: i64,
    pub exclude_columns: Vec<String>,
    pub deletes_propagated: bool,
    pub description: String,
    pub owner: UserRef,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
}

impl SyncPipelineDto {
    fn new(p: &SyncPipeline, owner: UserRef) -> Self {
        Self {
            id: p.id.clone(),
            name: p.name.clone(),
            source_connector_id: p.source_connector_id.clone(),
            source_schema: p.source_schema.clone(),
            source_table: p.source_table.clone(),
            target_connector_id: p.target_connector_id.clone(),
            target_database: p.target_database.clone(),
            target_table: p.target_table.clone(),
            primary_key: p.primary_key.clone(),
            mode: p.mode,
            cursor_column: p.cursor_column.clone(),
            cursor_type: p.cursor_type,
            last_cursor_value: p.last_cursor_value.clone(),
            schema_policy: p.schema_policy,
            batch_size: p.batch_size,
            cursor_lookback_seconds: p.cursor_lookback_seconds,
            cursor_safety_lag_seconds: p.cursor_safety_lag_seconds,
            exclude_columns: p.exclude_columns.clone(),
            deletes_propagated: p.mode == SyncMode::FullSnapshot,
            description: p.description.clone(),
            owner,
            created_by: p.created_by.clone(),
            created_at: p.created_at.clone(),
            updated_at: p.updated_at.clone(),
        }
    }
}

/// Column type mapping preview included in `GET /api/v1/sync-pipelines/:id`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncPipelineColumnPreviewDto {
    pub name: String,
    pub pg_type: String,
    pub clickhouse_type: String,
    pub nullable: bool,
    pub is_unconstrained_numeric: bool,
}

/// Detail response for `GET /api/v1/sync-pipelines/:id`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncPipelineDetailDto {
    #[serde(flatten)]
    pub pipeline: SyncPipelineDto,
    pub columns: Vec<SyncPipelineColumnPreviewDto>,
    pub warnings: Vec<String>,
}

/// Public representation of a sync run (`SyncRunDto` in the spec).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncRunDto {
    pub id: String,
    pub pipeline_id: String,
    pub status: SyncRunStatus,
    pub rows_read: i64,
    pub rows_written: i64,
    pub bytes_written: i64,
    pub rows_skipped_null_cursor: i64,
    pub run_seq: i64,
    pub cursor_before: Option<String>,
    pub cursor_after: Option<String>,
    pub error_summary: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub created_at: String,
}

impl From<&SyncRun> for SyncRunDto {
    fn from(r: &SyncRun) -> Self {
        Self {
            id: r.id.clone(),
            pipeline_id: r.pipeline_id.clone(),
            status: r.status,
            rows_read: r.rows_read,
            rows_written: r.rows_written,
            bytes_written: r.bytes_written,
            rows_skipped_null_cursor: r.rows_skipped_null_cursor,
            run_seq: r.run_seq,
            cursor_before: r.cursor_before.clone(),
            cursor_after: r.cursor_after.clone(),
            error_summary: r.error_summary.clone(),
            started_at: r.started_at.clone(),
            finished_at: r.finished_at.clone(),
            created_at: r.created_at.clone(),
        }
    }
}

/// Query parameters for `POST /api/v1/sync-pipelines/:id/run`.
#[derive(Debug, Default, Deserialize)]
pub struct RunPipelineQuery {
    #[serde(default)]
    pub wait: bool,
}

/// Query parameters for `GET /api/v1/sync-pipelines/:id/runs`.
#[derive(Debug, Default, Deserialize)]
pub struct ListRunsQuery {
    pub limit: Option<i64>,
}

/// `GET /api/v1/sync-pipelines` (`admin` or `editor`).
pub async fn list_sync_pipelines(
    State(state): State<AppState>,
    auth: AuthUser,
) -> ApiResult<Json<Vec<SyncPipelineDto>>> {
    require_role(auth.user.role, &WRITE_ROLES)?;

    let pipelines = state
        .store()
        .list_sync_pipelines()
        .await
        .map_err(ApiFailure::from)?;

    let owners = user_refs(
        &state,
        pipelines.iter().map(|p| p.owner_id.as_str()).collect(),
    )
    .await?;
    Ok(Json(
        pipelines
            .iter()
            .map(|p| SyncPipelineDto::new(p, find_owner(&owners, &p.owner_id)))
            .collect(),
    ))
}

/// `POST /api/v1/sync-pipelines` (`admin` or `editor`).
pub async fn create_sync_pipeline(
    State(state): State<AppState>,
    auth: AuthUser,
    body: ValidJson<CreateSyncPipelineRequest>,
) -> ApiResult<(StatusCode, Json<SyncPipelineDto>)> {
    require_role(auth.user.role, &WRITE_ROLES)?;

    let req = body.0;
    let name = req.name.trim().to_string();
    let cursor_column = req
        .cursor_column
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let batch_size = req.batch_size.unwrap_or(DEFAULT_BATCH_SIZE);
    let cursor_lookback_seconds = req.cursor_lookback_seconds.unwrap_or(
        if req.mode == SyncMode::Incremental && req.cursor_type == Some(CursorType::Timestamp) {
            DEFAULT_TIMESTAMP_LOOKBACK_SECONDS
        } else {
            0
        },
    );
    let cursor_safety_lag_seconds = req.cursor_safety_lag_seconds.unwrap_or(0);
    let exclude_columns = req.exclude_columns.unwrap_or_default();

    let now = now_rfc3339();
    let pipeline = SyncPipeline {
        id: Uuid::new_v4().to_string(),
        name,
        source_connector_id: req.source_connector_id.trim().to_string(),
        source_schema: req.source_schema.trim().to_string(),
        source_table: req.source_table.trim().to_string(),
        target_connector_id: req.target_connector_id.trim().to_string(),
        target_database: req.target_database.trim().to_string(),
        target_table: req.target_table.trim().to_string(),
        primary_key: req.primary_key,
        mode: req.mode,
        cursor_column,
        cursor_type: req.cursor_type,
        last_cursor_value: None,
        schema_policy: req.schema_policy,
        target_schema_snapshot_json: None,
        batch_size,
        cursor_lookback_seconds,
        cursor_safety_lag_seconds,
        exclude_columns,
        description: req.description.unwrap_or_default(),
        owner_id: req.owner_id.unwrap_or_else(|| auth.user.id.clone()),
        created_by: auth.user.id.clone(),
        created_at: now.clone(),
        updated_at: now,
    };

    validate_pipeline_fields(&pipeline)?;
    validate_docs(
        &state,
        &pipeline.description,
        &pipeline.owner_id,
        &auth.user.id,
    )
    .await?;
    let (source, target) = load_and_check_connectors(
        &state,
        &pipeline.source_connector_id,
        &pipeline.target_connector_id,
    )
    .await?;
    validate_source_and_target(&state, &source, &target, &pipeline, true, true).await?;

    state
        .store()
        .create_sync_pipeline(&pipeline)
        .await
        .map_err(ApiFailure::from)?;

    let owner = owner_ref(&state, &pipeline.owner_id).await?;
    Ok((
        StatusCode::CREATED,
        Json(SyncPipelineDto::new(&pipeline, owner)),
    ))
}

/// `GET /api/v1/sync-pipelines/:id` (`admin` or `editor`).
pub async fn get_sync_pipeline(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<SyncPipelineDetailDto>> {
    require_role(auth.user.role, &WRITE_ROLES)?;

    let pipeline = state
        .store()
        .get_sync_pipeline(&id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(not_found_pipeline)?;

    let (columns, warnings) = build_column_preview(&state, &pipeline).await?;

    let owner = owner_ref(&state, &pipeline.owner_id).await?;
    Ok(Json(SyncPipelineDetailDto {
        pipeline: SyncPipelineDto::new(&pipeline, owner),
        columns,
        warnings,
    }))
}

/// `PATCH /api/v1/sync-pipelines/:id` (`admin` or `editor`).
pub async fn update_sync_pipeline(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    body: ValidJson<UpdateSyncPipelineRequest>,
) -> ApiResult<Json<SyncPipelineDto>> {
    require_role(auth.user.role, &WRITE_ROLES)?;

    let existing = state
        .store()
        .get_sync_pipeline(&id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(not_found_pipeline)?;

    if state
        .store()
        .has_active_sync_run(&id)
        .await
        .map_err(ApiFailure::from)?
    {
        return Err(sync_already_running(&id));
    }

    let req = body.0;
    let mut updated = existing.clone();

    if let Some(name) = req.name {
        updated.name = name.trim().to_string();
    }
    if let Some(source_connector_id) = req.source_connector_id {
        updated.source_connector_id = source_connector_id.trim().to_string();
    }
    if let Some(source_schema) = req.source_schema {
        updated.source_schema = source_schema.trim().to_string();
    }
    if let Some(source_table) = req.source_table {
        updated.source_table = source_table.trim().to_string();
    }
    if let Some(target_connector_id) = req.target_connector_id {
        updated.target_connector_id = target_connector_id.trim().to_string();
    }
    if let Some(target_database) = req.target_database {
        updated.target_database = target_database.trim().to_string();
    }
    if let Some(target_table) = req.target_table {
        updated.target_table = target_table.trim().to_string();
    }
    if let Some(primary_key) = req.primary_key {
        updated.primary_key = primary_key;
    }

    let explicit_cursor_col = req
        .cursor_column
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let explicit_cursor_type = req.cursor_type;

    if let Some(mode) = req.mode {
        updated.mode = mode;
        if mode == SyncMode::FullSnapshot {
            updated.cursor_column = explicit_cursor_col;
            updated.cursor_type = explicit_cursor_type;
            if req.cursor_lookback_seconds.is_none() {
                updated.cursor_lookback_seconds = 0;
            }
        } else {
            if let Some(cc) = explicit_cursor_col {
                updated.cursor_column = Some(cc);
            }
            if let Some(ct) = explicit_cursor_type {
                updated.cursor_type = Some(ct);
            }
            if existing.mode == SyncMode::FullSnapshot
                && updated.cursor_type == Some(CursorType::Timestamp)
                && req.cursor_lookback_seconds.is_none()
            {
                updated.cursor_lookback_seconds = DEFAULT_TIMESTAMP_LOOKBACK_SECONDS;
            }
        }
    } else {
        if let Some(cc) = explicit_cursor_col {
            updated.cursor_column = Some(cc);
        }
        if let Some(ct) = explicit_cursor_type {
            updated.cursor_type = Some(ct);
        }
    }

    if let Some(schema_policy) = req.schema_policy {
        updated.schema_policy = schema_policy;
    }
    if let Some(batch_size) = req.batch_size {
        updated.batch_size = batch_size;
    }
    if let Some(lookback) = req.cursor_lookback_seconds {
        updated.cursor_lookback_seconds = lookback;
    }
    if let Some(safety_lag) = req.cursor_safety_lag_seconds {
        updated.cursor_safety_lag_seconds = safety_lag;
    }
    if let Some(exclude_columns) = req.exclude_columns {
        updated.exclude_columns = exclude_columns;
    }
    if let Some(description) = req.description {
        updated.description = description;
    }
    if let Some(owner_id) = req.owner_id {
        updated.owner_id = owner_id;
    }

    // Reset stale cursor/schema state whenever structural source, target, PK,
    // excluded columns, mode, or cursor identity fields change.
    let schema_changed = updated.source_connector_id != existing.source_connector_id
        || updated.source_schema != existing.source_schema
        || updated.source_table != existing.source_table
        || updated.target_connector_id != existing.target_connector_id
        || updated.target_database != existing.target_database
        || updated.target_table != existing.target_table
        || updated.primary_key != existing.primary_key
        || updated.exclude_columns != existing.exclude_columns;
    let cursor_changed = schema_changed
        || updated.mode != existing.mode
        || updated.cursor_column != existing.cursor_column
        || updated.cursor_type != existing.cursor_type;

    updated.last_cursor_value = if cursor_changed {
        None
    } else {
        existing.last_cursor_value.clone()
    };
    updated.target_schema_snapshot_json = if schema_changed {
        None
    } else {
        existing.target_schema_snapshot_json.clone()
    };
    updated.created_by = existing.created_by.clone();
    updated.created_at = existing.created_at.clone();
    updated.updated_at = now_rfc3339();

    validate_pipeline_fields(&updated)?;
    validate_docs(
        &state,
        &updated.description,
        &updated.owner_id,
        &existing.owner_id,
    )
    .await?;

    let check_source = updated.source_connector_id != existing.source_connector_id
        || updated.source_schema != existing.source_schema
        || updated.source_table != existing.source_table
        || updated.exclude_columns != existing.exclude_columns
        || updated.primary_key != existing.primary_key
        || updated.cursor_column != existing.cursor_column
        || updated.mode != existing.mode;
    let check_target = updated.target_connector_id != existing.target_connector_id
        || updated.target_database != existing.target_database
        || updated.mode != existing.mode;

    if check_source || check_target {
        let (source, target) = load_and_check_connectors(
            &state,
            &updated.source_connector_id,
            &updated.target_connector_id,
        )
        .await?;
        validate_source_and_target(
            &state,
            &source,
            &target,
            &updated,
            check_source,
            check_target,
        )
        .await?;
    }

    // Active-run guard is enforced atomically inside SyncRepo::update_sync_pipeline.
    let ok = state
        .store()
        .update_sync_pipeline(&updated, &auth.user.id)
        .await
        .map_err(ApiFailure::from)?;
    if !ok {
        return Err(not_found_pipeline());
    }

    let owner = owner_ref(&state, &updated.owner_id).await?;
    Ok(Json(SyncPipelineDto::new(&updated, owner)))
}

/// `DELETE /api/v1/sync-pipelines/:id` (`admin` or `editor`).
pub async fn delete_sync_pipeline(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    require_role(auth.user.role, &WRITE_ROLES)?;

    // Active-run guard is enforced atomically inside SyncRepo::delete_sync_pipeline.
    let deleted = state
        .store()
        .delete_sync_pipeline(&id, &auth.user.id)
        .await
        .map_err(ApiFailure::from)?;
    if !deleted {
        return Err(not_found_pipeline());
    }

    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/sync-pipelines/:id/run` (`admin` or `editor`).
pub async fn run_sync_pipeline(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Query(query): Query<RunPipelineQuery>,
) -> ApiResult<(StatusCode, Json<SyncRunDto>)> {
    require_role(auth.user.role, &WRITE_ROLES)?;

    let run = state
        .store()
        .enqueue_sync_run(&id, &auth.user.id, &now_rfc3339())
        .await
        .map_err(ApiFailure::from)?;

    crate::routes::auth::insert_audit(
        &state,
        Some(&auth.user.id),
        "sync_pipeline.run",
        "sync_pipeline",
        Some(&id),
        Some(serde_json::json!({
            "runId": run.id,
            "runSeq": run.run_seq,
        })),
    )
    .await?;

    if !query.wait {
        return Ok((StatusCode::ACCEPTED, Json(SyncRunDto::from(&run))));
    }

    let deadline = Instant::now() + WAIT_TIMEOUT;
    let mut latest = run;
    while Instant::now() < deadline {
        sleep(WAIT_POLL_INTERVAL).await;
        let current = state
            .store()
            .get_sync_run(&latest.id)
            .await
            .map_err(ApiFailure::from)?
            .ok_or_else(|| {
                ApiFailure::from(ApiError::new(
                    404,
                    ErrorCode::NotFound,
                    "sync run not found",
                ))
            })?;
        let is_terminal = current.status.is_terminal();
        latest = current;
        if is_terminal {
            return Ok((StatusCode::OK, Json(SyncRunDto::from(&latest))));
        }
    }

    Ok((StatusCode::ACCEPTED, Json(SyncRunDto::from(&latest))))
}

/// `GET /api/v1/sync-pipelines/:id/runs` (`admin` or `editor`).
pub async fn list_sync_runs(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Query(query): Query<ListRunsQuery>,
) -> ApiResult<Json<Vec<SyncRunDto>>> {
    require_role(auth.user.role, &WRITE_ROLES)?;

    if state
        .store()
        .get_sync_pipeline(&id)
        .await
        .map_err(ApiFailure::from)?
        .is_none()
    {
        return Err(not_found_pipeline());
    }

    let limit = query
        .limit
        .unwrap_or(DEFAULT_RUNS_LIMIT)
        .clamp(MIN_RUNS_LIMIT, MAX_RUNS_LIMIT);

    let runs = state
        .store()
        .list_sync_runs(&id, limit)
        .await
        .map_err(ApiFailure::from)?;

    Ok(Json(runs.iter().map(SyncRunDto::from).collect()))
}

fn not_found_pipeline() -> ApiFailure {
    ApiFailure::from(ApiError::new(
        404,
        ErrorCode::NotFound,
        "sync pipeline not found",
    ))
}

fn sync_already_running(id: &str) -> ApiFailure {
    ApiFailure::from(ApiError::new(
        409,
        ErrorCode::SyncAlreadyRunning,
        format!("sync pipeline already has an active run: {id}"),
    ))
}

fn map_sync_err(err: SyncError) -> ApiFailure {
    ApiFailure::from(ApiError::from(err))
}

fn validate_pipeline_fields(pipeline: &SyncPipeline) -> ApiResult<()> {
    if pipeline.name.is_empty() {
        return Err(validation("the pipeline name must not be empty"));
    }
    if pipeline.source_connector_id.is_empty() {
        return Err(validation("sourceConnectorId must not be empty"));
    }
    if pipeline.target_connector_id.is_empty() {
        return Err(validation("targetConnectorId must not be empty"));
    }
    validate_identifier(&pipeline.source_schema, "source schema").map_err(map_sync_err)?;
    validate_identifier(&pipeline.source_table, "source table").map_err(map_sync_err)?;
    validate_identifier(&pipeline.target_database, "target database").map_err(map_sync_err)?;
    validate_identifier(&pipeline.target_table, "target table").map_err(map_sync_err)?;

    if pipeline.primary_key.is_empty() {
        return Err(validation("primaryKey must contain at least one column"));
    }
    let mut seen_pk = HashSet::with_capacity(pipeline.primary_key.len());
    for pk in &pipeline.primary_key {
        let valid = validate_identifier(pk, "primary key column").map_err(map_sync_err)?;
        if !seen_pk.insert(valid) {
            return Err(validation(format!(
                "duplicate primary key column '{valid}'"
            )));
        }
    }

    for col in &pipeline.exclude_columns {
        validate_identifier(col, "excluded column").map_err(map_sync_err)?;
    }

    match pipeline.mode {
        SyncMode::Incremental => {
            let cursor_col = pipeline
                .cursor_column
                .as_deref()
                .ok_or_else(|| validation("cursorColumn is required for incremental mode"))?;
            validate_identifier(cursor_col, "cursor column").map_err(map_sync_err)?;
            if pipeline.cursor_type.is_none() {
                return Err(validation("cursorType is required for incremental mode"));
            }
        }
        SyncMode::FullSnapshot => {
            if pipeline.cursor_column.is_some() || pipeline.cursor_type.is_some() {
                return Err(validation(
                    "cursorColumn and cursorType are only valid for incremental mode",
                ));
            }
        }
    }

    if pipeline.batch_size <= 0 {
        return Err(validation("batchSize must be a positive integer"));
    }
    if pipeline.cursor_lookback_seconds < 0 {
        return Err(validation("cursorLookbackSeconds must be non-negative"));
    }
    if pipeline.cursor_safety_lag_seconds < 0 {
        return Err(validation("cursorSafetyLagSeconds must be non-negative"));
    }

    Ok(())
}

async fn load_and_check_connectors(
    state: &AppState,
    source_id: &str,
    target_id: &str,
) -> ApiResult<(ConnectorRecord, ConnectorRecord)> {
    let source = state
        .store()
        .get_connector(source_id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| {
            ApiFailure::from(ApiError::new(
                404,
                ErrorCode::NotFound,
                "source connector not found",
            ))
        })?;
    if source.connector_type != "postgres" {
        return Err(validation(format!(
            "source connector must be 'postgres', got '{}'",
            source.connector_type
        )));
    }

    let target = state
        .store()
        .get_connector(target_id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| {
            ApiFailure::from(ApiError::new(
                404,
                ErrorCode::NotFound,
                "target connector not found",
            ))
        })?;
    if target.connector_type != "clickhouse" {
        return Err(validation(format!(
            "target connector must be 'clickhouse', got '{}'",
            target.connector_type
        )));
    }

    Ok((source, target))
}

async fn validate_source_and_target(
    state: &AppState,
    source: &ConnectorRecord,
    target: &ConnectorRecord,
    pipeline: &SyncPipeline,
    check_source: bool,
    check_target: bool,
) -> ApiResult<()> {
    if check_source {
        let source_cols = if source.status == "connected" {
            let secret = decrypt_secret(state.cipher(), source)
                .map_err(|e| ApiFailure::from(e.into_api_error()))?;
            Some(
                introspect_pg_table(
                    source,
                    &secret,
                    state.config().host_allowlist.as_ref(),
                    &pipeline.source_schema,
                    &pipeline.source_table,
                )
                .await
                .map_err(map_sync_err)?,
            )
        } else {
            cached_pg_columns(
                state,
                &source.id,
                &pipeline.source_schema,
                &pipeline.source_table,
            )
            .await?
        };

        if let Some(cols) = source_cols {
            let mapped = map_pg_columns(&cols, &pipeline.exclude_columns).map_err(map_sync_err)?;
            build_create_table_ddl(
                &pipeline.target_database,
                &pipeline.target_table,
                &mapped,
                &pipeline.primary_key,
            )
            .map_err(map_sync_err)?;
            if let Some(cursor_col) = pipeline.cursor_column.as_deref() {
                if !mapped.iter().any(|c| c.name == cursor_col) {
                    return Err(validation(format!(
                        "cursorColumn '{cursor_col}' is missing or excluded from source table"
                    )));
                }
            }
        }
    }

    if check_target && pipeline.mode == SyncMode::FullSnapshot && target.status == "connected" {
        let secret = decrypt_secret(state.cipher(), target)
            .map_err(|e| ApiFailure::from(e.into_api_error()))?;
        let writer = ClickHouseWriter::new(target, secret, state.config().host_allowlist.as_ref())
            .map_err(map_sync_err)?;
        writer
            .ensure_atomic_database(&pipeline.target_database)
            .await
            .map_err(map_sync_err)?;
    }

    Ok(())
}

async fn cached_pg_columns(
    state: &AppState,
    connector_id: &str,
    schema_name: &str,
    table_name: &str,
) -> ApiResult<Option<Vec<PgSourceColumn>>> {
    let tables = state
        .store()
        .list_discovered_tables(connector_id)
        .await
        .map_err(ApiFailure::from)?;
    let Some(table) = tables
        .into_iter()
        .find(|t| t.schema_name == schema_name && t.name == table_name)
    else {
        return Ok(None);
    };
    if table.columns.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        table
            .columns
            .iter()
            .map(pg_source_column_from_discovered)
            .collect(),
    ))
}

fn pg_source_column_from_discovered(col: &DiscoveredColumn) -> PgSourceColumn {
    let lower = col.data_type.trim().to_ascii_lowercase();
    let (udt_name, precision, scale) = parse_pg_format_type(&lower);
    PgSourceColumn {
        name: col.name.clone(),
        udt_name,
        format_type: col.data_type.clone(),
        precision,
        scale,
        nullable: col.nullable,
        has_default: false,
    }
}

fn parse_pg_format_type(lower: &str) -> (String, Option<i32>, Option<i32>) {
    match lower {
        "boolean" | "bool" => return ("bool".to_string(), None, None),
        "smallint" | "int2" => return ("int2".to_string(), None, None),
        "integer" | "int" | "int4" => return ("int4".to_string(), None, None),
        "bigint" | "int8" => return ("int8".to_string(), None, None),
        "real" | "float4" => return ("float4".to_string(), None, None),
        "double precision" | "float8" => return ("float8".to_string(), None, None),
        "numeric" | "decimal" => return ("numeric".to_string(), None, None),
        "text" => return ("text".to_string(), None, None),
        "varchar" | "character varying" => return ("varchar".to_string(), None, None),
        "bpchar" | "character" | "char" => return ("bpchar".to_string(), None, None),
        "uuid" => return ("uuid".to_string(), None, None),
        "json" => return ("json".to_string(), None, None),
        "jsonb" => return ("jsonb".to_string(), None, None),
        "date" => return ("date".to_string(), None, None),
        "timestamp" | "timestamp without time zone" => {
            return ("timestamp".to_string(), None, None);
        }
        "timestamptz" | "timestamp with time zone" => {
            return ("timestamptz".to_string(), None, None);
        }
        _ => {}
    }

    if let Some((p, s)) = parse_numeric_precision_scale(lower) {
        return ("numeric".to_string(), Some(p), Some(s));
    }
    if has_single_digit_arg(lower, "character varying") || has_single_digit_arg(lower, "varchar") {
        return ("varchar".to_string(), None, None);
    }
    if has_single_digit_arg(lower, "character") || has_single_digit_arg(lower, "char") {
        return ("bpchar".to_string(), None, None);
    }
    if has_timestamp_arg(lower, "timestamp", "")
        || has_timestamp_arg(lower, "timestamp", " without time zone")
    {
        return ("timestamp".to_string(), None, None);
    }
    if has_timestamp_arg(lower, "timestamp", " with time zone") {
        return ("timestamptz".to_string(), None, None);
    }

    (lower.to_string(), None, None)
}

fn parse_numeric_precision_scale(lower: &str) -> Option<(i32, i32)> {
    let rest = lower
        .strip_prefix("numeric(")
        .or_else(|| lower.strip_prefix("decimal("))?;
    let inner = rest.strip_suffix(')')?;
    if let Some((p_str, s_str)) = inner.split_once(',') {
        let p = p_str.trim().parse::<i32>().ok()?;
        let s = s_str.trim().parse::<i32>().ok()?;
        Some((p, s))
    } else {
        let p = inner.trim().parse::<i32>().ok()?;
        Some((p, 0))
    }
}

fn has_single_digit_arg(lower: &str, prefix: &str) -> bool {
    lower
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_prefix('('))
        .and_then(|rest| rest.strip_suffix(')'))
        .is_some_and(|inner| !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit()))
}

fn has_timestamp_arg(lower: &str, prefix: &str, suffix: &str) -> bool {
    lower
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_prefix('('))
        .and_then(|rest| rest.strip_suffix(suffix))
        .and_then(|rest| rest.strip_suffix(')'))
        .is_some_and(|inner| !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit()))
}

async fn build_column_preview(
    state: &AppState,
    pipeline: &SyncPipeline,
) -> ApiResult<(Vec<SyncPipelineColumnPreviewDto>, Vec<String>)> {
    let mut columns = Vec::new();
    let mut warnings = Vec::new();

    if let Some(snapshot_json) = pipeline.target_schema_snapshot_json.as_deref() {
        if let Ok(snapshots) = serde_json::from_str::<Vec<ColumnSnapshot>>(snapshot_json) {
            for snap in snapshots {
                if snap.is_unconstrained_numeric {
                    warnings.push(format!(
                        "column '{}' uses unconstrained NUMERIC and is mapped to String",
                        snap.name
                    ));
                }
                columns.push(SyncPipelineColumnPreviewDto {
                    name: snap.name,
                    pg_type: snap.pg_type,
                    clickhouse_type: snap.clickhouse_type,
                    nullable: snap.nullable,
                    is_unconstrained_numeric: snap.is_unconstrained_numeric,
                });
            }
            return Ok((columns, warnings));
        }
    }

    if let Some(source_cols) = cached_pg_columns(
        state,
        &pipeline.source_connector_id,
        &pipeline.source_schema,
        &pipeline.source_table,
    )
    .await?
    {
        match map_pg_columns(&source_cols, &pipeline.exclude_columns) {
            Ok(mapped) => {
                for col in mapped {
                    if col.is_unconstrained_numeric {
                        warnings.push(format!(
                            "column '{}' uses unconstrained NUMERIC and is mapped to String",
                            col.name
                        ));
                    }
                    columns.push(SyncPipelineColumnPreviewDto {
                        name: col.name,
                        pg_type: col.pg_type,
                        clickhouse_type: col.clickhouse_type,
                        nullable: col.nullable,
                        is_unconstrained_numeric: col.is_unconstrained_numeric,
                    });
                }
            }
            Err(SyncError::UnsupportedColumns(bad)) => {
                let list = bad
                    .iter()
                    .map(|c| format!("{} ({})", c.name, c.pg_type))
                    .collect::<Vec<_>>()
                    .join(", ");
                warnings.push(format!(
                    "source table contains unsupported PostgreSQL column types (add to excludeColumns): {list}"
                ));
            }
            Err(err) => {
                warnings.push(err.to_string());
            }
        }
    }

    Ok((columns, warnings))
}
