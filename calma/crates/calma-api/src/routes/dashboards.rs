//! Dashboard routes (`AC-4`).

use axum::extract::State;
use axum::Json;
use serde::Serialize;

use calma_store::DashboardReadRepo;

use crate::middleware::AuthUser;
use crate::state::AppState;
use crate::{ApiFailure, ApiResult};

/// The public representation of a published dashboard.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardDto {
    /// Stable identifier.
    pub id: String,
    /// Display name.
    pub name: String,
    /// The commit the dashboard was published from.
    pub published_commit_id: Option<String>,
    /// The timestamp of the last change.
    pub updated_at: String,
}

/// List the published dashboards.
///
/// Every authenticated role may read them — including `viewer` — but only
/// dashboards with a non-null `published_commit_id` are returned (`AC-4`).
pub async fn list_dashboards(
    State(state): State<AppState>,
    _auth: AuthUser,
) -> ApiResult<Json<Vec<DashboardDto>>> {
    let dashboards = state
        .store()
        .list_published_dashboards()
        .await
        .map_err(ApiFailure::from)?;

    Ok(Json(
        dashboards
            .iter()
            .map(|dashboard| DashboardDto {
                id: dashboard.id.clone(),
                name: dashboard.name.clone(),
                published_commit_id: dashboard.published_commit_id.clone(),
                updated_at: dashboard.updated_at.clone(),
            })
            .collect(),
    ))
}
