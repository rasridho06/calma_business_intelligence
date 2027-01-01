//! The `/api/v1` routes of the Calma control plane.

pub mod activity;
pub mod alerts;
pub mod auth;
pub mod connectors;
pub mod contracts;
pub mod dashboards;
pub mod dbt;
pub mod health;
pub mod lineage;
pub mod query;
pub mod schedules;
pub mod sync_pipelines;
pub mod users;
pub mod vcs;
pub mod workspace;

use axum::extract::DefaultBodyLimit;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use axum::Router;
use calma_core::{ApiError, ErrorCode};
use calma_store::User;

use crate::middleware::request_logging;
use crate::state::AppState;
use crate::ApiFailure;

/// The public representation of a user (`UserDto` in the spec).
///
/// The password hash is never part of this DTO (`NFR-1`).
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserDto {
    /// Stable identifier of the user.
    pub id: String,
    /// Normalized email address.
    pub email: String,
    /// Display name.
    pub name: String,
    /// `admin`, `editor` or `viewer`.
    pub role: String,
    /// Whether the account is disabled.
    pub disabled: bool,
    /// Creation timestamp (RFC 3339).
    pub created_at: String,
}

impl From<&User> for UserDto {
    fn from(user: &User) -> Self {
        Self {
            id: user.id.clone(),
            email: user.email.clone(),
            name: user.name.clone(),
            role: user.role.as_str().to_string(),
            disabled: user.disabled,
            created_at: user.created_at.clone(),
        }
    }
}

/// Build the Calma API router.
///
/// The router is nested below `/api` so that
///
/// * every `/api/v1/...` route is served by the control plane, and
/// * an unmatched `/api/...` path is answered with the JSON error envelope
///   (`404 NOT_FOUND`, never `index.html` — Review Focus #5),
///
/// while every other path stays untouched so that the CLI can serve the
/// embedded SPA there.
pub fn build_api_router(state: AppState) -> Router {
    // The role guards run before the request body is parsed, so a forbidden
    // caller always receives `403 FORBIDDEN` (`AC-4`).
    let admin_routes = Router::new()
        .route("/v1/users", get(users::list_users).post(users::create_user))
        .route("/v1/users/{id}", patch(users::update_user))
        .route(
            "/v1/alert-destinations",
            get(alerts::list_destinations).post(alerts::create_destination),
        )
        .route(
            "/v1/alert-destinations/{id}",
            patch(alerts::update_destination).delete(alerts::delete_destination),
        )
        .route(
            "/v1/alert-destinations/{id}/test",
            post(alerts::test_destination),
        )
        .route("/v1/alert-deliveries", get(alerts::list_deliveries))
        .route(
            "/v1/connectors/{id}/tables/{table_id}",
            patch(connectors::toggle_table_queryable),
        )
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::guard_admin,
        ));

    let writer_routes = Router::new()
        .route(
            "/v1/connectors",
            get(connectors::list_connectors).post(connectors::create_connector),
        )
        .route(
            "/v1/connectors/upload",
            post(connectors::upload_connector_file).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/v1/connectors/{id}",
            patch(connectors::update_connector).delete(connectors::delete_connector),
        )
        .route("/v1/connectors/{id}/test", post(connectors::test_connector))
        .route("/v1/query/execute", post(query::execute_query))
        .route("/v1/query/history", get(query::list_query_history))
        .route(
            "/v1/saved-queries",
            get(query::list_saved_queries).post(query::create_saved_query),
        )
        .route(
            "/v1/saved-queries/{id}",
            put(query::update_saved_query).delete(query::delete_saved_query),
        )
        .route("/v1/owners", get(activity::list_owners))
        .route("/v1/activity/changes", get(activity::list_changes))
        .route("/v1/activity/runs", get(activity::list_runs))
        .route("/v1/activity/fires", get(activity::list_fires))
        .route(
            "/v1/schedules",
            get(schedules::list_schedules).post(schedules::create_schedule),
        )
        .route("/v1/schedules/preview", post(schedules::preview_schedule))
        .route(
            "/v1/schedules/{id}",
            get(schedules::get_schedule)
                .patch(schedules::update_schedule)
                .delete(schedules::delete_schedule),
        )
        .route("/v1/schedules/{id}/run", post(schedules::run_schedule))
        .route(
            "/v1/sync-pipelines",
            get(sync_pipelines::list_sync_pipelines).post(sync_pipelines::create_sync_pipeline),
        )
        .route(
            "/v1/sync-pipelines/{id}",
            get(sync_pipelines::get_sync_pipeline)
                .patch(sync_pipelines::update_sync_pipeline)
                .delete(sync_pipelines::delete_sync_pipeline),
        )
        .route(
            "/v1/sync-pipelines/{id}/run",
            post(sync_pipelines::run_sync_pipeline),
        )
        .route(
            "/v1/sync-pipelines/{id}/runs",
            get(sync_pipelines::list_sync_runs),
        )
        .route(
            "/v1/datasets/{id}/preview",
            post(workspace::preview_dataset),
        )
        .route("/v1/charts/{id}/data", post(workspace::get_head_chart_data))
        .route(
            "/v1/dashboards/{id}/publish",
            post(dashboards::publish_dashboard).delete(dashboards::unpublish_dashboard),
        )
        .route(
            "/v1/commits",
            get(vcs::list_commits).post(vcs::create_commit),
        )
        .route("/v1/commits/diff", get(vcs::diff_commits))
        .route("/v1/blame", get(vcs::blame_asset))
        .route("/v1/commits/{id}/rollback", post(vcs::rollback_commit))
        .route("/v1/dbt/runtime", get(dbt::get_dbt_runtime))
        .route(
            "/v1/dbt-projects",
            get(dbt::list_dbt_projects).post(dbt::create_dbt_project),
        )
        .route(
            "/v1/dbt-projects/{id}",
            get(dbt::get_dbt_project)
                .patch(dbt::update_dbt_project)
                .delete(dbt::delete_dbt_project),
        )
        .route(
            "/v1/dbt-projects/{id}/bundle",
            post(dbt::upload_dbt_bundle).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/v1/dbt-projects/{id}/artifacts",
            post(dbt::import_dbt_artifacts).layer(DefaultBodyLimit::disable()),
        )
        .route("/v1/dbt-projects/{id}/nodes", get(dbt::list_dbt_nodes))
        .route(
            "/v1/dbt-projects/{id}/runs",
            get(dbt::list_dbt_runs).post(dbt::trigger_dbt_run),
        )
        .route("/v1/dbt-runs/{run_id}", get(dbt::get_dbt_run))
        .route("/v1/dbt-runs/{run_id}/cancel", post(dbt::cancel_dbt_run))
        .route("/v1/contracts/check", post(contracts::run_contract_check))
        .route("/v1/contracts/checks", get(contracts::list_contract_checks))
        .route("/v1/lineage/graph", get(lineage::get_graph))
        .route("/v1/lineage/impact", get(lineage::get_impact))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::guard_writer,
        ));

    let api = Router::new()
        .route("/v1/health", get(health::health))
        .route("/v1/auth/bootstrap", post(auth::bootstrap))
        .route("/v1/auth/login", post(auth::login))
        .route("/v1/auth/logout", post(auth::logout))
        .route("/v1/auth/me", get(auth::me))
        .route("/v1/workspace", get(workspace::get_workspace))
        .route("/v1/dashboards", get(dashboards::list_dashboards))
        .route(
            "/v1/dashboards/{id}/charts/{chart_id}/data",
            post(dashboards::get_published_chart_data),
        )
        .merge(admin_routes)
        .merge(writer_routes)
        .with_state(state)
        // A method mismatch on an existing route answers with the error
        // envelope instead of an empty body (`405 METHOD_NOT_ALLOWED`).
        .method_not_allowed_fallback(method_not_allowed)
        .fallback(api_not_found);

    // The logging middleware is applied to the OUTER router: it therefore
    // covers the fallbacks as well (an unmatched `/api/...` path is logged
    // and carries an `x-request-id` header — `NFR-6`) and it sees the
    // client-visible path (`/api/v1/...`, not the nested `/v1/...`).
    Router::new()
        .nest("/api", api)
        .fallback(outer_fallback)
        .layer(axum::middleware::from_fn(request_logging))
}

/// The JSON `404 NOT_FOUND` answer for an unmatched `/api/...` path.
async fn api_not_found() -> Response {
    ApiFailure::from(ApiError::new(
        404,
        ErrorCode::NotFound,
        "the requested API resource does not exist",
    ))
    .into_response()
}

/// The JSON `405 METHOD_NOT_ALLOWED` answer for a method mismatch.
async fn method_not_allowed() -> Response {
    ApiFailure::from(ApiError::new(
        405,
        ErrorCode::MethodNotAllowed,
        "the HTTP method is not allowed on this resource",
    ))
    .into_response()
}

/// The fallback of the outer router.
///
/// Every path that addresses the API answers with the JSON error envelope
/// (`404 NOT_FOUND`), so that no API path can ever escape the envelope —
/// not even `/api/`, `/api/v2/...` or an encoded variant such as
/// `/api%2Fv1` (Review Focus #5). The prefix is recognized by
/// [`crate::path_guard::is_api_path`], the single definition shared with the
/// SPA fallback of the single binary. Every other path keeps the default
/// `404` answer; a later milestone replaces that branch with the SPA
/// handler.
async fn outer_fallback(uri: Uri) -> Response {
    if crate::path_guard::is_api_path(uri.path()) {
        return api_not_found().await;
    }

    StatusCode::NOT_FOUND.into_response()
}
