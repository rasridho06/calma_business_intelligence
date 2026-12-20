//! Connector routes: list and create connectors with encrypted secrets
//! (`FR-3`, `FR-6`, `AC-2`).

use std::net::IpAddr;

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use calma_core::{ApiError, ErrorCode};
use calma_store::{ConnectorRecord, ConnectorRepo, UserRole};
use serde::{Deserialize, Serialize};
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

/// List all connectors (`admin` or `editor`).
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
    Ok(Json(connectors.iter().map(ConnectorDto::from).collect()))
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

/// Whether **every** resolved address of a host is allowed.
///
/// A host that resolves to an allowed *and* a forbidden address is rejected
/// as well (DNS rebinding): the resolved address set must be non-empty and
/// fully covered by the allowlist.
pub fn every_address_allowed(allowlist: &calma_core::HostAllowlist, addresses: &[IpAddr]) -> bool {
    !addresses.is_empty() && addresses.iter().all(|ip| allowlist.allows_ip(*ip))
}

/// Reject a connector whose host is not covered by the allowlist.
///
/// When `CALMA_CONNECTOR_HOST_ALLOWLIST` is configured, the host is resolved
/// and **every** resolved address must be allowed. A host that resolves to a
/// single forbidden address — or to a mix of allowed and forbidden addresses
/// — is rejected with `400 VALIDATION_ERROR`; it is never silently accepted
/// (`FR-6`, `EC-13`).
async fn ensure_host_allowed(
    config: &calma_core::AppConfig,
    host: &str,
    port: Option<u16>,
) -> ApiResult<()> {
    let Some(allowlist) = config.host_allowlist.as_ref() else {
        return Ok(());
    };

    let host = host.trim();
    if host.is_empty() {
        return Err(validation("the connector host must not be empty"));
    }

    // An explicitly listed host name is accepted as it is.
    if allowlist.allows_host(host) {
        return Ok(());
    }

    let port = port.unwrap_or(5432);
    let addresses = tokio::net::lookup_host((host, port)).await.map_err(|_| {
        ApiFailure::from(ApiError::new(
            400,
            ErrorCode::ValidationError,
            "the connector host could not be resolved",
        ))
    })?;

    // Every resolved address must be allowed — a host that resolves to an
    // allowed *and* a forbidden address is rejected as well (DNS rebinding).
    let resolved: Vec<IpAddr> = addresses.map(|address| address.ip()).collect();
    if !every_address_allowed(allowlist, &resolved) {
        return Err(ApiFailure::from(ApiError::new(
            400,
            ErrorCode::ValidationError,
            "the connector host is not allowed by CALMA_CONNECTOR_HOST_ALLOWLIST",
        )));
    }

    Ok(())
}
