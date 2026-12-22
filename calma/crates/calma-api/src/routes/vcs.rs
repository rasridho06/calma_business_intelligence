//! Immutable workspace VCS routes: commit history, atomic commits, structural
//! diff, field blame, and full/partial rollback (`FR-14`, `FR-17`, `FR-18`,
//! `AC-12`, `AC-13`, `AC-15`, `EC-3`, `EC-7`).

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use calma_bi::{
    canonicalize_asset, compile_chart_query, compute_field_blame, compute_structural_diff,
    plan_rollback_mutations, validate_asset_sql_at_commit, validate_chart_echarts_options,
    validate_workspace_integrity, AssetDiffEntry, AssetPayload, AssetTarget, BlameField,
};
use calma_connector::{DiscoveredTable, SqlDialect};
use calma_core::{ApiError, ErrorCode};
use calma_store::{
    AssetBlobRecord, AssetKind, ChangeAction, ConnectorRecord, ConnectorRepo, NewWorkspaceCommit,
    PreparedAssetChange, UserRole, WorkspaceCommitRecord, WorkspaceRepo,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::middleware::{conflict, not_found, require_role, validation, AuthUser, ValidJson};
use crate::routes::auth::insert_audit;
use crate::routes::workspace::{parse_asset_payload, MAIN_BRANCH};
use crate::state::{now_rfc3339, AppState};
use crate::{ApiFailure, ApiResult};

/// Default commit history page size.
const DEFAULT_COMMIT_LIMIT: i64 = 50;
/// Maximum commit history page size.
const MAX_COMMIT_LIMIT: i64 = 200;

/// Asset mutation inside `POST /api/v1/commits`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetMutation {
    pub asset_type: AssetKind,
    pub asset_id: String,
    pub action: ChangeAction,
    pub base_blob_hash: Option<String>,
    pub payload: Option<Value>,
}

/// Request body of `POST /api/v1/commits`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateCommitRequest {
    pub parent_commit_id: Option<String>,
    pub message: String,
    pub mutations: Vec<AssetMutation>,
}

/// Request body of `POST /api/v1/commits/{id}/rollback`.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackRequest {
    pub message: Option<String>,
    pub asset_targets: Option<Vec<AssetTarget>>,
}

/// Changed asset summary inside [`CommitDto`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetChangeSummaryDto {
    pub asset_type: AssetKind,
    pub asset_id: String,
    pub action: ChangeAction,
}

/// Public commit representation (`CommitDto` in the spec).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitDto {
    pub id: String,
    pub branch: String,
    pub parent_commit_id: Option<String>,
    pub author_id: String,
    pub author_email: String,
    pub message: String,
    pub content_hash: String,
    pub changed_assets: Vec<AssetChangeSummaryDto>,
    pub created_at: String,
}

impl From<&WorkspaceCommitRecord> for CommitDto {
    fn from(c: &WorkspaceCommitRecord) -> Self {
        Self {
            id: c.id.clone(),
            branch: c.branch.clone(),
            parent_commit_id: c.parent_commit_id.clone(),
            author_id: c.author_id.clone(),
            author_email: c.author_email.clone(),
            message: c.message.clone(),
            content_hash: c.content_hash.clone(),
            changed_assets: c
                .changed_assets
                .iter()
                .map(|s| AssetChangeSummaryDto {
                    asset_type: s.asset_type,
                    asset_id: s.asset_id.clone(),
                    action: s.action,
                })
                .collect(),
            created_at: c.created_at.clone(),
        }
    }
}

/// Query string of `GET /api/v1/commits`.
#[derive(Debug, Default, Deserialize)]
pub struct ListCommitsQuery {
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

/// Query string of `GET /api/v1/commits/diff`.
#[derive(Debug, Deserialize)]
pub struct DiffQuery {
    pub from: String,
    pub to: String,
}

/// Response body of `GET /api/v1/commits/diff`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StructuralDiffResponse {
    pub from_commit_id: String,
    pub to_commit_id: String,
    pub entries: Vec<AssetDiffEntry>,
}

/// Query string of `GET /api/v1/blame`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlameQuery {
    #[serde(rename = "assetType")]
    pub asset_type: String,
    #[serde(rename = "assetId")]
    pub asset_id: String,
}

/// Response body of `GET /api/v1/blame`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlameResponse {
    pub asset_type: AssetKind,
    pub asset_id: String,
    pub fields: Vec<BlameField>,
}

/// Ensure no deleted dashboard is currently published (`FR-15`, `EC-7`).
async fn ensure_no_published_dashboard_deleted(
    state: &AppState,
    changes: &[PreparedAssetChange],
) -> ApiResult<()> {
    let mut blocked = Vec::new();
    for change in changes {
        if change.asset_type != AssetKind::Dashboard || change.action != ChangeAction::Delete {
            continue;
        }
        if let Some(head) = state
            .store()
            .get_head_asset(AssetKind::Dashboard, &change.asset_id)
            .await
            .map_err(ApiFailure::from)?
        {
            if head.published_commit_id.is_some() {
                blocked.push(change.asset_id.clone());
            }
        }
    }
    if !blocked.is_empty() {
        let blocking_dependents: Vec<String> =
            blocked.iter().map(|id| format!("dashboard:{id}")).collect();
        return Err(ApiFailure::from(
            ApiError::new(
                409,
                ErrorCode::Conflict,
                "cannot delete a published dashboard; unpublish it first",
            )
            .with_details(json!({
                "publishedDashboardIds": blocked,
                "blockingDependents": blocking_dependents,
            })),
        ));
    }
    Ok(())
}

/// Validate SQL safety on every created/updated Dataset, every created/updated
/// or dataset-dependent Metric, and every created/updated or dependent Chart's
/// composed SQL against its backing connector dialect and table ACL
/// (`FR-10a.5`, `AC-13`).
async fn validate_mutated_assets_sql(
    state: &AppState,
    changes: &[PreparedAssetChange],
    candidate: &HashMap<(AssetKind, String), AssetPayload>,
    connectors_by_id: &HashMap<String, ConnectorRecord>,
    is_admin: bool,
) -> ApiResult<()> {
    let mut mutated_dataset_ids: HashSet<String> = HashSet::new();
    let mut metric_ids_to_check: HashSet<String> = HashSet::new();
    let mut chart_ids_to_check: HashSet<String> = HashSet::new();

    for change in changes {
        if change.action == ChangeAction::Delete {
            continue;
        }
        match change.asset_type {
            AssetKind::Dataset => {
                mutated_dataset_ids.insert(change.asset_id.clone());
            }
            AssetKind::Metric => {
                metric_ids_to_check.insert(change.asset_id.clone());
            }
            AssetKind::Chart => {
                chart_ids_to_check.insert(change.asset_id.clone());
            }
            AssetKind::Dashboard => {}
        }
    }

    // Any existing metric referencing a mutated dataset must be re-validated.
    for ((kind, asset_id), payload) in candidate {
        if *kind == AssetKind::Metric {
            if let AssetPayload::Metric(m) = payload {
                if mutated_dataset_ids.contains(&m.dataset_id) {
                    metric_ids_to_check.insert(asset_id.clone());
                }
            }
        }
    }

    // Any existing chart referencing a mutated dataset or re-validated metric
    // must be re-compiled and guarded.
    for ((kind, asset_id), payload) in candidate {
        if *kind == AssetKind::Chart {
            if let AssetPayload::Chart(c) = payload {
                let dataset_changed = mutated_dataset_ids.contains(&c.dataset_id);
                let metric_changed = c
                    .metric_ids
                    .iter()
                    .any(|mid| metric_ids_to_check.contains(mid));
                if dataset_changed || metric_changed {
                    chart_ids_to_check.insert(asset_id.clone());
                }
            }
        }
    }

    let mut tables_cache: HashMap<String, Vec<DiscoveredTable>> = HashMap::new();

    async fn load_tables<'a>(
        state: &AppState,
        connector_id: &str,
        cache: &'a mut HashMap<String, Vec<DiscoveredTable>>,
    ) -> ApiResult<&'a [DiscoveredTable]> {
        if !cache.contains_key(connector_id) {
            let loaded = state
                .store()
                .list_discovered_tables(connector_id)
                .await
                .map_err(ApiFailure::from)?;
            cache.insert(connector_id.to_string(), loaded);
        }
        cache.get(connector_id).map(Vec::as_slice).ok_or_else(|| {
            ApiFailure::from(ApiError::new(
                500,
                ErrorCode::InternalError,
                format!("failed caching discovered tables for connector '{connector_id}'"),
            ))
        })
    }

    // 1. Validate mutated Datasets.
    let mut sorted_datasets: Vec<&String> = mutated_dataset_ids.iter().collect();
    sorted_datasets.sort();
    for ds_id in sorted_datasets {
        let Some(payload) = candidate.get(&(AssetKind::Dataset, ds_id.clone())) else {
            continue;
        };
        let AssetPayload::Dataset(ds) = payload else {
            continue;
        };
        let Some(connector) = connectors_by_id.get(ds.connector_id.as_str()) else {
            continue;
        };
        let dialect = SqlDialect::from_connector_type(&connector.connector_type)
            .map_err(|e| ApiFailure::from(e.into_engine_error().into_api_error()))?;
        let known_tables = load_tables(state, ds.connector_id.as_str(), &mut tables_cache).await?;
        validate_asset_sql_at_commit(payload, dialect, known_tables, is_admin)
            .map_err(|e| ApiFailure::from(ApiError::from(e)))?;
    }

    // 2. Validate mutated & affected Metrics.
    let mut sorted_metrics: Vec<&String> = metric_ids_to_check.iter().collect();
    sorted_metrics.sort();
    for m_id in sorted_metrics {
        let Some(payload) = candidate.get(&(AssetKind::Metric, m_id.clone())) else {
            continue;
        };
        let AssetPayload::Metric(m) = payload else {
            continue;
        };
        let Some(AssetPayload::Dataset(ds)) =
            candidate.get(&(AssetKind::Dataset, m.dataset_id.clone()))
        else {
            continue;
        };
        let Some(connector) = connectors_by_id.get(ds.connector_id.as_str()) else {
            continue;
        };
        let dialect = SqlDialect::from_connector_type(&connector.connector_type)
            .map_err(|e| ApiFailure::from(e.into_engine_error().into_api_error()))?;
        let known_tables = load_tables(state, ds.connector_id.as_str(), &mut tables_cache).await?;
        validate_asset_sql_at_commit(payload, dialect, known_tables, is_admin)
            .map_err(|e| ApiFailure::from(ApiError::from(e)))?;
    }

    // 3. Compile and guard mutated & affected Charts (`FR-10a.5`).
    let mut sorted_charts: Vec<&String> = chart_ids_to_check.iter().collect();
    sorted_charts.sort();
    for ch_id in sorted_charts {
        let Some(AssetPayload::Chart(chart)) = candidate.get(&(AssetKind::Chart, ch_id.clone()))
        else {
            continue;
        };
        validate_chart_echarts_options(chart).map_err(|e| ApiFailure::from(ApiError::from(e)))?;
        let Some(AssetPayload::Dataset(ds)) =
            candidate.get(&(AssetKind::Dataset, chart.dataset_id.clone()))
        else {
            continue;
        };
        let Some(connector) = connectors_by_id.get(ds.connector_id.as_str()) else {
            continue;
        };
        let dialect = SqlDialect::from_connector_type(&connector.connector_type)
            .map_err(|e| ApiFailure::from(e.into_engine_error().into_api_error()))?;
        let known_tables = load_tables(state, ds.connector_id.as_str(), &mut tables_cache).await?;

        let mut metric_refs = Vec::with_capacity(chart.metric_ids.len());
        for mid in &chart.metric_ids {
            let Some(AssetPayload::Metric(metric)) =
                candidate.get(&(AssetKind::Metric, mid.clone()))
            else {
                continue;
            };
            metric_refs.push((mid.as_str(), metric));
        }

        compile_chart_query(
            dialect,
            ds,
            &metric_refs,
            chart,
            &[],
            &[],
            known_tables,
            1,
            true,
            is_admin,
        )
        .map_err(|e| ApiFailure::from(ApiError::from(e)))?;
    }

    Ok(())
}

async fn load_commit_asset_map(
    state: &AppState,
    commit_id: Option<&str>,
) -> ApiResult<(
    Vec<(calma_store::TreeEntry, String)>,
    HashMap<(AssetKind, String), AssetPayload>,
)> {
    let Some(cid) = commit_id else {
        return Ok((Vec::new(), HashMap::new()));
    };
    let blobs = state
        .store()
        .get_commit_blobs(cid)
        .await
        .map_err(ApiFailure::from)?;
    let mut map = HashMap::with_capacity(blobs.len());
    for (entry, canonical_json) in &blobs {
        let payload = parse_asset_payload(entry.asset_type, canonical_json)?;
        map.insert((entry.asset_type, entry.asset_id.clone()), payload);
    }
    Ok((blobs, map))
}

async fn load_connector_maps(
    state: &AppState,
) -> ApiResult<(HashSet<String>, HashMap<String, ConnectorRecord>)> {
    let connectors = state
        .store()
        .list_connectors()
        .await
        .map_err(ApiFailure::from)?;
    let ids = connectors.iter().map(|c| c.id.clone()).collect();
    let by_id = connectors.into_iter().map(|c| (c.id.clone(), c)).collect();
    Ok((ids, by_id))
}

/// `GET /api/v1/commits?limit=50&cursor=<id>` (`admin` | `editor`).
pub async fn list_commits(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ListCommitsQuery>,
) -> ApiResult<Json<Vec<CommitDto>>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;

    let limit = query
        .limit
        .unwrap_or(DEFAULT_COMMIT_LIMIT)
        .clamp(1, MAX_COMMIT_LIMIT);
    let cursor = query
        .cursor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let commits = state
        .store()
        .list_workspace_commits(MAIN_BRANCH, limit, cursor)
        .await
        .map_err(ApiFailure::from)?;

    Ok(Json(commits.iter().map(CommitDto::from).collect()))
}

/// `POST /api/v1/commits` (`admin` | `editor`).
pub async fn create_commit(
    State(state): State<AppState>,
    auth: AuthUser,
    body: ValidJson<CreateCommitRequest>,
) -> ApiResult<(StatusCode, Json<CommitDto>)> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;

    let req = body.0;
    let message = req.message.trim().to_string();
    if message.is_empty() {
        return Err(validation("commit message must not be empty"));
    }
    if req.mutations.is_empty() {
        return Err(validation("commit must contain at least one mutation"));
    }

    let ws_guard = state.lock_workspace_write().await;

    let head_id = state
        .store()
        .get_branch_head(MAIN_BRANCH)
        .await
        .map_err(ApiFailure::from)?;
    let (_head_blobs, mut candidate) = load_commit_asset_map(&state, head_id.as_deref()).await?;
    let (connector_ids, connectors_by_id) = load_connector_maps(&state).await?;

    let mut seen_targets: HashSet<(AssetKind, String)> = HashSet::new();
    let mut changes: Vec<PreparedAssetChange> = Vec::with_capacity(req.mutations.len());

    for m in req.mutations {
        let asset_id = m.asset_id.trim().to_string();
        if asset_id.is_empty() {
            return Err(validation("mutation assetId must not be empty"));
        }
        let key = (m.asset_type, asset_id.clone());
        if !seen_targets.insert(key.clone()) {
            return Err(validation(format!(
                "duplicate mutation for '{}:{asset_id}'",
                m.asset_type.as_str()
            )));
        }

        match m.action {
            ChangeAction::Create => {
                if m.base_blob_hash.is_some() {
                    return Err(validation("create mutation must have baseBlobHash = null"));
                }
                let raw = m
                    .payload
                    .ok_or_else(|| validation("create mutation requires payload"))?;
                let (asset, blob) = canonicalize_asset(m.asset_type, &raw)
                    .map_err(|e| ApiFailure::from(ApiError::from(e)))?;
                changes.push(PreparedAssetChange {
                    asset_type: m.asset_type,
                    asset_id,
                    action: ChangeAction::Create,
                    base_blob_hash: None,
                    head_name: Some(asset.head_name().to_string()),
                    connector_id: asset.connector_id().map(str::to_string),
                    after_blob: Some(blob),
                });
                candidate.insert(key, asset);
            }
            ChangeAction::Update => {
                let base_hash = m
                    .base_blob_hash
                    .ok_or_else(|| validation("update mutation requires baseBlobHash"))?;
                let raw = m
                    .payload
                    .ok_or_else(|| validation("update mutation requires payload"))?;
                let (asset, blob) = canonicalize_asset(m.asset_type, &raw)
                    .map_err(|e| ApiFailure::from(ApiError::from(e)))?;
                changes.push(PreparedAssetChange {
                    asset_type: m.asset_type,
                    asset_id,
                    action: ChangeAction::Update,
                    base_blob_hash: Some(base_hash),
                    head_name: Some(asset.head_name().to_string()),
                    connector_id: asset.connector_id().map(str::to_string),
                    after_blob: Some(blob),
                });
                candidate.insert(key, asset);
            }
            ChangeAction::Delete => {
                let base_hash = m
                    .base_blob_hash
                    .ok_or_else(|| validation("delete mutation requires baseBlobHash"))?;
                if m.payload.is_some() {
                    return Err(validation("delete mutation must have payload = null"));
                }
                changes.push(PreparedAssetChange {
                    asset_type: m.asset_type,
                    asset_id,
                    action: ChangeAction::Delete,
                    base_blob_hash: Some(base_hash),
                    head_name: None,
                    connector_id: None,
                    after_blob: None,
                });
                candidate.remove(&key);
            }
        }
    }

    ensure_no_published_dashboard_deleted(&state, &changes).await?;

    // Check candidate-tree references (`EC-7`).
    validate_workspace_integrity(&candidate, &connector_ids)
        .map_err(|e| ApiFailure::from(ApiError::from(e)))?;

    // Guard SQL fragments on every created/updated Dataset & Metric (`FR-10a.5`, `AC-13`).
    let is_admin = auth.user.role == UserRole::Admin;
    validate_mutated_assets_sql(&state, &changes, &candidate, &connectors_by_id, is_admin).await?;

    let commit_id = Uuid::new_v4().to_string();
    let created_at = now_rfc3339();
    let commit = state
        .store()
        .append_workspace_commit(&NewWorkspaceCommit {
            id: commit_id,
            branch: MAIN_BRANCH.to_string(),
            expected_parent_commit_id: req.parent_commit_id,
            author_id: auth.user.id.clone(),
            message,
            created_at,
            changes,
        })
        .await
        .map_err(ApiFailure::from)?;

    drop(ws_guard);

    let dto = CommitDto::from(&commit);
    insert_audit(
        &state,
        Some(&auth.user.id),
        "workspace.commit",
        "workspace_commit",
        Some(&commit.id),
        Some(json!({
            "message": dto.message,
            "parentCommitId": dto.parent_commit_id,
            "changedAssets": dto.changed_assets,
        })),
    )
    .await?;

    Ok((StatusCode::CREATED, Json(dto)))
}

/// `GET /api/v1/commits/diff?from=<id>&to=<id>` (`admin` | `editor`).
pub async fn diff_commits(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<DiffQuery>,
) -> ApiResult<Json<StructuralDiffResponse>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;

    let from = query.from.trim().to_string();
    let to = query.to.trim().to_string();
    if from.is_empty() || to.is_empty() {
        return Err(validation("'from' and 'to' commit IDs are required"));
    }

    if state
        .store()
        .get_workspace_commit(&from)
        .await
        .map_err(ApiFailure::from)?
        .is_none()
    {
        return Err(not_found("source commit not found"));
    }
    if state
        .store()
        .get_workspace_commit(&to)
        .await
        .map_err(ApiFailure::from)?
        .is_none()
    {
        return Err(not_found("target commit not found"));
    }

    let from_blobs = state
        .store()
        .get_commit_blobs(&from)
        .await
        .map_err(ApiFailure::from)?;
    let to_blobs = state
        .store()
        .get_commit_blobs(&to)
        .await
        .map_err(ApiFailure::from)?;

    let entries = compute_structural_diff(&from_blobs, &to_blobs)
        .map_err(|e| ApiFailure::from(ApiError::from(e)))?;

    Ok(Json(StructuralDiffResponse {
        from_commit_id: from,
        to_commit_id: to,
        entries,
    }))
}

/// `GET /api/v1/blame?assetType=<type>&assetId=<id>` (`admin` | `editor`).
pub async fn blame_asset(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<BlameQuery>,
) -> ApiResult<Json<BlameResponse>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;

    let asset_type = AssetKind::from_str(query.asset_type.trim()).map_err(ApiFailure::from)?;
    let asset_id = query.asset_id.trim().to_string();
    if asset_id.is_empty() {
        return Err(validation("assetId must not be empty"));
    }

    let head_asset = state
        .store()
        .get_head_asset(asset_type, &asset_id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| not_found("asset not found"))?;

    let head_commit_id = state
        .store()
        .get_branch_head(MAIN_BRANCH)
        .await
        .map_err(ApiFailure::from)?;

    let history = state
        .store()
        .list_asset_change_history(asset_type, &asset_id, head_commit_id.as_deref())
        .await
        .map_err(ApiFailure::from)?;

    let fields = compute_field_blame(asset_type, &head_asset.definition_json, &history)
        .map_err(|e| ApiFailure::from(ApiError::from(e)))?;

    Ok(Json(BlameResponse {
        asset_type,
        asset_id,
        fields,
    }))
}

/// `POST /api/v1/commits/{id}/rollback` (`admin` | `editor`).
pub async fn rollback_commit(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(target_commit_id): Path<String>,
    body: ValidJson<RollbackRequest>,
) -> ApiResult<(StatusCode, Json<CommitDto>)> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;

    let ws_guard = state.lock_workspace_write().await;

    if state
        .store()
        .get_workspace_commit(&target_commit_id)
        .await
        .map_err(ApiFailure::from)?
        .is_none()
    {
        return Err(not_found("target commit not found"));
    }

    let head_id = state
        .store()
        .get_branch_head(MAIN_BRANCH)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| not_found("no commits exist on branch main"))?;

    let (head_blobs, mut candidate) = load_commit_asset_map(&state, Some(&head_id)).await?;
    let target_blobs = state
        .store()
        .get_commit_blobs(&target_commit_id)
        .await
        .map_err(ApiFailure::from)?;

    let req = body.0;
    let planned = plan_rollback_mutations(&head_blobs, &target_blobs, req.asset_targets.as_deref())
        .map_err(|e| ApiFailure::from(ApiError::from(e)))?;
    if planned.is_empty() {
        return Err(conflict("nothing to roll back: target matches HEAD"));
    }

    let (connector_ids, connectors_by_id) = load_connector_maps(&state).await?;
    let mut changes: Vec<PreparedAssetChange> = Vec::with_capacity(planned.len());

    for item in planned {
        let key = (item.asset_type, item.asset_id.clone());
        match item.action {
            ChangeAction::Create | ChangeAction::Update => {
                let hash = item.target_blob_hash.ok_or_else(|| {
                    ApiFailure::from(ApiError::new(
                        500,
                        ErrorCode::InternalError,
                        "rollback plan missing target blob hash",
                    ))
                })?;
                let canonical_json = item.target_canonical_json.ok_or_else(|| {
                    ApiFailure::from(ApiError::new(
                        500,
                        ErrorCode::InternalError,
                        "rollback plan missing target canonical JSON",
                    ))
                })?;
                let asset = parse_asset_payload(item.asset_type, &canonical_json)?;
                changes.push(PreparedAssetChange {
                    asset_type: item.asset_type,
                    asset_id: item.asset_id,
                    action: item.action,
                    base_blob_hash: item.base_blob_hash,
                    head_name: Some(asset.head_name().to_string()),
                    connector_id: asset.connector_id().map(str::to_string),
                    after_blob: Some(AssetBlobRecord {
                        hash,
                        asset_type: item.asset_type,
                        canonical_json,
                    }),
                });
                candidate.insert(key, asset);
            }
            ChangeAction::Delete => {
                changes.push(PreparedAssetChange {
                    asset_type: item.asset_type,
                    asset_id: item.asset_id,
                    action: ChangeAction::Delete,
                    base_blob_hash: item.base_blob_hash,
                    head_name: None,
                    connector_id: None,
                    after_blob: None,
                });
                candidate.remove(&key);
            }
        }
    }

    ensure_no_published_dashboard_deleted(&state, &changes).await?;

    validate_workspace_integrity(&candidate, &connector_ids)
        .map_err(|e| ApiFailure::from(ApiError::from(e)))?;

    let is_admin = auth.user.role == UserRole::Admin;
    validate_mutated_assets_sql(&state, &changes, &candidate, &connectors_by_id, is_admin).await?;

    let message = req
        .message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("rollback to {target_commit_id}"));

    let commit_id = Uuid::new_v4().to_string();
    let created_at = now_rfc3339();
    let commit = state
        .store()
        .append_workspace_commit(&NewWorkspaceCommit {
            id: commit_id,
            branch: MAIN_BRANCH.to_string(),
            expected_parent_commit_id: Some(head_id),
            author_id: auth.user.id.clone(),
            message,
            created_at,
            changes,
        })
        .await
        .map_err(ApiFailure::from)?;

    drop(ws_guard);

    let dto = CommitDto::from(&commit);
    insert_audit(
        &state,
        Some(&auth.user.id),
        "workspace.rollback",
        "workspace_commit",
        Some(&commit.id),
        Some(json!({
            "rolledBackToCommitId": target_commit_id,
            "assetTargets": req.asset_targets,
            "changedAssets": dto.changed_assets,
        })),
    )
    .await?;

    Ok((StatusCode::CREATED, Json(dto)))
}
