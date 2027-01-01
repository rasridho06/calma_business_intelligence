//! BI workspace read route and dataset/chart query execution routes
//! (`FR-10a.5`, `FR-11`, `FR-14`, `FR-15`, `NFR-4`, `AC-4`, `AC-10`).

use std::collections::{HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::Json;
use calma_bi::{
    compile_chart_query, detect_replacing_merge_tree_warnings, AssetPayload, ChartDef,
    DashboardDef, DatasetDef, MetricDef, RuntimeFilterInput,
};
use calma_connector::{decrypt_secret, guard, EngineContext, EngineRegistry, SqlDialect};
use calma_core::config::{MAX_QUERY_BYTES, MAX_QUERY_ROWS, MAX_QUERY_TIMEOUT_MS};
use calma_core::{ApiError, ErrorCode, QueryCaps};
use calma_store::{
    AssetKind, ConnectorRepo, DiscoveredTable, MaterializedAssetRow, SyncRepo, UserRole,
    WorkspaceRepo,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::middleware::{forbidden, not_found, require_role, validation, AuthUser, ValidJson};
use crate::routes::query::{browser_safe_rows, QueryColumnDto, QueryExecuteResponse};
use crate::state::AppState;
use crate::{ApiFailure, ApiResult};

/// The default row cap for dataset authoring previews (`FR-14`).
const DEFAULT_PREVIEW_MAX_ROWS: u64 = 500;

/// The single VCS branch in Spec 01.
pub(crate) const MAIN_BRANCH: &str = "main";

/// Query string of `GET /api/v1/workspace`.
#[derive(Debug, Default, Deserialize)]
pub struct WorkspaceQuery {
    /// Either `"head"` (admin/editor only) or `"published"`.
    pub mode: Option<String>,
}

/// Asset snapshot entry returned by `GET /api/v1/workspace`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceAssetDto {
    pub id: String,
    pub name: String,
    pub definition: Value,
    pub blob_hash: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_commit_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_commit_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Response body of `GET /api/v1/workspace`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceResponse {
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_commit_id: Option<String>,
    pub datasets: Vec<WorkspaceAssetDto>,
    pub metrics: Vec<WorkspaceAssetDto>,
    pub charts: Vec<WorkspaceAssetDto>,
    pub dashboards: Vec<WorkspaceAssetDto>,
}

/// Request body of `POST /api/v1/datasets/{id}/preview`.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatasetPreviewRequest {
    pub timeout_ms: Option<u64>,
    pub max_rows: Option<u64>,
    pub max_bytes: Option<u64>,
}

/// Response body of `POST /api/v1/datasets/{id}/preview`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DatasetPreviewResponse {
    pub columns: Vec<QueryColumnDto>,
    pub rows: Vec<Vec<Value>>,
    pub row_count: usize,
    pub truncated: bool,
    pub elapsed_ms: u64,
    pub warnings: Vec<String>,
}

/// Request body of `POST /api/v1/charts/{id}/data` and
/// `POST /api/v1/dashboards/{id}/charts/{chart_id}/data`.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChartDataRequest {
    #[serde(default)]
    pub filters: Vec<RuntimeFilterInput>,
    pub timeout_ms: Option<u64>,
    pub max_rows: Option<u64>,
    pub max_bytes: Option<u64>,
}

/// Clamp optional client-supplied query caps to both server config and hard `NFR-4` ceilings.
pub(crate) fn clamp_query_caps(
    server: QueryCaps,
    timeout_ms: Option<u64>,
    max_rows: Option<u64>,
    max_bytes: Option<u64>,
    default_max_rows: Option<u64>,
) -> QueryCaps {
    let resolved_timeout = timeout_ms
        .unwrap_or(server.timeout_ms)
        .min(server.timeout_ms)
        .clamp(1, MAX_QUERY_TIMEOUT_MS);
    let resolved_rows = max_rows
        .or(default_max_rows)
        .unwrap_or(server.max_rows)
        .min(server.max_rows)
        .clamp(1, MAX_QUERY_ROWS);
    let resolved_bytes = max_bytes
        .unwrap_or(server.max_bytes)
        .min(server.max_bytes)
        .clamp(1, MAX_QUERY_BYTES);
    QueryCaps::new(resolved_timeout, resolved_rows, resolved_bytes)
}

/// Parse a serialized canonical JSON definition into a `serde_json::Value`.
pub(crate) fn parse_definition_json(raw: &str) -> ApiResult<Value> {
    serde_json::from_str(raw).map_err(|err| {
        ApiFailure::from(ApiError::new(
            500,
            ErrorCode::InternalError,
            format!("stored asset definition is invalid JSON: {err}"),
        ))
    })
}

/// Parse a stored canonical JSON blob into a typed [`AssetPayload`].
pub(crate) fn parse_asset_payload(asset_type: AssetKind, raw: &str) -> ApiResult<AssetPayload> {
    let value = parse_definition_json(raw)?;
    AssetPayload::from_raw(asset_type, &value).map_err(|e| ApiFailure::from(ApiError::from(e)))
}

/// Resolve each unique pinned commit's `created_at` so viewer responses never
/// leak a dashboard's `HEAD` `updated_at` timestamp (`FR-15`, `AC-10`).
pub(crate) async fn resolve_commit_timestamps(
    state: &AppState,
    commit_ids: impl IntoIterator<Item = String>,
) -> ApiResult<HashMap<String, String>> {
    let mut out = HashMap::new();
    for commit_id in commit_ids {
        if out.contains_key(&commit_id) {
            continue;
        }
        let commit = state
            .store()
            .get_workspace_commit(&commit_id)
            .await
            .map_err(ApiFailure::from)?
            .ok_or_else(|| {
                ApiFailure::from(ApiError::new(
                    500,
                    ErrorCode::InternalError,
                    format!("pinned commit '{commit_id}' is missing"),
                ))
            })?;
        out.insert(commit_id, commit.created_at);
    }
    Ok(out)
}

/// `GET /api/v1/workspace` — returns published dashboard snapshots and their
/// pinned charts to `viewer` (and rejects `?mode=head` with `403`), or full
/// `HEAD` workspace assets (including `FR-11` warnings on datasets) to
/// `admin`/`editor`.
pub async fn get_workspace(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<WorkspaceQuery>,
) -> ApiResult<Json<WorkspaceResponse>> {
    let mode = match query.mode.as_deref() {
        None => {
            if auth.user.role == UserRole::Viewer {
                "published"
            } else {
                "head"
            }
        }
        Some("published") => "published",
        Some("head") => {
            if auth.user.role == UserRole::Viewer {
                return Err(forbidden("viewers may only access the published workspace"));
            }
            "head"
        }
        Some(other) => {
            return Err(validation(format!(
                "invalid workspace mode '{other}': expected 'head' or 'published'"
            )));
        }
    };

    if mode == "published" {
        return get_published_workspace(&state).await.map(Json);
    }

    let head_commit_id = state
        .store()
        .get_branch_head(MAIN_BRANCH)
        .await
        .map_err(ApiFailure::from)?;
    let rows = state
        .store()
        .list_head_assets()
        .await
        .map_err(ApiFailure::from)?;
    let pipelines = state
        .store()
        .list_sync_pipelines()
        .await
        .map_err(ApiFailure::from)?;

    let mut datasets = Vec::new();
    let mut metrics = Vec::new();
    let mut charts = Vec::new();
    let mut dashboards = Vec::new();

    for row in rows {
        let dto = head_row_to_dto(row, &pipelines)?;
        match dto.0 {
            AssetKind::Dataset => datasets.push(dto.1),
            AssetKind::Metric => metrics.push(dto.1),
            AssetKind::Chart => charts.push(dto.1),
            AssetKind::Dashboard => dashboards.push(dto.1),
        }
    }

    Ok(Json(WorkspaceResponse {
        mode: "head".to_string(),
        head_commit_id,
        datasets,
        metrics,
        charts,
        dashboards,
    }))
}

fn head_row_to_dto(
    row: MaterializedAssetRow,
    pipelines: &[calma_store::SyncPipeline],
) -> ApiResult<(AssetKind, WorkspaceAssetDto)> {
    let definition = parse_definition_json(&row.definition_json)?;
    let warnings = if row.asset_type == AssetKind::Dataset {
        let ds: DatasetDef = serde_json::from_value(definition.clone()).map_err(|err| {
            ApiFailure::from(ApiError::new(
                500,
                ErrorCode::InternalError,
                format!("stored dataset definition is invalid: {err}"),
            ))
        })?;
        detect_replacing_merge_tree_warnings(&ds, pipelines)
    } else {
        Vec::new()
    };

    Ok((
        row.asset_type,
        WorkspaceAssetDto {
            id: row.id,
            name: row.name,
            definition,
            blob_hash: row.blob_hash,
            updated_at: row.updated_at,
            head_commit_id: Some(row.head_commit_id),
            published_commit_id: row.published_commit_id,
            warnings,
        },
    ))
}

async fn get_published_workspace(state: &AppState) -> ApiResult<WorkspaceResponse> {
    let published_rows = state
        .store()
        .list_published_dashboard_rows()
        .await
        .map_err(ApiFailure::from)?;

    let commit_ids: Vec<String> = published_rows
        .iter()
        .filter_map(|r| r.published_commit_id.clone())
        .collect();
    let commit_times = resolve_commit_timestamps(state, commit_ids).await?;

    let mut dashboards = Vec::with_capacity(published_rows.len());
    let mut charts = Vec::new();
    let mut seen_charts: HashSet<(String, String)> = HashSet::new();
    let mut tree_cache: HashMap<String, Vec<(calma_store::TreeEntry, String)>> = HashMap::new();

    for row in published_rows {
        let Some(pinned_commit_id) = row.published_commit_id.clone() else {
            continue;
        };
        let pinned_created_at = commit_times
            .get(&pinned_commit_id)
            .cloned()
            .ok_or_else(|| {
                ApiFailure::from(ApiError::new(
                    500,
                    ErrorCode::InternalError,
                    format!("missing commit timestamp for '{pinned_commit_id}'"),
                ))
            })?;
        let definition = parse_definition_json(&row.definition_json)?;
        let dash_def: DashboardDef = serde_json::from_value(definition.clone()).map_err(|err| {
            ApiFailure::from(ApiError::new(
                500,
                ErrorCode::InternalError,
                format!("stored published dashboard definition is invalid: {err}"),
            ))
        })?;

        dashboards.push(WorkspaceAssetDto {
            id: row.id,
            name: dash_def.title.clone(),
            definition,
            blob_hash: row.blob_hash,
            updated_at: pinned_created_at.clone(),
            head_commit_id: None,
            published_commit_id: Some(pinned_commit_id.clone()),
            warnings: Vec::new(),
        });

        let tree = match tree_cache.get(&pinned_commit_id) {
            Some(existing) => existing,
            None => {
                let loaded = state
                    .store()
                    .get_commit_blobs(&pinned_commit_id)
                    .await
                    .map_err(ApiFailure::from)?;
                tree_cache.insert(pinned_commit_id.clone(), loaded);
                match tree_cache.get(&pinned_commit_id) {
                    Some(inserted) => inserted,
                    None => continue,
                }
            }
        };

        let attached_ids: HashSet<&str> = dash_def
            .layout
            .iter()
            .map(|item| item.chart_id.as_str())
            .collect();

        for (entry, canonical_json) in tree {
            if entry.asset_type != AssetKind::Chart
                || !attached_ids.contains(entry.asset_id.as_str())
            {
                continue;
            }
            if !seen_charts.insert((entry.asset_id.clone(), entry.blob_hash.clone())) {
                continue;
            }
            let chart_val = parse_definition_json(canonical_json)?;
            let chart_def: ChartDef = serde_json::from_value(chart_val.clone()).map_err(|err| {
                ApiFailure::from(ApiError::new(
                    500,
                    ErrorCode::InternalError,
                    format!("stored published chart definition is invalid: {err}"),
                ))
            })?;
            charts.push(WorkspaceAssetDto {
                id: entry.asset_id.clone(),
                name: chart_def.name,
                definition: chart_val,
                blob_hash: entry.blob_hash.clone(),
                updated_at: pinned_created_at.clone(),
                head_commit_id: None,
                published_commit_id: Some(pinned_commit_id.clone()),
                warnings: Vec::new(),
            });
        }
    }

    Ok(WorkspaceResponse {
        mode: "published".to_string(),
        head_commit_id: None,
        datasets: Vec::new(),
        metrics: Vec::new(),
        charts,
        dashboards,
    })
}

/// Load a connected connector and its discovered tables for query execution.
pub(crate) async fn load_connected_connector(
    state: &AppState,
    connector_id: &str,
) -> ApiResult<(
    calma_store::ConnectorRecord,
    SqlDialect,
    Vec<DiscoveredTable>,
)> {
    let connector = state
        .store()
        .get_connector(connector_id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| not_found("connector not found"))?;

    if connector.status != "connected" {
        return Err(validation(
            "connector must be tested and connected before executing queries",
        ));
    }

    let dialect = SqlDialect::from_connector_type(&connector.connector_type)
        .map_err(|e| ApiFailure::from(e.into_engine_error().into_api_error()))?;
    let known_tables = state
        .store()
        .list_discovered_tables(&connector.id)
        .await
        .map_err(ApiFailure::from)?;

    Ok((connector, dialect, known_tables))
}

/// Compile and execute a chart query using typed bound parameters (`FR-14`, `NFR-4`).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_compiled_chart(
    state: &AppState,
    dataset: &DatasetDef,
    metrics: &[(&str, &MetricDef)],
    chart: &ChartDef,
    dashboard_filters: &[calma_bi::DashboardFilterDef],
    runtime_filters: &[RuntimeFilterInput],
    caps: &QueryCaps,
    is_admin: bool,
) -> ApiResult<QueryExecuteResponse> {
    let (connector, dialect, known_tables) =
        load_connected_connector(state, &dataset.connector_id).await?;

    let compiled = compile_chart_query(
        dialect,
        dataset,
        metrics,
        chart,
        dashboard_filters,
        runtime_filters,
        &known_tables,
        caps.max_rows,
        true,
        is_admin,
    )
    .map_err(|e| ApiFailure::from(ApiError::from(e)))?;

    let secret = decrypt_secret(state.cipher(), &connector)
        .map_err(|e| ApiFailure::from(e.into_api_error()))?;
    let registry = EngineRegistry::with_default_engines();
    let engine = registry
        .engine_for(&connector.connector_type)
        .map_err(|e| ApiFailure::from(e.into_api_error()))?;
    let ctx = EngineContext::new(&connector, secret, state.config().host_allowlist.as_ref())
        .with_tables(&known_tables);

    let outcome = engine
        .execute_parameterized(&ctx, &compiled.sql, &compiled.params, caps)
        .await
        .map_err(|e| ApiFailure::from(e.into_api_error()))?;

    Ok(QueryExecuteResponse {
        columns: outcome
            .columns
            .into_iter()
            .map(|(name, arrow_type)| QueryColumnDto { name, arrow_type })
            .collect(),
        rows: browser_safe_rows(outcome.rows),
        row_count: outcome.row_count,
        truncated: outcome.truncated,
        elapsed_ms: outcome.elapsed_ms,
    })
}

/// `POST /api/v1/datasets/{id}/preview` (`admin` | `editor`).
pub async fn preview_dataset(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    body: ValidJson<DatasetPreviewRequest>,
) -> ApiResult<Json<DatasetPreviewResponse>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;

    let row = state
        .store()
        .get_head_asset(AssetKind::Dataset, &id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| not_found("dataset not found"))?;

    let AssetPayload::Dataset(dataset) =
        parse_asset_payload(AssetKind::Dataset, &row.definition_json)?
    else {
        return Err(ApiFailure::from(ApiError::new(
            500,
            ErrorCode::InternalError,
            "stored asset is not a dataset",
        )));
    };

    let (connector, dialect, known_tables) =
        load_connected_connector(&state, &dataset.connector_id).await?;
    let is_admin = auth.user.role == UserRole::Admin;

    guard(&dataset.sql, dialect, &known_tables, is_admin)
        .map_err(|e| ApiFailure::from(e.into_engine_error().into_api_error()))?;

    let secret = decrypt_secret(state.cipher(), &connector)
        .map_err(|e| ApiFailure::from(e.into_api_error()))?;
    let registry = EngineRegistry::with_default_engines();
    let engine = registry
        .engine_for(&connector.connector_type)
        .map_err(|e| ApiFailure::from(e.into_api_error()))?;

    let req = body.0;
    let caps = clamp_query_caps(
        state.config().query_caps,
        req.timeout_ms,
        req.max_rows,
        req.max_bytes,
        Some(DEFAULT_PREVIEW_MAX_ROWS),
    );
    let ctx = EngineContext::new(&connector, secret, state.config().host_allowlist.as_ref())
        .with_tables(&known_tables);

    let outcome = engine
        .execute(&ctx, &dataset.sql, &caps)
        .await
        .map_err(|e| ApiFailure::from(e.into_api_error()))?;

    let pipelines = state
        .store()
        .list_sync_pipelines()
        .await
        .map_err(ApiFailure::from)?;
    let warnings = detect_replacing_merge_tree_warnings(&dataset, &pipelines);

    Ok(Json(DatasetPreviewResponse {
        columns: outcome
            .columns
            .into_iter()
            .map(|(name, arrow_type)| QueryColumnDto { name, arrow_type })
            .collect(),
        rows: browser_safe_rows(outcome.rows),
        row_count: outcome.row_count,
        truncated: outcome.truncated,
        elapsed_ms: outcome.elapsed_ms,
        warnings,
    }))
}

/// `POST /api/v1/charts/{id}/data` (`admin` | `editor` — `HEAD` authoring preview).
pub async fn get_head_chart_data(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    body: ValidJson<ChartDataRequest>,
) -> ApiResult<Json<QueryExecuteResponse>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;

    let chart_row = state
        .store()
        .get_head_asset(AssetKind::Chart, &id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| not_found("chart not found"))?;
    let AssetPayload::Chart(chart) =
        parse_asset_payload(AssetKind::Chart, &chart_row.definition_json)?
    else {
        return Err(ApiFailure::from(ApiError::new(
            500,
            ErrorCode::InternalError,
            "stored asset is not a chart",
        )));
    };

    let ds_row = state
        .store()
        .get_head_asset(AssetKind::Dataset, &chart.dataset_id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| not_found("dataset referenced by chart not found"))?;
    let AssetPayload::Dataset(dataset) =
        parse_asset_payload(AssetKind::Dataset, &ds_row.definition_json)?
    else {
        return Err(ApiFailure::from(ApiError::new(
            500,
            ErrorCode::InternalError,
            "stored asset is not a dataset",
        )));
    };

    let mut owned_metrics: Vec<(String, MetricDef)> = Vec::with_capacity(chart.metric_ids.len());
    for metric_id in &chart.metric_ids {
        let m_row = state
            .store()
            .get_head_asset(AssetKind::Metric, metric_id)
            .await
            .map_err(ApiFailure::from)?
            .ok_or_else(|| not_found("metric referenced by chart not found"))?;
        let AssetPayload::Metric(metric) =
            parse_asset_payload(AssetKind::Metric, &m_row.definition_json)?
        else {
            return Err(ApiFailure::from(ApiError::new(
                500,
                ErrorCode::InternalError,
                "stored asset is not a metric",
            )));
        };
        owned_metrics.push((metric_id.clone(), metric));
    }
    let metric_refs: Vec<(&str, &MetricDef)> = owned_metrics
        .iter()
        .map(|(mid, m)| (mid.as_str(), m))
        .collect();

    let req = body.0;
    let caps = clamp_query_caps(
        state.config().query_caps,
        req.timeout_ms,
        req.max_rows,
        req.max_bytes,
        None,
    );
    let is_admin = auth.user.role == UserRole::Admin;

    let response = execute_compiled_chart(
        &state,
        &dataset,
        &metric_refs,
        &chart,
        &[],
        &req.filters,
        &caps,
        is_admin,
    )
    .await?;

    Ok(Json(response))
}
