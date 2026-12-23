//! Connector routes: CRUD, encrypted secrets, streaming CSV/Parquet upload,
//! real connection test/discovery, and admin table queryability toggle
//! (`FR-3`, `FR-6`, `FR-7`, `FR-8`, `FR-10`, `AC-2`, `AC-5`, `AC-6`, `EC-4`).

use std::path::PathBuf;

use axum::extract::{Multipart, Path, State};
use axum::http::StatusCode;
use axum::Json;
use calma_connector::{
    decrypt_secret, detect_upload_format, materialize_uploaded_file, validate_table_name,
    EngineContext, EngineError, EngineRegistry, IngestError,
};
use calma_core::{ApiError, ErrorCode};
use calma_store::{
    ConnectorRecord, ConnectorRepo, DbtRepo, DiscoveredColumn, DiscoveredTable, SyncRepo, UserRole,
    WorkspaceRepo,
};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use crate::middleware::{require_role, validation, AuthUser, ValidJson};
use crate::state::{now_rfc3339, AppState};
use crate::{ApiFailure, ApiResult};

/// The connector types supported by the spec.
const CONNECTOR_TYPES: [&str; 3] = ["postgres", "clickhouse", "local_file"];

/// The body of `POST /api/v1/connectors`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateConnectorRequest {
    /// Unique display name.
    pub name: String,
    /// `postgres`, `clickhouse` or `local_file`.
    #[serde(rename = "type")]
    pub connector_type: String,
    /// Host name or IP address of the source.
    pub host: Option<String>,
    /// TCP port of the source.
    pub port: Option<u16>,
    /// Database name.
    pub database: Option<String>,
    /// Schema name.
    pub schema: Option<String>,
    /// User name.
    pub username: Option<String>,
    /// The secret; it is encrypted before it is stored and never returned.
    pub password: Option<String>,
    /// Whether TLS is used.
    pub tls: Option<bool>,
}

/// The public representation of a connector (`ConnectorDto` in the spec).
///
/// The DTO never contains a password — only the `hasPassword` flag (`AC-2`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorDto {
    /// Stable identifier of the connector.
    pub id: String,
    /// Display name.
    pub name: String,
    /// `postgres`, `clickhouse` or `local_file`.
    #[serde(rename = "type")]
    pub connector_type: String,
    /// Host name or IP address of the source.
    pub host: Option<String>,
    /// TCP port of the source.
    pub port: Option<i64>,
    /// Database name.
    pub database: Option<String>,
    /// Schema name.
    pub schema: Option<String>,
    /// User name.
    pub username: Option<String>,
    /// Whether a secret is stored for this connector.
    pub has_password: bool,
    /// Whether TLS is used.
    pub tls: bool,
    /// `connected`, `disconnected` or `error`.
    pub status: String,
    /// The last connection error.
    pub last_error: Option<String>,
    /// The timestamp of the last connection test.
    pub last_tested_at: Option<String>,
    /// The discovered tables (empty in Milestone M1).
    pub tables: Vec<DiscoveredTableDto>,
}

/// A discovered source table (`DiscoveredTableDto` in the spec).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredTableDto {
    /// Stable identifier.
    pub id: String,
    /// The schema the table lives in.
    pub schema_name: String,
    /// The table name.
    pub name: String,
    /// `table`, `view`, `materialized_view` or `parquet`.
    pub table_type: String,
    /// Whether the table may be queried.
    pub is_queryable: bool,
    /// The row count, if known.
    pub row_count: Option<i64>,
    /// The columns of the table.
    pub columns: Vec<DiscoveredColumnDto>,
}

/// A discovered column.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredColumnDto {
    /// The column name.
    pub name: String,
    /// The SQL data type.
    pub data_type: String,
    /// Whether the column accepts `NULL`.
    pub nullable: bool,
    /// Whether the column is part of the primary key.
    pub is_primary_key: bool,
}

impl From<&DiscoveredColumn> for DiscoveredColumnDto {
    fn from(column: &DiscoveredColumn) -> Self {
        Self {
            name: column.name.clone(),
            data_type: column.data_type.clone(),
            nullable: column.nullable,
            is_primary_key: column.is_primary_key,
        }
    }
}

impl From<&DiscoveredTable> for DiscoveredTableDto {
    fn from(table: &DiscoveredTable) -> Self {
        Self {
            id: table.id.clone(),
            schema_name: table.schema_name.clone(),
            name: table.name.clone(),
            table_type: table.table_type.clone(),
            is_queryable: table.is_queryable,
            row_count: table.row_count,
            columns: table
                .columns
                .iter()
                .map(DiscoveredColumnDto::from)
                .collect(),
        }
    }
}

impl ConnectorDto {
    /// Build a DTO attaching the connector's discovered tables.
    pub fn with_tables(record: &ConnectorRecord, tables: &[DiscoveredTable]) -> Self {
        let mut dto = Self::from(record);
        dto.tables = tables.iter().map(DiscoveredTableDto::from).collect();
        dto
    }
}

impl From<&ConnectorRecord> for ConnectorDto {
    fn from(record: &ConnectorRecord) -> Self {
        Self {
            id: record.id.clone(),
            name: record.name.clone(),
            connector_type: record.connector_type.clone(),
            host: record.host.clone(),
            port: record.port,
            database: record.database_name.clone(),
            schema: record.schema_name.clone(),
            username: record.username.clone(),
            has_password: record
                .password_ciphertext
                .as_ref()
                .map(|ciphertext| !ciphertext.is_empty())
                .unwrap_or(false),
            tls: record.tls,
            status: record.status.clone(),
            last_error: record.last_error.clone(),
            last_tested_at: record.last_tested_at.clone(),
            tables: Vec::new(),
        }
    }
}

/// The body of `PATCH /api/v1/connectors/:id`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateConnectorRequest {
    pub name: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub database: Option<String>,
    pub schema: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub tls: Option<bool>,
}

/// List all connectors (`admin` or `editor`), including discovered tables.
pub async fn list_connectors(
    State(state): State<AppState>,
    auth: AuthUser,
) -> ApiResult<Json<Vec<ConnectorDto>>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;

    let connectors = state
        .store()
        .list_connectors()
        .await
        .map_err(ApiFailure::from)?;

    let mut out = Vec::with_capacity(connectors.len());
    for record in &connectors {
        let tables = state
            .store()
            .list_discovered_tables(&record.id)
            .await
            .map_err(ApiFailure::from)?;
        out.push(ConnectorDto::with_tables(record, &tables));
    }

    Ok(Json(out))
}

/// Create a connector (`admin` or `editor`).
///
/// The password is encrypted with `AES-256-GCM` using the connector id as
/// associated data, so a ciphertext cannot be moved to another connector
/// (`FR-3`, `AC-2`).
pub async fn create_connector(
    State(state): State<AppState>,
    auth: AuthUser,
    body: ValidJson<CreateConnectorRequest>,
) -> ApiResult<(StatusCode, Json<ConnectorDto>)> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;

    let body = body.0;
    let name = body.name.trim().to_string();
    if name.is_empty() {
        return Err(validation("the connector name must not be empty"));
    }

    let connector_type = body.connector_type.trim().to_ascii_lowercase();
    if !CONNECTOR_TYPES.contains(&connector_type.as_str()) {
        return Err(validation("the connector type is not supported"));
    }

    if let Some(host) = body.host.as_deref() {
        ensure_host_allowed(state.config(), host, body.port).await?;
    }

    let id = Uuid::new_v4().to_string();

    let mut password_ciphertext = None;
    let mut password_nonce = None;
    let mut key_id = None;
    if let Some(password) = body.password.as_deref().filter(|value| !value.is_empty()) {
        let secret = state
            .cipher()
            .encrypt(&id, password)
            .map_err(ApiFailure::from)?;
        password_ciphertext = Some(secret.ciphertext);
        password_nonce = Some(secret.nonce.to_vec());
        key_id = Some(secret.key_id);
    }

    let now = now_rfc3339();
    let record = ConnectorRecord {
        id: id.clone(),
        name,
        connector_type: connector_type.clone(),
        host: body.host,
        port: body.port.map(i64::from),
        database_name: body.database,
        schema_name: body.schema,
        username: body.username,
        password_ciphertext,
        password_nonce,
        key_id,
        tls: body.tls.unwrap_or(false),
        status: "disconnected".to_string(),
        last_error: None,
        last_tested_at: None,
        created_by: auth.user.id.clone(),
        created_at: now.clone(),
        updated_at: now,
    };

    state
        .store()
        .create_connector(&record)
        .await
        .map_err(ApiFailure::from)?;

    crate::routes::auth::insert_audit(
        &state,
        Some(&auth.user.id),
        "connector.create",
        "connector",
        Some(&record.id),
        Some(serde_json::json!({ "type": connector_type })),
    )
    .await?;

    Ok((StatusCode::CREATED, Json(ConnectorDto::from(&record))))
}

/// Update an existing connector (`admin` or `editor`, `FR-6`).
pub async fn update_connector(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    body: ValidJson<UpdateConnectorRequest>,
) -> ApiResult<Json<ConnectorDto>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;

    let mut record = state
        .store()
        .get_connector(&id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| {
            ApiFailure::from(ApiError::new(
                404,
                ErrorCode::NotFound,
                "connector not found",
            ))
        })?;

    let body = body.0;
    if let Some(name) = body.name {
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            return Err(validation("the connector name must not be empty"));
        }
        record.name = trimmed;
    }
    if let Some(host) = body.host {
        ensure_host_allowed(
            state.config(),
            &host,
            body.port
                .or_else(|| record.port.and_then(|p| u16::try_from(p).ok())),
        )
        .await?;
        record.host = Some(host);
    }
    if let Some(port) = body.port {
        record.port = Some(i64::from(port));
    }
    if let Some(database) = body.database {
        record.database_name = Some(database);
    }
    if let Some(schema) = body.schema {
        record.schema_name = Some(schema);
    }
    if let Some(username) = body.username {
        record.username = Some(username);
    }
    if let Some(tls) = body.tls {
        record.tls = tls;
    }
    if let Some(password) = body.password.as_deref().filter(|value| !value.is_empty()) {
        let secret = state
            .cipher()
            .encrypt(&record.id, password)
            .map_err(ApiFailure::from)?;
        record.password_ciphertext = Some(secret.ciphertext);
        record.password_nonce = Some(secret.nonce.to_vec());
        record.key_id = Some(secret.key_id);
    }

    record.updated_at = now_rfc3339();
    state
        .store()
        .update_connector(&record)
        .await
        .map_err(ApiFailure::from)?;

    crate::routes::auth::insert_audit(
        &state,
        Some(&auth.user.id),
        "connector.update",
        "connector",
        Some(&record.id),
        Some(serde_json::json!({ "type": record.connector_type })),
    )
    .await?;

    let tables = state
        .store()
        .list_discovered_tables(&record.id)
        .await
        .map_err(ApiFailure::from)?;

    Ok(Json(ConnectorDto::with_tables(&record, &tables)))
}

/// Delete a connector and clean up any materialized local Parquet files (`FR-6`).
pub async fn delete_connector(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;

    let ws_guard = state.lock_workspace_write().await;

    let blocking_pipelines = state
        .store()
        .list_sync_pipelines_for_connector(&id)
        .await
        .map_err(ApiFailure::from)?;
    let blocking_datasets = state
        .store()
        .list_datasets_referencing_connector(&id)
        .await
        .map_err(ApiFailure::from)?;
    let blocking_dbt_projects = state
        .store()
        .list_dbt_projects_for_connector(&id)
        .await
        .map_err(ApiFailure::from)?;
    if !blocking_pipelines.is_empty()
        || !blocking_datasets.is_empty()
        || !blocking_dbt_projects.is_empty()
    {
        return Err(ApiFailure::from(
            ApiError::new(
                409,
                ErrorCode::Conflict,
                "connector is still referenced by sync pipelines, datasets, or dbt projects",
            )
            .with_details(serde_json::json!({
                "syncPipelineIds": blocking_pipelines,
                "datasetIds": blocking_datasets,
                "dbtProjectIds": blocking_dbt_projects,
            })),
        ));
    }

    let deleted = state
        .store()
        .delete_connector(&id)
        .await
        .map_err(ApiFailure::from)?;
    if !deleted {
        return Err(ApiFailure::from(ApiError::new(
            404,
            ErrorCode::NotFound,
            "connector not found",
        )));
    }

    drop(ws_guard);

    let parquet_dir = state.config().data_dir.join("parquet").join(&id);
    let _ = tokio::fs::remove_dir_all(&parquet_dir).await;

    crate::routes::auth::insert_audit(
        &state,
        Some(&auth.user.id),
        "connector.delete",
        "connector",
        Some(&id),
        None,
    )
    .await?;

    Ok(StatusCode::NO_CONTENT)
}

/// Upload a CSV or Parquet file, infer its schema via DataFusion, materialize
/// it to Parquet, and register it under a new or existing `local_file`
/// connector (`FR-8`, `AC-6`, `EC-4`).
pub async fn upload_connector_file(
    State(state): State<AppState>,
    auth: AuthUser,
    mut multipart: Multipart,
) -> ApiResult<(StatusCode, Json<ConnectorDto>)> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;

    let uploads_dir = state.config().data_dir.join("uploads");
    tokio::fs::create_dir_all(&uploads_dir).await.map_err(|e| {
        ApiFailure::from(ApiError::new(
            500,
            ErrorCode::InternalError,
            format!("failed to prepare uploads directory: {e}"),
        ))
    })?;

    let max_bytes = state.config().max_upload_bytes;
    let mut name: Option<String> = None;
    let mut table_name: Option<String> = None;
    let mut connector_id: Option<String> = None;
    let mut staged_file: Option<(PathBuf, calma_connector::UploadFormat)> = None;

    let parse_result: ApiResult<()> = async {
        while let Some(mut field) = multipart
            .next_field()
            .await
            .map_err(|e| validation(format!("invalid multipart form payload: {e}")))?
        {
            let field_name = field.name().unwrap_or_default().to_string();
            match field_name.as_str() {
                "name" => {
                    let val = field
                        .text()
                        .await
                        .map_err(|e| validation(format!("invalid name field: {e}")))?;
                    let trimmed = val.trim().to_string();
                    if !trimmed.is_empty() {
                        name = Some(trimmed);
                    }
                }
                "tableName" => {
                    let val = field
                        .text()
                        .await
                        .map_err(|e| validation(format!("invalid tableName field: {e}")))?;
                    let trimmed = val.trim().to_string();
                    if !trimmed.is_empty() {
                        table_name = Some(trimmed);
                    }
                }
                "connectorId" => {
                    let val = field
                        .text()
                        .await
                        .map_err(|e| validation(format!("invalid connectorId field: {e}")))?;
                    let trimmed = val.trim().to_string();
                    if !trimmed.is_empty() {
                        connector_id = Some(trimmed);
                    }
                }
                "file" => {
                    if staged_file.is_some() {
                        return Err(validation(
                            "only one file field may be uploaded per request",
                        ));
                    }
                    let format = detect_upload_format(field.file_name()).map_err(validation)?;

                    // Server-generated UUID path: the client filename NEVER enters the path (`EC-4`).
                    let staged_path =
                        uploads_dir.join(format!("{}{}", Uuid::new_v4(), format.extension()));
                    let mut out = tokio::fs::File::create(&staged_path).await.map_err(|e| {
                        ApiFailure::from(ApiError::new(
                            500,
                            ErrorCode::InternalError,
                            format!("failed to create temp upload file: {e}"),
                        ))
                    })?;

                    let mut written: u64 = 0;
                    let stream_res: ApiResult<()> =
                        async {
                            while let Some(chunk) = field.chunk().await.map_err(|e| {
                                validation(format!("failed reading upload stream: {e}"))
                            })? {
                                written = written.saturating_add(chunk.len() as u64);
                                if written > max_bytes {
                                    return Err(ApiFailure::from(ApiError::new(
                                        413,
                                        ErrorCode::ByteLimitExceeded,
                                        format!("uploaded file exceeds the {max_bytes}-byte limit"),
                                    )));
                                }
                                out.write_all(&chunk).await.map_err(|e| {
                                    ApiFailure::from(ApiError::new(
                                        500,
                                        ErrorCode::InternalError,
                                        format!("failed writing temp upload file: {e}"),
                                    ))
                                })?;
                            }
                            out.flush().await.map_err(|e| {
                                ApiFailure::from(ApiError::new(
                                    500,
                                    ErrorCode::InternalError,
                                    format!("failed flushing temp upload file: {e}"),
                                ))
                            })?;
                            Ok(())
                        }
                        .await;

                    if let Err(err) = stream_res {
                        drop(out);
                        let _ = tokio::fs::remove_file(&staged_path).await;
                        return Err(err);
                    }
                    staged_file = Some((staged_path, format));
                }
                _ => {}
            }
        }
        Ok(())
    }
    .await;

    if let Err(err) = parse_result {
        if let Some((path, _)) = staged_file {
            let _ = tokio::fs::remove_file(path).await;
        }
        return Err(err);
    }

    let Some((staged_path, format)) = staged_file else {
        return Err(validation("the 'file' multipart field is required"));
    };

    let cleanup = |p: PathBuf| async move {
        let _ = tokio::fs::remove_file(p).await;
    };

    let validated_table_name = match table_name.as_deref() {
        Some(raw) => match validate_table_name(raw) {
            Ok(valid) => valid,
            Err(msg) => {
                cleanup(staged_path).await;
                return Err(validation(msg));
            }
        },
        None => {
            cleanup(staged_path).await;
            return Err(validation("the 'tableName' field is required"));
        }
    };

    // Resolve existing connector or prepare a new `local_file` connector.
    let (mut record, is_new_connector) = match connector_id {
        Some(existing_id) => {
            let existing = state
                .store()
                .get_connector(&existing_id)
                .await
                .map_err(ApiFailure::from)?;
            match existing {
                Some(rec) if rec.connector_type == "local_file" => (rec, false),
                Some(_) => {
                    cleanup(staged_path).await;
                    return Err(validation(
                        "uploads can only be attached to a 'local_file' connector",
                    ));
                }
                None => {
                    cleanup(staged_path).await;
                    return Err(ApiFailure::from(ApiError::new(
                        404,
                        ErrorCode::NotFound,
                        "connector not found",
                    )));
                }
            }
        }
        None => {
            let Some(connector_name) = name else {
                cleanup(staged_path).await;
                return Err(validation(
                    "the 'name' field is required when creating a new local_file connector",
                ));
            };
            let now = now_rfc3339();
            (
                ConnectorRecord {
                    id: Uuid::new_v4().to_string(),
                    name: connector_name,
                    connector_type: "local_file".to_string(),
                    host: None,
                    port: None,
                    database_name: None,
                    schema_name: Some("public".to_string()),
                    username: None,
                    password_ciphertext: None,
                    password_nonce: None,
                    key_id: None,
                    tls: false,
                    status: "connected".to_string(),
                    last_error: None,
                    last_tested_at: Some(now.clone()),
                    created_by: auth.user.id.clone(),
                    created_at: now.clone(),
                    updated_at: now,
                },
                true,
            )
        }
    };

    let table_id = Uuid::new_v4().to_string();
    let parquet_root = state.config().data_dir.join("parquet");
    let materialized = materialize_uploaded_file(
        &staged_path,
        format,
        &parquet_root,
        &record.id,
        &table_id,
        &validated_table_name,
    )
    .await;

    // Always delete the temporary staged upload file once materialization finishes.
    cleanup(staged_path).await;

    let new_table = materialized.map_err(|err| match err {
        IngestError::InvalidFile(msg) => validation(msg),
        IngestError::Storage(msg) => {
            ApiFailure::from(ApiError::new(500, ErrorCode::InternalError, msg))
        }
    })?;

    if is_new_connector {
        if let Err(err) = state.store().create_connector(&record).await {
            if let Some(p) = new_table.file_path.as_deref() {
                let _ = tokio::fs::remove_file(p).await;
            }
            return Err(ApiFailure::from(err));
        }
    }

    let mut tables = state
        .store()
        .list_discovered_tables(&record.id)
        .await
        .map_err(ApiFailure::from)?;

    let mut replaced_path: Option<String> = None;
    if let Some(existing) = tables
        .iter_mut()
        .find(|t| t.schema_name == new_table.schema_name && t.name == new_table.name)
    {
        replaced_path = existing.file_path.clone();
        *existing = new_table.clone();
    } else {
        tables.push(new_table.clone());
    }

    state
        .store()
        .replace_discovered_tables(&record.id, &tables)
        .await
        .map_err(ApiFailure::from)?;

    if let Some(old_path) = replaced_path {
        if Some(old_path.as_str()) != new_table.file_path.as_deref() {
            let _ = tokio::fs::remove_file(old_path).await;
        }
    }

    if !is_new_connector {
        let now = now_rfc3339();
        record.status = "connected".to_string();
        record.last_error = None;
        record.last_tested_at = Some(now.clone());
        record.updated_at = now;
        state
            .store()
            .update_connector(&record)
            .await
            .map_err(ApiFailure::from)?;
    }

    crate::routes::auth::insert_audit(
        &state,
        Some(&auth.user.id),
        "connector.upload",
        "connector",
        Some(&record.id),
        Some(serde_json::json!({
            "tableName": new_table.name,
            "rowCount": new_table.row_count,
        })),
    )
    .await?;

    let persisted_tables = state
        .store()
        .list_discovered_tables(&record.id)
        .await
        .map_err(ApiFailure::from)?;

    Ok((
        StatusCode::CREATED,
        Json(ConnectorDto::with_tables(&record, &persisted_tables)),
    ))
}

/// Response body of `POST /api/v1/connectors/:id/test` (`AC-5`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestConnectorResponse {
    pub success: bool,
    pub status: String,
    pub error: Option<String>,
    pub tables: Vec<DiscoveredTableDto>,
}

/// Request body of `PATCH /api/v1/connectors/:id/tables/:tableId` (`FR-10`).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToggleTableRequest {
    pub is_queryable: bool,
}

/// Response body of `PATCH /api/v1/connectors/:id/tables/:tableId`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToggleTableResponse {
    pub id: String,
    pub is_queryable: bool,
}

/// Test a connector against its real source system and persist discovered
/// tables (`FR-7`, `AC-5`, `EC-2`, `EC-13`).
pub async fn test_connector(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<TestConnectorResponse>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;

    let mut connector = state
        .store()
        .get_connector(&id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| {
            ApiFailure::from(ApiError::new(
                404,
                ErrorCode::NotFound,
                "connector not found",
            ))
        })?;

    let secret = decrypt_secret(state.cipher(), &connector)
        .map_err(|e| ApiFailure::from(e.into_api_error()))?;

    let existing_tables = state
        .store()
        .list_discovered_tables(&connector.id)
        .await
        .map_err(ApiFailure::from)?;

    let registry = EngineRegistry::with_default_engines();
    let engine = registry
        .engine_for(&connector.connector_type)
        .map_err(|e| ApiFailure::from(e.into_api_error()))?;

    let ctx = EngineContext::new(&connector, secret, state.config().host_allowlist.as_ref())
        .with_tables(&existing_tables);

    let now = now_rfc3339();
    match engine.discover(&ctx).await {
        Ok(mut discovered) => {
            // Preserve existing table IDs and admin `is_queryable` toggles across re-tests.
            for tbl in &mut discovered {
                if let Some(prev) = existing_tables
                    .iter()
                    .find(|p| p.schema_name == tbl.schema_name && p.name == tbl.name)
                {
                    tbl.id = prev.id.clone();
                    tbl.is_queryable = prev.is_queryable;
                }
            }

            state
                .store()
                .replace_discovered_tables(&connector.id, &discovered)
                .await
                .map_err(ApiFailure::from)?;

            connector.status = "connected".to_string();
            connector.last_error = None;
            connector.last_tested_at = Some(now.clone());
            connector.updated_at = now;
            state
                .store()
                .update_connector(&connector)
                .await
                .map_err(ApiFailure::from)?;

            crate::routes::auth::insert_audit(
                &state,
                Some(&auth.user.id),
                "connector.test",
                "connector",
                Some(&connector.id),
                Some(serde_json::json!({
                    "success": true,
                    "tableCount": discovered.len()
                })),
            )
            .await?;

            Ok(Json(TestConnectorResponse {
                success: true,
                status: "connected".to_string(),
                error: None,
                tables: discovered.iter().map(DiscoveredTableDto::from).collect(),
            }))
        }
        Err(EngineError::HostNotAllowed(msg)) => {
            // SSRF / allowlist failure rejects immediately with 400 VALIDATION_ERROR (`EC-13`).
            Err(ApiFailure::from(
                EngineError::HostNotAllowed(msg).into_api_error(),
            ))
        }
        Err(EngineError::SecretDecryptionFailed) => Err(ApiFailure::from(
            EngineError::SecretDecryptionFailed.into_api_error(),
        )),
        Err(err) => {
            // Connection / auth / upstream failure persists `status = "error"` and
            // returns HTTP 200 with `{ success: false, status: "error", tables: [] }` (`AC-5`).
            let message = match err {
                EngineError::Connection(m)
                | EngineError::Authentication(m)
                | EngineError::Upstream(m)
                | EngineError::NotReadOnly(m)
                | EngineError::TableNotQueryable(m) => m,
                EngineError::Timeout => "connection or discovery timed out".to_string(),
                EngineError::ByteLimitExceeded => {
                    "schema discovery response exceeded the byte limit".to_string()
                }
                EngineError::HostNotAllowed(_) | EngineError::SecretDecryptionFailed => {
                    unreachable!()
                }
            };

            connector.status = "error".to_string();
            connector.last_error = Some(message.clone());
            connector.last_tested_at = Some(now.clone());
            connector.updated_at = now;
            state
                .store()
                .update_connector(&connector)
                .await
                .map_err(ApiFailure::from)?;

            crate::routes::auth::insert_audit(
                &state,
                Some(&auth.user.id),
                "connector.test",
                "connector",
                Some(&connector.id),
                Some(serde_json::json!({ "success": false })),
            )
            .await?;

            Ok(Json(TestConnectorResponse {
                success: false,
                status: "error".to_string(),
                error: Some(message),
                tables: Vec::new(),
            }))
        }
    }
}

/// Toggle `is_queryable` on a discovered table (`admin` only, `FR-10`, `AC-7`).
pub async fn toggle_table_queryable(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((connector_id, table_id)): Path<(String, String)>,
    body: ValidJson<ToggleTableRequest>,
) -> ApiResult<Json<ToggleTableResponse>> {
    require_role(auth.user.role, &[UserRole::Admin])?;

    let tables = state
        .store()
        .list_discovered_tables(&connector_id)
        .await
        .map_err(ApiFailure::from)?;

    if !tables.iter().any(|t| t.id == table_id) {
        return Err(ApiFailure::from(ApiError::new(
            404,
            ErrorCode::NotFound,
            "discovered table not found for connector",
        )));
    }

    let updated = state
        .store()
        .set_table_queryable(&table_id, body.0.is_queryable)
        .await
        .map_err(ApiFailure::from)?;
    if !updated {
        return Err(ApiFailure::from(ApiError::new(
            404,
            ErrorCode::NotFound,
            "discovered table not found",
        )));
    }

    crate::routes::auth::insert_audit(
        &state,
        Some(&auth.user.id),
        "connector.table.toggle",
        "data_source_table",
        Some(&table_id),
        Some(serde_json::json!({
            "connectorId": connector_id,
            "isQueryable": body.0.is_queryable
        })),
    )
    .await?;

    Ok(Json(ToggleTableResponse {
        id: table_id,
        is_queryable: body.0.is_queryable,
    }))
}

/// Whether **every** resolved address of a host is allowed.
///
/// A host that resolves to an allowed *and* a forbidden address is rejected
/// as well (DNS rebinding): the resolved address set must be non-empty and
/// fully covered by the allowlist.
///
/// The definition lives in the connector crate, because the same check runs
/// again at connect time, right before a socket is opened (`FR-6`).
pub use calma_connector::every_address_allowed;

/// Reject a connector whose host is not covered by the allowlist.
///
/// The check itself lives in the connector crate, which repeats it at
/// connect time (`FR-6`, `EC-13`).
async fn ensure_host_allowed(
    config: &calma_core::AppConfig,
    host: &str,
    port: Option<u16>,
) -> ApiResult<()> {
    calma_connector::ensure_host_allowed(config.host_allowlist.as_ref(), host, port)
        .await
        .map_err(|err| ApiFailure::from(err.into_api_error()))
}
