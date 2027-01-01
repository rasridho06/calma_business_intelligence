//! Guarded read-only SQL query execution, history, and saved queries
//! (`Spec 01 FR-9`–`FR-10a`, `Spec 04 FR-13`–`FR-19`, `OD-2`–`OD-5`).

use std::time::Instant;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use calma_connector::{decrypt_secret, guard, EngineContext, EngineRegistry, SqlDialect};
use calma_core::config::{MAX_QUERY_BYTES, MAX_QUERY_ROWS, MAX_QUERY_TIMEOUT_MS};
use calma_core::{ApiError, ErrorCode, QueryCaps};
use calma_store::{
    ConnectorRepo, QueryConsoleRepo, QueryHistoryEntry, QueryHistoryFilter, SavedQuery,
    SavedQueryUpdate, SqliteStore, UserRole,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::middleware::{require_role, validation, AuthUser, ValidJson};
use crate::state::{now_rfc3339, AppState};
use crate::{ApiFailure, ApiResult};

const DEFAULT_HISTORY_LIMIT: i64 = 50;
const MAX_HISTORY_LIMIT: i64 = 200;
const MAX_SAVED_NAME_CHARS: usize = 120;
const MAX_SAVED_DESC_CHARS: usize = 2_000;
const MAX_SAVED_SQL_CHARS: usize = 100_000;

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
    /// Integers beyond 2^53 - 1 are strings, see [`browser_safe_rows`].
    pub rows: Vec<Vec<Value>>,
    pub row_count: usize,
    pub truncated: bool,
    pub elapsed_ms: u64,
}

/// DTO for one query history row (`Spec 04 API Contracts`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryHistoryEntryDto {
    pub id: String,
    pub user_id: String,
    pub connector_id: Option<String>,
    pub sql: String,
    pub status: String,
    pub error_code: Option<String>,
    pub elapsed_ms: i64,
    pub row_count: Option<i64>,
    pub truncated: bool,
    pub started_at: String,
}

impl From<QueryHistoryEntry> for QueryHistoryEntryDto {
    fn from(entry: QueryHistoryEntry) -> Self {
        Self {
            id: entry.id,
            user_id: entry.user_id,
            connector_id: entry.connector_id,
            sql: entry.sql,
            status: entry.status,
            error_code: entry.error_code,
            elapsed_ms: entry.elapsed_ms,
            row_count: entry.row_count,
            truncated: entry.truncated,
            started_at: entry.started_at,
        }
    }
}

/// Paginated response of `GET /api/v1/query/history`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryHistoryPageDto {
    pub items: Vec<QueryHistoryEntryDto>,
    pub next_cursor: Option<String>,
}

/// Query params for `GET /api/v1/query/history`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryHistoryParams {
    pub connector_id: Option<String>,
    pub status: Option<String>,
    pub cursor: Option<String>,
    /// Parsed manually so empty (`?limit=`) or invalid values return the JSON error envelope.
    pub limit: Option<String>,
}

/// DTO for one saved query (`Spec 04 API Contracts`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedQueryDto {
    pub id: String,
    pub name: String,
    pub description: String,
    pub connector_id: Option<String>,
    pub sql: String,
    pub owner_id: String,
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
}

impl From<SavedQuery> for SavedQueryDto {
    fn from(q: SavedQuery) -> Self {
        Self {
            id: q.id,
            name: q.name,
            description: q.description,
            connector_id: q.connector_id,
            sql: q.sql,
            owner_id: q.owner_id,
            version: q.version,
            created_at: q.created_at,
            updated_at: q.updated_at,
        }
    }
}

/// Request body of `POST /api/v1/saved-queries`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSavedQueryRequest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub connector_id: Option<String>,
    pub sql: String,
}

/// Request body of `PUT /api/v1/saved-queries/{id}`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSavedQueryRequest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub connector_id: Option<String>,
    pub sql: String,
    pub version: i64,
}

/// `Number.MAX_SAFE_INTEGER` of JavaScript.
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

/// Turn integers that a browser would round into text. JSON numbers become
/// doubles there, so a larger ID would be shown and exported as another one.
pub(crate) fn browser_safe_rows(rows: Vec<Vec<Value>>) -> Vec<Vec<Value>> {
    rows.into_iter()
        .map(|row| row.into_iter().map(browser_safe).collect())
        .collect()
}

fn browser_safe(value: Value) -> Value {
    match value {
        Value::Number(number)
            if number
                .as_u64()
                .or_else(|| number.as_i64().map(i64::unsigned_abs))
                .is_some_and(|magnitude| magnitude > MAX_SAFE_INTEGER) =>
        {
            Value::String(number.to_string())
        }
        Value::Array(items) => items.into_iter().map(browser_safe).collect(),
        Value::Object(fields) => fields
            .into_iter()
            .map(|(name, field)| (name, browser_safe(field)))
            .collect(),
        other => other,
    }
}

fn error_code_str(code: ErrorCode) -> String {
    serde_json::to_value(code)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{code:?}"))
}

fn spawn_record_history(store: SqliteStore, entry: QueryHistoryEntry) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        // NFR-6: never log SQL text.
        tracing::warn!(
            user_id = %entry.user_id,
            status = %entry.status,
            "skipped query history write because no runtime is active"
        );
        return;
    };
    handle.spawn(async move {
        if let Err(err) = store.record_query_history(&entry).await {
            // NFR-6: never log SQL text.
            tracing::warn!(
                error = %err,
                user_id = %entry.user_id,
                status = %entry.status,
                "failed to record query history"
            );
        }
    });
}

/// Records query history when finished or when dropped on client disconnect
/// (`FR-13`, `FR-14`, `EC-8`).
struct HistoryGuard {
    store: SqliteStore,
    entry: Option<QueryHistoryEntry>,
    started: Instant,
}

impl HistoryGuard {
    fn new(store: SqliteStore, user_id: String, connector_id: String, sql: String) -> Self {
        Self {
            store,
            entry: Some(QueryHistoryEntry {
                id: Uuid::new_v4().to_string(),
                user_id,
                connector_id: Some(connector_id),
                sql,
                status: "abandoned".to_string(),
                error_code: None,
                elapsed_ms: 0,
                row_count: None,
                truncated: false,
                started_at: now_rfc3339(),
            }),
            started: Instant::now(),
        }
    }

    fn finish(
        mut self,
        status: &str,
        error_code: Option<String>,
        row_count: Option<i64>,
        truncated: bool,
    ) {
        if let Some(mut entry) = self.entry.take() {
            entry.status = status.to_string();
            entry.error_code = error_code;
            entry.elapsed_ms = self.started.elapsed().as_millis() as i64;
            entry.row_count = row_count;
            entry.truncated = truncated;
            spawn_record_history(self.store.clone(), entry);
        }
    }
}

impl Drop for HistoryGuard {
    fn drop(&mut self) {
        if let Some(mut entry) = self.entry.take() {
            entry.status = "abandoned".to_string();
            entry.elapsed_ms = self.started.elapsed().as_millis() as i64;
            spawn_record_history(self.store.clone(), entry);
        }
    }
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

    // Every call for an existing connector creates one history entry (`FR-13`).
    let history = HistoryGuard::new(
        state.store().clone(),
        auth.user.id.clone(),
        connector.id.clone(),
        req.sql.clone(),
    );

    if connector.status != "connected" {
        history.finish(
            "rejected",
            Some("VALIDATION_ERROR".to_string()),
            None,
            false,
        );
        return Err(validation(
            "connector must be tested and connected before executing queries",
        ));
    }

    let dialect = match SqlDialect::from_connector_type(&connector.connector_type) {
        Ok(d) => d,
        Err(e) => {
            let api_err = e.into_engine_error().into_api_error();
            history.finish("rejected", Some(error_code_str(api_err.code)), None, false);
            return Err(ApiFailure::from(api_err));
        }
    };

    let known_tables = match state.store().list_discovered_tables(&connector.id).await {
        Ok(t) => t,
        Err(api_err) => {
            history.finish("failed", Some(error_code_str(api_err.code)), None, false);
            return Err(ApiFailure::from(api_err));
        }
    };

    let is_admin = auth.user.role == UserRole::Admin;

    // Run the fail-closed SQL AST guard BEFORE decrypting secrets or touching any DB (`FR-10a`).
    if let Err(e) = guard(&req.sql, dialect, &known_tables, is_admin) {
        let api_err = e.into_engine_error().into_api_error();
        history.finish("rejected", Some(error_code_str(api_err.code)), None, false);
        return Err(ApiFailure::from(api_err));
    }

    let secret = match decrypt_secret(state.cipher(), &connector) {
        Ok(s) => s,
        Err(e) => {
            let api_err = e.into_api_error();
            history.finish("failed", Some(error_code_str(api_err.code)), None, false);
            return Err(ApiFailure::from(api_err));
        }
    };

    let registry = EngineRegistry::with_default_engines();
    let engine = match registry.engine_for(&connector.connector_type) {
        Ok(e) => e,
        Err(e) => {
            let api_err = e.into_api_error();
            history.finish("failed", Some(error_code_str(api_err.code)), None, false);
            return Err(ApiFailure::from(api_err));
        }
    };

    let caps = resolve_query_caps(state.config().query_caps, &req);
    let ctx = EngineContext::new(&connector, secret, state.config().host_allowlist.as_ref())
        .with_tables(&known_tables);

    let outcome = match engine.execute(&ctx, &req.sql, &caps).await {
        Ok(outcome) => outcome,
        Err(e) => {
            let api_err = e.into_api_error();
            history.finish("failed", Some(error_code_str(api_err.code)), None, false);
            return Err(ApiFailure::from(api_err));
        }
    };

    history.finish(
        "success",
        None,
        Some(outcome.row_count as i64),
        outcome.truncated,
    );

    Ok(Json(QueryExecuteResponse {
        columns: outcome
            .columns
            .into_iter()
            .map(|(name, arrow_type)| QueryColumnDto { name, arrow_type })
            .collect(),
        rows: browser_safe_rows(outcome.rows),
        row_count: outcome.row_count,
        truncated: outcome.truncated,
        elapsed_ms: outcome.elapsed_ms,
    }))
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn parse_history_filter(
    auth: &AuthUser,
    params: QueryHistoryParams,
) -> ApiResult<QueryHistoryFilter> {
    let limit = match non_empty(params.limit) {
        None => DEFAULT_HISTORY_LIMIT,
        Some(raw) => raw.parse::<i64>().map_err(|_| {
            validation(format!(
                "limit must be an integer between 1 and {MAX_HISTORY_LIMIT}"
            ))
        })?,
    };
    if !(1..=MAX_HISTORY_LIMIT).contains(&limit) {
        return Err(validation(format!(
            "limit must be between 1 and {MAX_HISTORY_LIMIT}"
        )));
    }

    let status = non_empty(params.status);
    if let Some(ref s) = status {
        if !matches!(s.as_str(), "success" | "failed" | "rejected" | "abandoned") {
            return Err(validation(
                "status must be one of: success, failed, rejected, abandoned",
            ));
        }
    }

    let cursor = match non_empty(params.cursor) {
        None => None,
        Some(raw) => match raw.split_once('|') {
            Some((started_at, id)) if !started_at.is_empty() && !id.is_empty() => {
                Some((started_at.to_string(), id.to_string()))
            }
            _ => return Err(validation("invalid cursor")),
        },
    };

    Ok(QueryHistoryFilter {
        user_id: if auth.user.role == UserRole::Admin {
            None
        } else {
            Some(auth.user.id.clone())
        },
        connector_id: non_empty(params.connector_id),
        status,
        cursor,
        limit,
    })
}

/// `GET /api/v1/query/history?connectorId=&status=&cursor=&limit=50`
///
/// Editors see only their own entries; admins see all (`OD-3`, `FR-16`).
pub async fn list_query_history(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(params): Query<QueryHistoryParams>,
) -> ApiResult<Json<QueryHistoryPageDto>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    let filter = parse_history_filter(&auth, params)?;
    let (items, next_cursor) = state
        .store()
        .list_query_history(&filter)
        .await
        .map_err(ApiFailure::from)?;

    Ok(Json(QueryHistoryPageDto {
        items: items.into_iter().map(Into::into).collect(),
        next_cursor,
    }))
}

fn validate_saved_query(
    name: &str,
    description: &str,
    sql: &str,
    connector_id: Option<String>,
) -> ApiResult<(String, String, String, Option<String>)> {
    let name = name.trim();
    let name_len = name.chars().count();
    if !(1..=MAX_SAVED_NAME_CHARS).contains(&name_len) {
        return Err(validation(format!(
            "name must have 1 to {MAX_SAVED_NAME_CHARS} characters"
        )));
    }
    if description.chars().count() > MAX_SAVED_DESC_CHARS {
        return Err(validation(format!(
            "description must have at most {MAX_SAVED_DESC_CHARS} characters"
        )));
    }
    if sql.trim().is_empty() || sql.chars().count() > MAX_SAVED_SQL_CHARS {
        return Err(validation(format!(
            "sql must have 1 to {MAX_SAVED_SQL_CHARS} characters"
        )));
    }
    Ok((
        name.to_string(),
        description.to_string(),
        sql.to_string(),
        non_empty(connector_id),
    ))
}

/// `GET /api/v1/saved-queries` (`admin` or `editor`).
pub async fn list_saved_queries(
    State(state): State<AppState>,
    auth: AuthUser,
) -> ApiResult<Json<Vec<SavedQueryDto>>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    let rows = state
        .store()
        .list_saved_queries()
        .await
        .map_err(ApiFailure::from)?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

/// `POST /api/v1/saved-queries` (`admin` or `editor`).
pub async fn create_saved_query(
    State(state): State<AppState>,
    auth: AuthUser,
    ValidJson(req): ValidJson<CreateSavedQueryRequest>,
) -> ApiResult<(StatusCode, Json<SavedQueryDto>)> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    let (name, description, sql, connector_id) =
        validate_saved_query(&req.name, &req.description, &req.sql, req.connector_id)?;
    let now = now_rfc3339();
    let saved = SavedQuery {
        id: Uuid::new_v4().to_string(),
        name,
        description,
        connector_id,
        sql,
        owner_id: auth.user.id,
        version: 1,
        created_at: now.clone(),
        updated_at: now,
    };
    state
        .store()
        .create_saved_query(&saved)
        .await
        .map_err(ApiFailure::from)?;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

/// `PUT /api/v1/saved-queries/{id}` (`owner` or `admin`, optimistic lock `version`).
pub async fn update_saved_query(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    ValidJson(req): ValidJson<UpdateSavedQueryRequest>,
) -> ApiResult<Json<SavedQueryDto>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    if req.version < 1 {
        return Err(validation("version must be at least 1"));
    }
    let (name, description, sql, connector_id) =
        validate_saved_query(&req.name, &req.description, &req.sql, req.connector_id)?;
    let update = SavedQueryUpdate {
        name,
        description,
        connector_id,
        sql,
        version: req.version,
        updated_at: now_rfc3339(),
    };
    let saved = state
        .store()
        .update_saved_query(
            &id,
            &update,
            &auth.user.id,
            auth.user.role == UserRole::Admin,
        )
        .await
        .map_err(ApiFailure::from)?;
    Ok(Json(saved.into()))
}

/// `DELETE /api/v1/saved-queries/{id}` (`owner` or `admin`).
pub async fn delete_saved_query(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    state
        .store()
        .delete_saved_query(&id, &auth.user.id, auth.user.role == UserRole::Admin)
        .await
        .map_err(ApiFailure::from)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn integers_a_browser_would_round_become_text() {
        let limit = 9_007_199_254_740_991_i64;
        let rows = vec![vec![
            json!(limit),
            json!(limit + 1),
            json!(-limit - 1),
            json!(u64::MAX),
            json!(1.5e300),
            json!({ "id": [limit + 2] }),
        ]];
        assert_eq!(
            browser_safe_rows(rows),
            vec![vec![
                json!(limit),
                json!("9007199254740992"),
                json!("-9007199254740992"),
                json!("18446744073709551615"),
                json!(1.5e300),
                json!({ "id": ["9007199254740993"] }),
            ]]
        );
    }

    #[tokio::test]
    async fn ec_8_dropping_history_guard_records_abandoned() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = SqliteStore::connect(&dir.path().join("calma.db"))
            .await
            .expect("store");
        sqlx::query(
            "INSERT INTO users (id, email, name, password_hash, role, disabled, created_at, updated_at)
             VALUES ('u1', 'u1@calma.local', 'U1', 'hash', 'editor', 0, '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z')",
        )
        .execute(store.pool())
        .await
        .expect("user");
        sqlx::query(
            "INSERT INTO connectors (id, name, type, status, created_by, created_at, updated_at)
             VALUES ('c1', 'C1', 'local_file', 'connected', 'u1', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z')",
        )
        .execute(store.pool())
        .await
        .expect("connector");

        {
            let _guard = HistoryGuard::new(
                store.clone(),
                "u1".to_string(),
                "c1".to_string(),
                "SELECT 'client_left'".to_string(),
            );
            // Dropped without calling `finish` — simulates client disconnect.
        }

        let mut rows = Vec::new();
        for _ in 0..50 {
            let (found, _) = store
                .list_query_history(&QueryHistoryFilter {
                    limit: 10,
                    ..Default::default()
                })
                .await
                .expect("list");
            if !found.is_empty() {
                rows = found;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, "abandoned");
        assert_eq!(rows[0].sql, "SELECT 'client_left'");
        assert!(rows[0].row_count.is_none());
    }

    #[test]
    fn dropping_history_guard_outside_runtime_does_not_panic() {
        let rt = tokio::runtime::Runtime::new().expect("rt");
        let dir = tempfile::tempdir().expect("tempdir");
        let store = rt
            .block_on(SqliteStore::connect(&dir.path().join("calma.db")))
            .expect("store");
        // Drop guard on a plain thread with no active Tokio runtime.
        let _guard = HistoryGuard::new(
            store,
            "u1".to_string(),
            "c1".to_string(),
            "SELECT 'shutdown'".to_string(),
        );
    }
}
