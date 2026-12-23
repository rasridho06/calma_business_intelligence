//! `dbt` project registry, safe bundle upload, artifact import & node catalog
//! routes (`Spec 02 M1`: `FR-1`, `FR-2`, `FR-7`, `FR-8`, `EC-3`, `AC-2`, `AC-6`).

use axum::extract::{Multipart, Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use calma_connector::decrypt_secret;
use calma_core::{ApiError, ErrorCode};
use calma_dbt::{
    extract_dbt_bundle, parse_manifest_json, parse_run_results_json, probe_dbt_runtime,
    runtime_cannot_be_provisioned, validate_dbt_selector, validate_local_project_dir,
    DbtRuntimeStatus, ValidatedLocalProject, MAX_ARTIFACT_BYTES,
};
use calma_store::{
    ConnectorRepo, DbtCommand, DbtNodeColumnRecord, DbtNodeRecord, DbtProjectRecord,
    DbtProjectSummary, DbtRepo, DbtRunNodeResultRecord, DbtRunRecord, DbtRunStatus, DbtSourceMode,
    NewDbtRun, UserRole,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::middleware::{require_role, validation, AuthUser, ValidJson};
use crate::state::{now_rfc3339, AppState};
use crate::{ApiFailure, ApiResult};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateDbtProjectRequest {
    pub name: String,
    pub source_mode: DbtSourceMode,
    pub local_path: Option<String>,
    pub target_connector_id: String,
    pub target_schema: String,
    pub threads: Option<i64>,
    pub timeout_secs: Option<i64>,
    pub allow_network_packages: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateDbtProjectRequest {
    pub name: Option<String>,
    pub local_path: Option<String>,
    pub target_connector_id: Option<String>,
    pub target_schema: Option<String>,
    pub threads: Option<i64>,
    pub timeout_secs: Option<i64>,
    pub allow_network_packages: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DbtProjectDto {
    pub id: String,
    pub name: String,
    pub source_mode: String,
    pub local_path: Option<String>,
    pub bundle_hash: Option<String>,
    pub dbt_project_name: Option<String>,
    pub target_connector_id: String,
    pub target_connector_type: String,
    pub target_schema: String,
    pub threads: i64,
    pub timeout_secs: i64,
    pub allow_network_packages: bool,
    pub node_count: usize,
    pub last_manifest_at: Option<String>,
    pub last_run_status: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DbtNodeColumnDto {
    pub name: String,
    pub data_type: Option<String>,
    pub description: Option<String>,
    pub not_null: bool,
    pub unique: bool,
    pub accepted_values: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DbtNodeLastResultDto {
    pub status: String,
    pub execution_time_ms: i64,
    pub rows_affected: Option<i64>,
    pub failures: Option<i64>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DbtNodeDto {
    pub unique_id: String,
    pub resource_type: String,
    pub package_name: String,
    pub name: String,
    pub database_name: Option<String>,
    pub schema_name: String,
    pub relation_name: String,
    pub materialization: Option<String>,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub contract_enforced: bool,
    pub depends_on: Vec<String>,
    pub compiled_sql: Option<String>,
    pub raw_sql: Option<String>,
    pub columns: Vec<DbtNodeColumnDto>,
    pub last_result: Option<DbtNodeLastResultDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DbtRunSummaryDto {
    pub id: String,
    pub project_id: String,
    pub run_seq: i64,
    pub command: String,
    pub status: String,
    pub models_succeeded: i64,
    pub models_failed: i64,
    pub tests_passed: i64,
    pub tests_failed: i64,
    pub error_summary: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub created_at: String,
}

impl From<&DbtRunRecord> for DbtRunSummaryDto {
    fn from(r: &DbtRunRecord) -> Self {
        Self {
            id: r.id.clone(),
            project_id: r.project_id.clone(),
            run_seq: r.run_seq,
            command: r.command.as_str().to_string(),
            status: r.status.as_str().to_string(),
            models_succeeded: r.models_succeeded,
            models_failed: r.models_failed,
            tests_passed: r.tests_passed,
            tests_failed: r.tests_failed,
            error_summary: r.error_summary.clone(),
            started_at: r.started_at.clone(),
            finished_at: r.finished_at.clone(),
            created_at: r.created_at.clone(),
        }
    }
}

async fn to_project_dto(
    state: &AppState,
    project: &DbtProjectRecord,
) -> Result<DbtProjectDto, ApiFailure> {
    let target_connector_type = state
        .store()
        .get_connector(&project.target_connector_id)
        .await
        .map_err(ApiFailure::from)?
        .map(|c| c.connector_type)
        .unwrap_or_else(|| "unknown".to_string());
    let node_count = state
        .store()
        .count_dbt_nodes(&project.id)
        .await
        .map_err(ApiFailure::from)?
        .max(0) as usize;
    let last_run_status = state
        .store()
        .list_dbt_runs(&project.id, 1)
        .await
        .map_err(ApiFailure::from)?
        .first()
        .map(|r| r.status.as_str().to_string());

    Ok(DbtProjectDto {
        id: project.id.clone(),
        name: project.name.clone(),
        source_mode: project.source_mode.as_str().to_string(),
        local_path: project.local_path.clone(),
        bundle_hash: project.bundle_hash.clone(),
        dbt_project_name: project.dbt_project_name.clone(),
        target_connector_id: project.target_connector_id.clone(),
        target_connector_type,
        target_schema: project.target_schema.clone(),
        threads: project.threads,
        timeout_secs: project.timeout_secs,
        allow_network_packages: project.allow_network_packages,
        node_count,
        last_manifest_at: project.last_manifest_at.clone(),
        last_run_status,
        created_at: project.created_at.clone(),
        updated_at: project.updated_at.clone(),
    })
}

async fn validate_target_connector(
    state: &AppState,
    connector_id: &str,
) -> Result<String, ApiFailure> {
    let trimmed = connector_id.trim();
    if trimmed.is_empty() {
        return Err(validation("targetConnectorId must not be empty"));
    }
    let conn = state
        .store()
        .get_connector(trimmed)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| {
            ApiFailure::from(ApiError::new(
                404,
                ErrorCode::NotFound,
                "target connector not found",
            ))
        })?;
    if !matches!(conn.connector_type.as_str(), "postgres" | "clickhouse") {
        return Err(validation(format!(
            "dbt projects only support 'postgres' or 'clickhouse' connectors, got '{}'",
            conn.connector_type
        )));
    }
    Ok(conn.connector_type)
}

fn validate_threads_and_timeout(threads: i64, timeout_secs: i64) -> Result<(), ApiFailure> {
    if !(1..=8).contains(&threads) {
        return Err(validation("threads must be between 1 and 8"));
    }
    if !(1..=3600).contains(&timeout_secs) {
        return Err(validation("timeoutSecs must be between 1 and 3600"));
    }
    Ok(())
}

async fn read_bounded_field(
    field: &mut axum::extract::multipart::Field<'_>,
    max_bytes: usize,
    label: &str,
) -> Result<Vec<u8>, ApiFailure> {
    let mut out = Vec::new();
    while let Some(chunk) = field
        .chunk()
        .await
        .map_err(|e| validation(format!("failed to read multipart field '{label}': {e}")))?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ApiFailure::from(ApiError::new(
                413,
                ErrorCode::ByteLimitExceeded,
                format!("uploaded field '{label}' exceeds ceiling of {max_bytes} bytes"),
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn validate_local_project_dir_async(
    projects_root: Option<std::path::PathBuf>,
    raw_path: String,
) -> Result<ValidatedLocalProject, ApiFailure> {
    tokio::task::spawn_blocking(move || {
        validate_local_project_dir(projects_root.as_deref(), &raw_path)
    })
    .await
    .map_err(|e| {
        ApiFailure::from(ApiError::new(
            500,
            ErrorCode::InternalError,
            format!("local_path validation task failed: {e}"),
        ))
    })?
    .map_err(|e| ApiFailure::from(e.into_api_error()))
}

impl From<DbtProjectSummary> for DbtProjectDto {
    fn from(s: DbtProjectSummary) -> Self {
        Self {
            id: s.project.id,
            name: s.project.name,
            source_mode: s.project.source_mode.as_str().to_string(),
            local_path: s.project.local_path,
            bundle_hash: s.project.bundle_hash,
            dbt_project_name: s.project.dbt_project_name,
            target_connector_id: s.project.target_connector_id,
            target_connector_type: s.target_connector_type,
            target_schema: s.project.target_schema,
            threads: s.project.threads,
            timeout_secs: s.project.timeout_secs,
            allow_network_packages: s.project.allow_network_packages,
            node_count: s.node_count.max(0) as usize,
            last_manifest_at: s.project.last_manifest_at,
            last_run_status: s.last_run_status,
            created_at: s.project.created_at,
            updated_at: s.project.updated_at,
        }
    }
}

/// `GET /api/v1/dbt-projects`
pub async fn list_dbt_projects(
    State(state): State<AppState>,
    auth: AuthUser,
) -> ApiResult<Json<serde_json::Value>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    let summaries = state
        .store()
        .list_dbt_project_summaries()
        .await
        .map_err(ApiFailure::from)?;
    let dtos: Vec<DbtProjectDto> = summaries.into_iter().map(DbtProjectDto::from).collect();
    Ok(Json(serde_json::json!({ "projects": dtos })))
}

/// `POST /api/v1/dbt-projects`
pub async fn create_dbt_project(
    State(state): State<AppState>,
    auth: AuthUser,
    body: ValidJson<CreateDbtProjectRequest>,
) -> ApiResult<(StatusCode, Json<DbtProjectDto>)> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    let req = body.0;

    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(validation("name must not be empty"));
    }
    let target_schema = req.target_schema.trim().to_string();
    if target_schema.is_empty() {
        return Err(validation("targetSchema must not be empty"));
    }
    let threads = req.threads.unwrap_or(4);
    let timeout_secs = req.timeout_secs.unwrap_or(600);
    validate_threads_and_timeout(threads, timeout_secs)?;

    let allow_network_packages = req.allow_network_packages.unwrap_or(false);
    if allow_network_packages && auth.user.role != UserRole::Admin {
        return Err(ApiFailure::from(ApiError::new(
            403,
            ErrorCode::Forbidden,
            "only admins may enable allowNetworkPackages",
        )));
    }

    let (local_path, dbt_project_name) = match req.source_mode {
        DbtSourceMode::ManagedBundle => (None, None),
        DbtSourceMode::LocalPath => {
            if auth.user.role != UserRole::Admin {
                return Err(ApiFailure::from(ApiError::new(
                    403,
                    ErrorCode::Forbidden,
                    "only admins may register local_path dbt projects",
                )));
            }
            let raw_path = req
                .local_path
                .as_deref()
                .ok_or_else(|| validation("localPath is required when sourceMode is local_path"))?;
            let validated = validate_local_project_dir_async(
                state.config().dbt_projects_root.clone(),
                raw_path.to_string(),
            )
            .await?;
            (
                Some(validated.canonical_dir.display().to_string()),
                Some(validated.dbt_project_name),
            )
        }
    };

    let _ws_guard = state.lock_workspace_write().await;
    let _conn_ty = validate_target_connector(&state, &req.target_connector_id).await?;

    let now = now_rfc3339();
    let record = DbtProjectRecord {
        id: Uuid::new_v4().to_string(),
        name,
        source_mode: req.source_mode,
        local_path,
        bundle_hash: None,
        dbt_project_name,
        target_connector_id: req.target_connector_id.trim().to_string(),
        target_schema,
        threads,
        timeout_secs,
        allow_network_packages,
        last_manifest_hash: None,
        last_manifest_at: None,
        created_by: auth.user.id.clone(),
        created_at: now.clone(),
        updated_at: now,
    };

    state
        .store()
        .create_dbt_project(&record)
        .await
        .map_err(ApiFailure::from)?;

    crate::routes::auth::insert_audit(
        &state,
        Some(&auth.user.id),
        "dbt_project.create",
        "dbt_project",
        Some(&record.id),
        Some(serde_json::json!({
            "name": record.name,
            "sourceMode": record.source_mode.as_str(),
            "targetConnectorId": record.target_connector_id,
        })),
    )
    .await?;

    let dto = to_project_dto(&state, &record).await?;
    Ok((StatusCode::CREATED, Json(dto)))
}

/// `GET /api/v1/dbt-projects/{id}`
pub async fn get_dbt_project(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<DbtProjectDto>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    let project = state
        .store()
        .get_dbt_project(&id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| {
            ApiFailure::from(ApiError::new(
                404,
                ErrorCode::NotFound,
                "dbt project not found",
            ))
        })?;
    Ok(Json(to_project_dto(&state, &project).await?))
}

/// `PATCH /api/v1/dbt-projects/{id}`
pub async fn update_dbt_project(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    body: ValidJson<UpdateDbtProjectRequest>,
) -> ApiResult<Json<DbtProjectDto>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    let req = body.0;

    let validated_local_update = if let Some(raw_path) = req.local_path {
        let existing = state
            .store()
            .get_dbt_project(&id)
            .await
            .map_err(ApiFailure::from)?
            .ok_or_else(|| {
                ApiFailure::from(ApiError::new(
                    404,
                    ErrorCode::NotFound,
                    "dbt project not found",
                ))
            })?;
        if existing.source_mode != DbtSourceMode::LocalPath {
            return Err(validation(
                "localPath may only be updated on local_path dbt projects",
            ));
        }
        if auth.user.role != UserRole::Admin {
            return Err(ApiFailure::from(ApiError::new(
                403,
                ErrorCode::Forbidden,
                "only admins may modify local_path dbt projects",
            )));
        }
        Some(
            validate_local_project_dir_async(state.config().dbt_projects_root.clone(), raw_path)
                .await?,
        )
    } else {
        None
    };

    let _ws_guard = state.lock_workspace_write().await;
    let mut record = state
        .store()
        .get_dbt_project(&id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| {
            ApiFailure::from(ApiError::new(
                404,
                ErrorCode::NotFound,
                "dbt project not found",
            ))
        })?;

    if let Some(name) = req.name {
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            return Err(validation("name must not be empty"));
        }
        record.name = trimmed;
    }
    if let Some(conn_id) = req.target_connector_id {
        validate_target_connector(&state, &conn_id).await?;
        record.target_connector_id = conn_id.trim().to_string();
    }
    if let Some(schema) = req.target_schema {
        let trimmed = schema.trim().to_string();
        if trimmed.is_empty() {
            return Err(validation("targetSchema must not be empty"));
        }
        record.target_schema = trimmed;
    }
    if let Some(threads) = req.threads {
        record.threads = threads;
    }
    if let Some(timeout_secs) = req.timeout_secs {
        record.timeout_secs = timeout_secs;
    }
    validate_threads_and_timeout(record.threads, record.timeout_secs)?;

    if let Some(allow_net) = req.allow_network_packages {
        if allow_net && auth.user.role != UserRole::Admin {
            return Err(ApiFailure::from(ApiError::new(
                403,
                ErrorCode::Forbidden,
                "only admins may enable allowNetworkPackages",
            )));
        }
        record.allow_network_packages = allow_net;
    }

    if let Some(validated) = validated_local_update {
        record.local_path = Some(validated.canonical_dir.display().to_string());
        record.dbt_project_name = Some(validated.dbt_project_name);
    }

    record.updated_at = now_rfc3339();
    state
        .store()
        .update_dbt_project(&record)
        .await
        .map_err(ApiFailure::from)?;

    crate::routes::auth::insert_audit(
        &state,
        Some(&auth.user.id),
        "dbt_project.update",
        "dbt_project",
        Some(&record.id),
        Some(serde_json::json!({ "targetSchema": record.target_schema })),
    )
    .await?;

    Ok(Json(to_project_dto(&state, &record).await?))
}

/// `DELETE /api/v1/dbt-projects/{id}`
pub async fn delete_dbt_project(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    let deleted = state
        .store()
        .delete_dbt_project(&id)
        .await
        .map_err(ApiFailure::from)?;
    if !deleted {
        return Err(ApiFailure::from(ApiError::new(
            404,
            ErrorCode::NotFound,
            "dbt project not found",
        )));
    }
    let proj_dir = state
        .config()
        .data_dir
        .join("dbt")
        .join("projects")
        .join(&id);
    let _ = tokio::fs::remove_dir_all(&proj_dir).await;

    crate::routes::auth::insert_audit(
        &state,
        Some(&auth.user.id),
        "dbt_project.delete",
        "dbt_project",
        Some(&id),
        None,
    )
    .await?;

    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/dbt-projects/{id}/bundle`
pub async fn upload_dbt_bundle(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    mut multipart: Multipart,
) -> ApiResult<Json<DbtProjectDto>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;

    let project = state
        .store()
        .get_dbt_project(&id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| {
            ApiFailure::from(ApiError::new(
                404,
                ErrorCode::NotFound,
                "dbt project not found",
            ))
        })?;
    if project.source_mode != DbtSourceMode::ManagedBundle {
        return Err(validation(
            "bundle upload is only supported for managed_bundle dbt projects",
        ));
    }
    if state
        .store()
        .has_active_dbt_run(&id)
        .await
        .map_err(ApiFailure::from)?
    {
        return Err(ApiFailure::from(ApiError::new(
            409,
            ErrorCode::DbtAlreadyRunning,
            "a dbt run is already queued or running for this project",
        )));
    }

    let max_bytes = usize::try_from(state.config().max_upload_bytes).unwrap_or(usize::MAX);
    let mut file_bytes: Option<Vec<u8>> = None;
    let mut file_name_hint: Option<String> = None;

    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| validation(format!("invalid multipart payload: {e}")))?
    {
        if field.name() == Some("file") {
            file_name_hint = field.file_name().map(str::to_string);
            file_bytes = Some(read_bounded_field(&mut field, max_bytes, "file").await?);
            break;
        }
    }

    let bytes = file_bytes.ok_or_else(|| validation("multipart field 'file' is required"))?;

    // The body can take long to arrive: re-read and re-check under the lock that
    // PATCH and run enqueue also take, then swap the source tree.
    let _ws_guard = state.lock_workspace_write().await;
    let mut project = state
        .store()
        .get_dbt_project(&id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| {
            ApiFailure::from(ApiError::new(
                404,
                ErrorCode::NotFound,
                "dbt project not found",
            ))
        })?;
    if state
        .store()
        .has_active_dbt_run(&id)
        .await
        .map_err(ApiFailure::from)?
    {
        return Err(ApiFailure::from(ApiError::new(
            409,
            ErrorCode::DbtAlreadyRunning,
            "a dbt run is already queued or running for this project",
        )));
    }
    let dest_dir = state
        .config()
        .data_dir
        .join("dbt")
        .join("projects")
        .join(&id)
        .join("src");

    let info = tokio::task::spawn_blocking(move || {
        extract_dbt_bundle(&bytes, file_name_hint.as_deref(), &dest_dir)
    })
    .await
    .map_err(|e| {
        ApiFailure::from(ApiError::new(
            500,
            ErrorCode::InternalError,
            format!("bundle extraction task failed: {e}"),
        ))
    })?
    .map_err(|e| ApiFailure::from(e.into_api_error()))?;

    project.bundle_hash = Some(info.bundle_hash);
    project.dbt_project_name = Some(info.dbt_project_name);
    project.updated_at = now_rfc3339();
    state
        .store()
        .update_dbt_project(&project)
        .await
        .map_err(ApiFailure::from)?;

    crate::routes::auth::insert_audit(
        &state,
        Some(&auth.user.id),
        "dbt_project.upload_bundle",
        "dbt_project",
        Some(&project.id),
        Some(serde_json::json!({
            "bundleHash": project.bundle_hash,
            "fileCount": info.file_count,
            "strippedProfilesYml": info.stripped_profiles_yml,
        })),
    )
    .await?;

    Ok(Json(to_project_dto(&state, &project).await?))
}

/// `POST /api/v1/dbt-projects/{id}/artifacts` (`FR-7`, `FR-8`, `AC-6`)
pub async fn import_dbt_artifacts(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    mut multipart: Multipart,
) -> ApiResult<Json<DbtRunSummaryDto>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;

    let project = state
        .store()
        .get_dbt_project(&id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| {
            ApiFailure::from(ApiError::new(
                404,
                ErrorCode::NotFound,
                "dbt project not found",
            ))
        })?;

    let mut manifest_bytes: Option<Vec<u8>> = None;
    let mut run_results_bytes: Option<Vec<u8>> = None;

    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| validation(format!("invalid multipart payload: {e}")))?
    {
        match field.name() {
            Some("manifest") => {
                manifest_bytes =
                    Some(read_bounded_field(&mut field, MAX_ARTIFACT_BYTES, "manifest").await?);
            }
            Some("runResults") | Some("run_results") => {
                run_results_bytes =
                    Some(read_bounded_field(&mut field, MAX_ARTIFACT_BYTES, "runResults").await?);
            }
            _ => {}
        }
    }

    let manifest_raw =
        manifest_bytes.ok_or_else(|| validation("multipart field 'manifest' is required"))?;
    let now = now_rfc3339();
    let project_id_for_parse = id.clone();
    let now_for_parse = now.clone();
    let mut parsed_manifest = tokio::task::spawn_blocking(move || {
        parse_manifest_json(&project_id_for_parse, &manifest_raw, &now_for_parse)
    })
    .await
    .map_err(|e| {
        ApiFailure::from(ApiError::new(
            500,
            ErrorCode::InternalError,
            format!("manifest parse task failed: {e}"),
        ))
    })?
    .map_err(|e| ApiFailure::from(e.into_api_error()))?;

    // Decrypt target connector secret solely for redacting any accidental leak in run_results.
    let secret_opt = if let Some(conn) = state
        .store()
        .get_connector(&project.target_connector_id)
        .await
        .map_err(ApiFailure::from)?
    {
        decrypt_secret(state.cipher(), &conn)
            .ok()
            .filter(|s| !s.expose().is_empty())
    } else {
        None
    };
    if let Some(secret) = &secret_opt {
        parsed_manifest.redact(secret.expose());
    }

    let run_results = if let Some(rr_raw) = run_results_bytes {
        tokio::task::spawn_blocking(move || {
            let secrets: Vec<&str> = secret_opt
                .as_ref()
                .map(|s| vec![s.expose()])
                .unwrap_or_default();
            parse_run_results_json("", &rr_raw, &secrets)
        })
        .await
        .map_err(|e| {
            ApiFailure::from(ApiError::new(
                500,
                ErrorCode::InternalError,
                format!("run_results parse task failed: {e}"),
            ))
        })?
        .map_err(|e| ApiFailure::from(e.into_api_error()))?
    } else {
        Vec::new()
    };

    let run = state
        .store()
        .record_artifact_import_snapshot(
            &id,
            &parsed_manifest.manifest_hash,
            &now,
            &auth.user.id,
            &parsed_manifest.nodes,
            &parsed_manifest.columns,
            &run_results,
        )
        .await
        .map_err(ApiFailure::from)?;

    crate::routes::auth::insert_audit(
        &state,
        Some(&auth.user.id),
        "dbt_project.import_artifacts",
        "dbt_project",
        Some(&id),
        Some(serde_json::json!({
            "runId": run.id,
            "schemaVersion": parsed_manifest.schema_version,
            "nodeCount": parsed_manifest.nodes.len(),
        })),
    )
    .await?;

    Ok(Json(DbtRunSummaryDto::from(&run)))
}

fn build_node_dto(
    node: DbtNodeRecord,
    cols: Vec<DbtNodeColumnRecord>,
    last_res: Option<DbtRunNodeResultRecord>,
) -> DbtNodeDto {
    DbtNodeDto {
        unique_id: node.unique_id,
        resource_type: node.resource_type.as_str().to_string(),
        package_name: node.package_name,
        name: node.name,
        database_name: node.database_name,
        schema_name: node.schema_name,
        relation_name: node.relation_name,
        materialization: node.materialization,
        description: node.description,
        tags: node.tags,
        contract_enforced: node.contract_enforced,
        depends_on: node.depends_on,
        compiled_sql: node.compiled_sql,
        raw_sql: node.raw_sql,
        columns: cols
            .into_iter()
            .map(|c| DbtNodeColumnDto {
                name: c.column_name,
                data_type: c.data_type,
                description: c.description,
                not_null: c.not_null,
                unique: c.is_unique,
                accepted_values: c.accepted_values,
            })
            .collect(),
        last_result: last_res.map(|r| DbtNodeLastResultDto {
            status: r.status,
            execution_time_ms: r.execution_time_ms,
            rows_affected: r.rows_affected,
            failures: r.failures,
            message: r.message,
        }),
    }
}

/// `GET /api/v1/dbt-projects/{id}/nodes`
pub async fn list_dbt_nodes(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    if state
        .store()
        .get_dbt_project(&id)
        .await
        .map_err(ApiFailure::from)?
        .is_none()
    {
        return Err(ApiFailure::from(ApiError::new(
            404,
            ErrorCode::NotFound,
            "dbt project not found",
        )));
    }
    let rows = state
        .store()
        .list_dbt_nodes(&id)
        .await
        .map_err(ApiFailure::from)?;
    let nodes: Vec<DbtNodeDto> = rows
        .into_iter()
        .map(|(n, c, r)| build_node_dto(n, c, r))
        .collect();
    Ok(Json(serde_json::json!({ "nodes": nodes })))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TriggerDbtRunRequest {
    pub command: DbtCommand,
    pub select: Option<String>,
    pub exclude: Option<String>,
    pub full_refresh: Option<bool>,
    pub timeout_secs: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TriggerDbtRunQuery {
    pub wait: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListDbtRunsQuery {
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DbtRunNodeResultDto {
    pub unique_id: String,
    pub resource_type: String,
    pub status: String,
    pub execution_time_ms: i64,
    pub rows_affected: Option<i64>,
    pub failures: Option<i64>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DbtRunDetailDto {
    pub id: String,
    pub project_id: String,
    pub run_seq: i64,
    pub command: String,
    pub select_expr: Option<String>,
    pub exclude_expr: Option<String>,
    pub full_refresh: bool,
    pub status: String,
    pub models_succeeded: i64,
    pub models_failed: i64,
    pub tests_passed: i64,
    pub tests_failed: i64,
    pub log_tail: String,
    pub error_summary: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub created_at: String,
    pub node_results: Vec<DbtRunNodeResultDto>,
}

/// `GET /api/v1/dbt/runtime` (`Spec 02 FR-3`, `AC-1`, `FR-16`)
pub async fn get_dbt_runtime(
    State(state): State<AppState>,
    auth: AuthUser,
) -> ApiResult<Json<DbtRuntimeStatus>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    let cfg = state.config().clone();
    let status = tokio::task::spawn_blocking(move || probe_dbt_runtime(&cfg))
        .await
        .map_err(|e| {
            ApiFailure::from(ApiError::new(
                500,
                ErrorCode::InternalError,
                format!("dbt runtime probe task failed: {e}"),
            ))
        })?;
    Ok(Json(status))
}

/// `POST /api/v1/dbt-projects/{id}/runs` (`Spec 02 FR-5`, `AC-1`, `AC-5`)
pub async fn trigger_dbt_run(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Query(query): Query<TriggerDbtRunQuery>,
    body: ValidJson<TriggerDbtRunRequest>,
) -> ApiResult<(StatusCode, Json<DbtRunSummaryDto>)> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    let req = body.0;

    if req.command == DbtCommand::ArtifactImport {
        return Err(validation(
            "command 'artifact_import' is not valid for /runs; use POST /artifacts instead",
        ));
    }
    let select_expr = validate_dbt_selector(req.select.as_deref(), "select")
        .map_err(|e| ApiFailure::from(e.into_api_error()))?;
    let exclude_expr = validate_dbt_selector(req.exclude.as_deref(), "exclude")
        .map_err(|e| ApiFailure::from(e.into_api_error()))?;

    let project = state
        .store()
        .get_dbt_project(&id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| {
            ApiFailure::from(ApiError::new(
                404,
                ErrorCode::NotFound,
                "dbt project not found",
            ))
        })?;

    if project.source_mode == DbtSourceMode::ManagedBundle && project.bundle_hash.is_none() {
        return Err(validation(
            "upload a dbt project bundle before triggering a run",
        ));
    }

    let timeout_secs = req.timeout_secs.unwrap_or(project.timeout_secs);
    if !(1..=3600).contains(&timeout_secs) {
        return Err(validation("timeoutSecs must be between 1 and 3600"));
    }

    let cfg = state.config().clone();
    let cfg_check = cfg.clone();
    let probe = tokio::task::spawn_blocking(move || probe_dbt_runtime(&cfg))
        .await
        .map_err(|e| {
            ApiFailure::from(ApiError::new(
                500,
                ErrorCode::InternalError,
                format!("dbt runtime probe task failed: {e}"),
            ))
        })?;
    if runtime_cannot_be_provisioned(&cfg_check, &probe) {
        let msg = probe
            .last_error
            .unwrap_or_else(|| "dbt Python runtime is unavailable".to_string());
        return Err(ApiFailure::from(ApiError::new(
            503,
            ErrorCode::DbtRuntimeUnavailable,
            msg,
        )));
    }

    let full_refresh = req.full_refresh.unwrap_or(false)
        && matches!(req.command, DbtCommand::Run | DbtCommand::Build);

    // Not while a bundle upload is swapping the source tree.
    let _ws_guard = state.lock_workspace_write().await;
    let run = state
        .store()
        .enqueue_dbt_run(&NewDbtRun {
            id: Uuid::new_v4().to_string(),
            project_id: id.clone(),
            command: req.command,
            select_expr,
            exclude_expr,
            full_refresh,
            timeout_secs,
            triggered_by: auth.user.id.clone(),
            created_at: now_rfc3339(),
        })
        .await
        .map_err(ApiFailure::from)?;

    crate::routes::auth::insert_audit(
        &state,
        Some(&auth.user.id),
        "dbt_run.enqueue",
        "dbt_run",
        Some(&run.id),
        Some(serde_json::json!({
            "projectId": id,
            "command": run.command.as_str(),
            "runSeq": run.run_seq,
        })),
    )
    .await?;

    if query.wait == Some(true) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        while tokio::time::Instant::now() < deadline {
            if let Some((latest, _)) = state
                .store()
                .get_dbt_run(&run.id)
                .await
                .map_err(ApiFailure::from)?
            {
                if matches!(
                    latest.status,
                    DbtRunStatus::Success | DbtRunStatus::Failed | DbtRunStatus::Cancelled
                ) {
                    return Ok((StatusCode::OK, Json(DbtRunSummaryDto::from(&latest))));
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    Ok((StatusCode::ACCEPTED, Json(DbtRunSummaryDto::from(&run))))
}

/// `GET /api/v1/dbt-projects/{id}/runs`
pub async fn list_dbt_runs(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Query(query): Query<ListDbtRunsQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    if state
        .store()
        .get_dbt_project(&id)
        .await
        .map_err(ApiFailure::from)?
        .is_none()
    {
        return Err(ApiFailure::from(ApiError::new(
            404,
            ErrorCode::NotFound,
            "dbt project not found",
        )));
    }
    let limit = query.limit.unwrap_or(20).clamp(1, 200);
    let runs = state
        .store()
        .list_dbt_runs(&id, limit)
        .await
        .map_err(ApiFailure::from)?;
    let dtos: Vec<DbtRunSummaryDto> = runs.iter().map(DbtRunSummaryDto::from).collect();
    Ok(Json(serde_json::json!({ "runs": dtos })))
}

/// `GET /api/v1/dbt-runs/{run_id}`
pub async fn get_dbt_run(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(run_id): Path<String>,
) -> ApiResult<Json<DbtRunDetailDto>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    let (run, node_results) = state
        .store()
        .get_dbt_run(&run_id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| {
            ApiFailure::from(ApiError::new(404, ErrorCode::NotFound, "dbt run not found"))
        })?;
    Ok(Json(DbtRunDetailDto {
        id: run.id,
        project_id: run.project_id,
        run_seq: run.run_seq,
        command: run.command.as_str().to_string(),
        select_expr: run.select_expr,
        exclude_expr: run.exclude_expr,
        full_refresh: run.full_refresh,
        status: run.status.as_str().to_string(),
        models_succeeded: run.models_succeeded,
        models_failed: run.models_failed,
        tests_passed: run.tests_passed,
        tests_failed: run.tests_failed,
        log_tail: run.log_tail,
        error_summary: run.error_summary,
        started_at: run.started_at,
        finished_at: run.finished_at,
        created_at: run.created_at,
        node_results: node_results
            .into_iter()
            .map(|r| DbtRunNodeResultDto {
                unique_id: r.unique_id,
                resource_type: r.resource_type,
                status: r.status,
                execution_time_ms: r.execution_time_ms,
                rows_affected: r.rows_affected,
                failures: r.failures,
                message: r.message,
            })
            .collect(),
    }))
}

/// `POST /api/v1/dbt-runs/{run_id}/cancel` (`Spec 02 FR-9`, `EC-7`)
pub async fn cancel_dbt_run(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(run_id): Path<String>,
) -> ApiResult<Json<DbtRunSummaryDto>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    let updated = state
        .store()
        .request_cancel_dbt_run(&run_id, &now_rfc3339())
        .await
        .map_err(ApiFailure::from)?;

    crate::routes::auth::insert_audit(
        &state,
        Some(&auth.user.id),
        "dbt_run.cancel",
        "dbt_run",
        Some(&updated.id),
        Some(serde_json::json!({
            "projectId": updated.project_id,
            "status": updated.status.as_str(),
        })),
    )
    .await?;

    Ok(Json(DbtRunSummaryDto::from(&updated)))
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    use calma_auth::LoginRateLimiter;
    use calma_core::{AppConfig, SecretCipher};
    use calma_store::{ConnectorRecord, ConnectorRepo, SqliteStore, User, UserRepo};

    use super::*;

    // In-crate because only the crate can hold the workspace lock.
    #[tokio::test]
    async fn run_enqueue_waits_for_the_workspace_write_lock() {
        let dir = tempfile::TempDir::new().unwrap();
        let python = dir.path().join("fake-python");
        std::fs::write(
            &python,
            "#!/bin/sh\necho '{\"python_version\":\"3.12.0\",\"dbt_core_version\":\"1.11.6\",\"adapters\":[\"postgres\"]}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();

        let env = HashMap::from([
            ("CALMA_ENV".to_string(), "development".to_string()),
            (
                "CALMA_DATA_DIR".to_string(),
                dir.path().display().to_string(),
            ),
            ("CALMA_MASTER_KEY".to_string(), "11".repeat(32)),
        ]);
        let mut config = AppConfig::from_env_map(&env).unwrap();
        config.python_bin = Some(python);
        let cipher = SecretCipher::from_key_bytes(config.master_key);
        let store = SqliteStore::connect(&dir.path().join("calma.db"))
            .await
            .unwrap();

        let now = now_rfc3339();
        let user = User {
            id: "u1".into(),
            email: "admin@example.com".into(),
            name: "Admin".into(),
            password_hash: "hash".into(),
            role: UserRole::Admin,
            disabled: false,
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        store.create_user(&user).await.unwrap();
        store
            .create_connector(&ConnectorRecord {
                id: "c1".into(),
                name: "wh".into(),
                connector_type: "postgres".into(),
                host: Some("127.0.0.1".into()),
                port: Some(5432),
                database_name: Some("wh".into()),
                schema_name: None,
                username: Some("u".into()),
                password_ciphertext: None,
                password_nonce: None,
                key_id: None,
                tls: false,
                status: "connected".into(),
                last_error: None,
                last_tested_at: None,
                created_by: "u1".into(),
                created_at: now.clone(),
                updated_at: now.clone(),
            })
            .await
            .unwrap();
        store
            .create_dbt_project(&DbtProjectRecord {
                id: "p1".into(),
                name: "P".into(),
                source_mode: DbtSourceMode::ManagedBundle,
                local_path: None,
                bundle_hash: Some("hash".into()),
                dbt_project_name: Some("p".into()),
                target_connector_id: "c1".into(),
                target_schema: "public".into(),
                threads: 1,
                timeout_secs: 60,
                allow_network_packages: false,
                last_manifest_hash: None,
                last_manifest_at: None,
                created_by: "u1".into(),
                created_at: now.clone(),
                updated_at: now,
            })
            .await
            .unwrap();

        let state = AppState::new(config, store, cipher, LoginRateLimiter::new(5, 900), None);
        let upload_in_progress = state.lock_workspace_write().await;
        let mut trigger = tokio::spawn(trigger_dbt_run(
            State(state.clone()),
            AuthUser {
                user,
                session_id: "s1".into(),
            },
            Path("p1".to_string()),
            Query(TriggerDbtRunQuery { wait: None }),
            ValidJson(serde_json::from_value(serde_json::json!({ "command": "parse" })).unwrap()),
        ));
        assert!(
            tokio::time::timeout(Duration::from_secs(2), &mut trigger)
                .await
                .is_err(),
            "enqueue must wait while the source tree is being swapped"
        );
        drop(upload_in_progress);
        assert!(trigger.await.unwrap().is_ok());
    }
}
