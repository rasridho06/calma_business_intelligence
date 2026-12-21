//! Guarded read-only SQL query execution route (`FR-9`, `FR-10`, `FR-10a`,
//! `NFR-4`, `AC-7`, `AC-13`, `EC-5`).

use axum::extract::State;
use axum::Json;
use calma_connector::{decrypt_secret, guard, EngineContext, EngineRegistry, SqlDialect};
use calma_core::config::{MAX_QUERY_BYTES, MAX_QUERY_ROWS, MAX_QUERY_TIMEOUT_MS};
use calma_core::{ApiError, ErrorCode, QueryCaps};
use calma_store::{ConnectorRepo, UserRole};
use serde::{Deserialize, Serialize};

use crate::middleware::{require_role, validation, AuthUser, ValidJson};
use crate::state::AppState;
use crate::{ApiFailure, ApiResult};

/// Request body of `POST /api/v1/query/execute` (`QueryExecuteRequest` in the spec).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryExecuteRequest {
    /// Target connector ID.
    pub connector_id: String,
    /// Read-only SQL statement.
    pub sql: String,
    /// Optional execution timeout in milliseconds (clamped to server ceiling).
    pub timeout_ms: Option<u64>,
    /// Optional row cap (clamped to server ceiling).
    pub max_rows: Option<u64>,
    /// Optional byte cap (clamped to server ceiling).
    pub max_bytes: Option<u64>,
}

/// One column header in [`QueryExecuteResponse`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryColumnDto {
    pub name: String,
    pub arrow_type: String,
}

/// Response body of `POST /api/v1/query/execute` (`QueryExecuteResponse` in the spec).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryExecuteResponse {
    pub columns: Vec<QueryColumnDto>,
    pub rows: Vec<Vec<serde_json::Value>>,
    pub row_count: usize,
    pub truncated: bool,
    pub elapsed_ms: u64,
}

/// Clamp client-requested query caps against both server config and hard `NFR-4` ceilings.
pub fn resolve_query_caps(server: QueryCaps, req: &QueryExecuteRequest) -> QueryCaps {
    let timeout_ms = req
        .timeout_ms
        .unwrap_or(server.timeout_ms)
        .min(server.timeout_ms)
        .clamp(1, MAX_QUERY_TIMEOUT_MS);
    let max_rows = req
        .max_rows
        .unwrap_or(server.max_rows)
        .min(server.max_rows)
        .clamp(1, MAX_QUERY_ROWS);
    let max_bytes = req
        .max_bytes
        .unwrap_or(server.max_bytes)
        .min(server.max_bytes)
        .clamp(1, MAX_QUERY_BYTES);
    QueryCaps::new(timeout_ms, max_rows, max_bytes)
}

/// `POST /api/v1/query/execute` (`admin` or `editor`; `viewer` receives `403`).
pub async fn execute_query(
    State(state): State<AppState>,
    auth: AuthUser,
    body: ValidJson<QueryExecuteRequest>,
) -> ApiResult<Json<QueryExecuteResponse>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;

    let req = body.0;
    let connector_id = req.connector_id.trim();
    if connector_id.is_empty() {
        return Err(validation("connectorId must not be empty"));
    }
    if req.sql.trim().is_empty() {
        return Err(validation("sql must not be empty"));
    }

    let connector = state
        .store()
        .get_connector(connector_id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| {
            ApiFailure::from(ApiError::new(
                404,
                ErrorCode::NotFound,
                "connector not found",
            ))
        })?;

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

    let is_admin = auth.user.role == UserRole::Admin;

    // Run the fail-closed SQL AST guard BEFORE decrypting secrets or touching any DB (`FR-10a`).
    guard(&req.sql, dialect, &known_tables, is_admin)
        .map_err(|e| ApiFailure::from(e.into_engine_error().into_api_error()))?;

    let secret = decrypt_secret(state.cipher(), &connector)
        .map_err(|e| ApiFailure::from(e.into_api_error()))?;

    let registry = EngineRegistry::with_default_engines();
    let engine = registry
        .engine_for(&connector.connector_type)
        .map_err(|e| ApiFailure::from(e.into_api_error()))?;

    let caps = resolve_query_caps(state.config().query_caps, &req);
    let ctx = EngineContext::new(&connector, secret, state.config().host_allowlist.as_ref())
        .with_tables(&known_tables);

    let outcome = engine
        .execute(&ctx, &req.sql, &caps)
        .await
        .map_err(|e| ApiFailure::from(e.into_api_error()))?;

    Ok(Json(QueryExecuteResponse {
        columns: outcome
            .columns
            .into_iter()
            .map(|(name, arrow_type)| QueryColumnDto { name, arrow_type })
            .collect(),
        rows: outcome.rows,
        row_count: outcome.row_count,
        truncated: outcome.truncated,
        elapsed_ms: outcome.elapsed_ms,
    }))
}
