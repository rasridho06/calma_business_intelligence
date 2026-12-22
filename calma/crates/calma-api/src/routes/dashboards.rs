//! Dashboard listing, publish/unpublish, and published chart data routes
//! (`FR-15`, `AC-4`, `AC-10`, `AC-15`, `NFR-4`).

use std::collections::HashMap;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use calma_bi::{AssetPayload, DashboardDef};
use calma_store::{AssetKind, UserRole, WorkspaceRepo};
use serde::Serialize;
use serde_json::{json, Value};

use crate::middleware::{not_found, require_role, AuthUser, ValidJson};
use crate::routes::auth::insert_audit;
use crate::routes::query::QueryExecuteResponse;
use crate::routes::workspace::{
    clamp_query_caps, execute_compiled_chart, parse_asset_payload, parse_definition_json,
    resolve_commit_timestamps, ChartDataRequest, MAIN_BRANCH,
};
use crate::state::{now_rfc3339, AppState};
use crate::{ApiFailure, ApiResult};

/// The public representation of a dashboard.
///
/// For `viewer` callers, `headCommitId` is omitted and `name`, `definition`,
/// `blobHash`, and `updatedAt` are strictly resolved from the pinned
/// `published_commit_id` snapshot (`FR-15`, `AC-10`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardDto {
    pub id: String,
    pub name: String,
    pub published_commit_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_commit_id: Option<String>,
    pub updated_at: String,
    pub blob_hash: String,
    pub definition: Value,
}

/// `GET /api/v1/dashboards` — viewers receive only published dashboards
/// resolved strictly from their pinned commit blobs; admins/editors receive
/// all `HEAD` dashboards.
pub async fn list_dashboards(
    State(state): State<AppState>,
    auth: AuthUser,
) -> ApiResult<Json<Vec<DashboardDto>>> {
    if auth.user.role == UserRole::Viewer {
        let rows = state
            .store()
            .list_published_dashboard_rows()
            .await
            .map_err(ApiFailure::from)?;
        let commit_ids: Vec<String> = rows
            .iter()
            .filter_map(|r| r.published_commit_id.clone())
            .collect();
        let commit_times = resolve_commit_timestamps(&state, commit_ids).await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let Some(pinned_commit_id) = row.published_commit_id.clone() else {
                continue;
            };
            let definition = parse_definition_json(&row.definition_json)?;
            let def: DashboardDef = serde_json::from_value(definition.clone()).map_err(|err| {
                ApiFailure::from(calma_core::ApiError::new(
                    500,
                    calma_core::ErrorCode::InternalError,
                    format!("stored published dashboard definition is invalid: {err}"),
                ))
            })?;
            let pinned_created_at =
                commit_times
                    .get(&pinned_commit_id)
                    .cloned()
                    .ok_or_else(|| {
                        ApiFailure::from(calma_core::ApiError::new(
                            500,
                            calma_core::ErrorCode::InternalError,
                            format!("missing commit timestamp for '{pinned_commit_id}'"),
                        ))
                    })?;

            out.push(DashboardDto {
                id: row.id,
                name: def.title,
                published_commit_id: Some(pinned_commit_id),
                head_commit_id: None,
                updated_at: pinned_created_at,
                blob_hash: row.blob_hash,
                definition,
            });
        }
        return Ok(Json(out));
    }

    let rows = state
        .store()
        .list_head_assets()
        .await
        .map_err(ApiFailure::from)?;
    let mut out = Vec::new();
    for row in rows {
        if row.asset_type != AssetKind::Dashboard {
            continue;
        }
        let definition = parse_definition_json(&row.definition_json)?;
        out.push(DashboardDto {
            id: row.id,
            name: row.name,
            published_commit_id: row.published_commit_id,
            head_commit_id: Some(row.head_commit_id),
            updated_at: row.updated_at,
            blob_hash: row.blob_hash,
            definition,
        });
    }
    Ok(Json(out))
}

/// `POST /api/v1/dashboards/{id}/publish` (`admin` | `editor`).
///
/// Pins the dashboard to the current `main` branch `HEAD` commit (`FR-15`).
pub async fn publish_dashboard(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<DashboardDto>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;

    let ws_guard = state.lock_workspace_write().await;

    let head_commit_id = state
        .store()
        .get_branch_head(MAIN_BRANCH)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| not_found("no commits exist on branch main"))?;

    let row = state
        .store()
        .set_dashboard_published_commit(&id, Some(&head_commit_id), &now_rfc3339())
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| not_found("dashboard not found"))?;

    drop(ws_guard);

    insert_audit(
        &state,
        Some(&auth.user.id),
        "dashboard.publish",
        "dashboard",
        Some(&id),
        Some(json!({ "publishedCommitId": head_commit_id })),
    )
    .await?;

    let definition = parse_definition_json(&row.definition_json)?;
    Ok(Json(DashboardDto {
        id: row.id,
        name: row.name,
        published_commit_id: row.published_commit_id,
        head_commit_id: Some(row.head_commit_id),
        updated_at: row.updated_at,
        blob_hash: row.blob_hash,
        definition,
    }))
}

/// `DELETE /api/v1/dashboards/{id}/publish` (`admin` | `editor`).
///
/// Clears `published_commit_id` back to `NULL` (`FR-15`).
pub async fn unpublish_dashboard(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;

    let ws_guard = state.lock_workspace_write().await;

    let updated = state
        .store()
        .set_dashboard_published_commit(&id, None, &now_rfc3339())
        .await
        .map_err(ApiFailure::from)?;
    if updated.is_none() {
        return Err(not_found("dashboard not found"));
    }

    drop(ws_guard);

    insert_audit(
        &state,
        Some(&auth.user.id),
        "dashboard.unpublish",
        "dashboard",
        Some(&id),
        None,
    )
    .await?;

    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/dashboards/{id}/charts/{chart_id}/data` (`admin` | `editor` | `viewer`).
///
/// Resolves the dashboard AND every chart, metric, and dataset it references
/// strictly from the dashboard's pinned `published_commit_id` tree (`FR-15`,
/// `AC-10`, `AC-15`), rejecting unpublished dashboards and unattached charts
/// with `404 NOT_FOUND` (Review Focus #1).
pub async fn get_published_chart_data(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((dashboard_id, chart_id)): Path<(String, String)>,
    body: ValidJson<ChartDataRequest>,
) -> ApiResult<Json<QueryExecuteResponse>> {
    let dash_row = state
        .store()
        .get_head_asset(AssetKind::Dashboard, &dashboard_id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| not_found("dashboard not found"))?;

    let pinned_commit_id = dash_row
        .published_commit_id
        .ok_or_else(|| not_found("dashboard is not published"))?;

    let tree_blobs = state
        .store()
        .get_commit_blobs(&pinned_commit_id)
        .await
        .map_err(ApiFailure::from)?;

    let mut pinned: HashMap<(AssetKind, String), AssetPayload> =
        HashMap::with_capacity(tree_blobs.len());
    for (entry, canonical_json) in tree_blobs {
        let payload = parse_asset_payload(entry.asset_type, &canonical_json)?;
        pinned.insert((entry.asset_type, entry.asset_id), payload);
    }

    let Some(AssetPayload::Dashboard(dashboard)) =
        pinned.get(&(AssetKind::Dashboard, dashboard_id.clone()))
    else {
        return Err(not_found("dashboard missing from pinned commit tree"));
    };

    // Review Focus #1: reject any chart not attached to this dashboard's pinned layout.
    if !dashboard
        .layout
        .iter()
        .any(|item| item.chart_id == chart_id)
    {
        return Err(not_found(
            "chart is not attached to this published dashboard",
        ));
    }

    let Some(AssetPayload::Chart(chart)) = pinned.get(&(AssetKind::Chart, chart_id.clone())) else {
        return Err(not_found("chart missing from pinned commit tree"));
    };

    let Some(AssetPayload::Dataset(dataset)) =
        pinned.get(&(AssetKind::Dataset, chart.dataset_id.clone()))
    else {
        return Err(not_found("dataset missing from pinned commit tree"));
    };

    let mut metric_refs = Vec::with_capacity(chart.metric_ids.len());
    for metric_id in &chart.metric_ids {
        let Some(AssetPayload::Metric(metric)) =
            pinned.get(&(AssetKind::Metric, metric_id.clone()))
        else {
            return Err(not_found("metric missing from pinned commit tree"));
        };
        metric_refs.push((metric_id.as_str(), metric));
    }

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
        dataset,
        &metric_refs,
        chart,
        &dashboard.filters,
        &req.filters,
        &caps,
        is_admin,
    )
    .await?;

    Ok(Json(response))
}
