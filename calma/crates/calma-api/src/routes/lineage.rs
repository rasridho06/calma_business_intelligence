//! The table and asset map and its impact analysis (`Spec 02 FR-10`, `FR-14`,
//! `FR-16`, `FR-18`).

use std::collections::{BTreeMap, HashSet};

use axum::extract::{Query, State};
use axum::Json;
use calma_bi::lineage::{
    impact, pinned_closure, DbtLineageNode, Direction, ImpactedNode, LineageAsset, LineageBuilder,
    LineageEdge, LineageGraph, LineageNode, LineageNodeKind, LineageSources, Severity,
};
use calma_bi::AssetPayload;
use calma_core::ApiError;
use calma_store::{
    AssetKind, ConnectorRepo, ContractRepo, DbtRepo, ScheduleRepo, SqliteStore, SyncRepo, UserRole,
    WorkspaceRepo,
};
use serde::{Deserialize, Serialize};

use crate::middleware::{not_found, require_role, validation, AuthUser};
use crate::state::AppState;
use crate::{ApiFailure, ApiResult};

const DEFAULT_DEPTH: usize = 10;
const MAX_DEPTH: usize = 25;

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FocusDirection {
    Upstream,
    Downstream,
    #[default]
    Both,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphQuery {
    focus_node_id: Option<String>,
    #[serde(default)]
    direction: FocusDirection,
    max_depth: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImpactQuery {
    node_id: String,
    column: Option<String>,
    direction: Option<FocusDirection>,
    max_depth: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct GraphResponse {
    nodes: Vec<LineageNode>,
    edges: Vec<LineageEdge>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImpactSummary {
    critical_published_dashboards: usize,
    high_impact_assets: usize,
    info_assets: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImpactResponse {
    origin_node_id: String,
    origin_column: Option<String>,
    direction: &'static str,
    summary: ImpactSummary,
    impacted: Vec<ImpactedNode>,
    truncated: bool,
}

fn depth(value: Option<usize>) -> Result<usize, ApiFailure> {
    match value.unwrap_or(DEFAULT_DEPTH) {
        depth @ 1..=MAX_DEPTH => Ok(depth),
        _ => Err(validation(format!("maxDepth must be 1 to {MAX_DEPTH}"))),
    }
}

fn parse_asset(kind: AssetKind, json: &str) -> Result<AssetPayload, ApiError> {
    let raw = serde_json::from_str(json).map_err(|err| {
        ApiError::new(
            500,
            calma_core::ErrorCode::InternalError,
            format!("corrupt {} definition: {err}", kind.as_str()),
        )
    })?;
    AssetPayload::from_raw(kind, &raw).map_err(ApiError::from)
}

async fn load_sources(store: &SqliteStore) -> Result<LineageSources, ApiError> {
    let connectors = store.list_connectors().await?;
    let mut tables = Vec::new();
    for connector in &connectors {
        tables.extend(store.list_discovered_tables(&connector.id).await?);
    }
    let mut projects = Vec::new();
    for project in store.list_dbt_projects().await? {
        let nodes = store
            .list_dbt_nodes(&project.id)
            .await?
            .into_iter()
            .map(|(node, columns, _)| DbtLineageNode {
                has_contract: columns.iter().any(|c| {
                    c.data_type.is_some()
                        || c.not_null
                        || c.is_unique
                        || c.accepted_values.is_some()
                }),
                node,
            })
            .collect();
        projects.push((project, nodes));
    }
    Ok(LineageSources {
        connectors,
        tables,
        pipelines: store.list_sync_pipelines().await?,
        projects,
        schedules: store.list_schedules().await?,
        checks: store.latest_contract_checks().await?,
    })
}

/// Pipelines, dbt projects, tables, and the assets of `HEAD`.
async fn head_graph(
    store: &SqliteStore,
    builder: &LineageBuilder<'_>,
    processes: &LineageGraph,
) -> Result<LineageGraph, ApiError> {
    let mut assets = Vec::new();
    for row in store.list_head_assets().await? {
        assets.push(LineageAsset {
            payload: parse_asset(row.asset_type, &row.definition_json)?,
            is_published: row.published_commit_id.is_some(),
            updated_at: Some(row.updated_at),
            id: row.id,
        });
    }
    let mut graph = processes.clone();
    warn_unreadable(builder.add_assets(&mut graph, &assets));
    Ok(graph)
}

/// One graph per published commit.
async fn pinned_graphs(
    store: &SqliteStore,
    builder: &LineageBuilder<'_>,
    processes: &LineageGraph,
) -> Result<Vec<(String, LineageGraph)>, ApiError> {
    let mut published: BTreeMap<String, HashSet<String>> = BTreeMap::new();
    for row in store.list_published_dashboard_rows().await? {
        if let Some(commit) = row.published_commit_id {
            published.entry(commit).or_default().insert(row.id);
        }
    }
    let mut graphs = Vec::new();
    for (commit, dashboards) in published {
        let mut tree = Vec::new();
        for (entry, json) in store.get_commit_blobs(&commit).await? {
            tree.push(LineageAsset {
                payload: parse_asset(entry.asset_type, &json)?,
                is_published: dashboards.contains(&entry.asset_id),
                updated_at: None,
                id: entry.asset_id,
            });
        }
        let mut graph = processes.clone();
        warn_unreadable(builder.add_assets(&mut graph, &pinned_closure(tree, &dashboards)));
        graphs.push((commit, graph));
    }
    Ok(graphs)
}

fn warn_unreadable(datasets: Vec<String>) {
    if !datasets.is_empty() {
        tracing::warn!(?datasets, "the tables of these datasets are not on the map");
    }
}

/// `GET /api/v1/lineage/graph`
pub async fn get_graph(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<GraphQuery>,
) -> ApiResult<Json<GraphResponse>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    let depth = depth(query.max_depth)?;
    let store = state.store();
    let sources = load_sources(store).await?;
    let builder = LineageBuilder::new(&sources);
    let mut graph = head_graph(store, &builder, &builder.processes()).await?;
    if let Some(focus) = &query.focus_node_id {
        if !graph.contains(focus) {
            return Err(not_found("lineage node not found"));
        }
        let directions: &[Direction] = match query.direction {
            FocusDirection::Upstream => &[Direction::Upstream],
            FocusDirection::Downstream => &[Direction::Downstream],
            FocusDirection::Both => &[Direction::Upstream, Direction::Downstream],
        };
        graph.focus(focus, directions, depth);
    }
    let (nodes, edges) = graph.into_parts();
    Ok(Json(GraphResponse { nodes, edges }))
}

/// `GET /api/v1/lineage/impact`
pub async fn get_impact(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ImpactQuery>,
) -> ApiResult<Json<ImpactResponse>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    let depth = depth(query.max_depth)?;
    if query.column.is_some() {
        return Err(validation("impact by column is not supported yet"));
    }
    let (direction, label) = match query.direction {
        None | Some(FocusDirection::Downstream) => (Direction::Downstream, "downstream"),
        Some(FocusDirection::Upstream) => (Direction::Upstream, "upstream"),
        Some(FocusDirection::Both) => {
            return Err(validation("direction must be downstream or upstream"))
        }
    };
    let store = state.store();
    let sources = load_sources(store).await?;
    let builder = LineageBuilder::new(&sources);
    let processes = builder.processes();
    let head = head_graph(store, &builder, &processes).await?;
    let pinned = pinned_graphs(store, &builder, &processes).await?;
    if !head.contains(&query.node_id) && !pinned.iter().any(|(_, g)| g.contains(&query.node_id)) {
        return Err(not_found("lineage node not found"));
    }

    let (impacted, truncated) = impact(&head, &pinned, &query.node_id, direction, depth);
    let count = |severity| impacted.iter().filter(|n| n.severity == severity).count();
    Ok(Json(ImpactResponse {
        origin_node_id: query.node_id,
        origin_column: None,
        direction: label,
        summary: ImpactSummary {
            critical_published_dashboards: impacted
                .iter()
                .filter(|n| {
                    n.severity == Severity::Critical && n.kind == LineageNodeKind::Dashboard
                })
                .count(),
            high_impact_assets: count(Severity::High),
            info_assets: count(Severity::Info),
        },
        impacted,
        truncated,
    }))
}
