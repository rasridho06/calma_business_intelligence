//! ClickHouse HTTP(S) connector engine (`FR-6`, `FR-7`, `FR-9`, `FR-10a.3`,
//! `EC-5`).
//!
//! Talks to ClickHouse over HTTP(S) using `reqwest` (`rustls-tls`, redirects
//! disabled to prevent SSRF bypasses), passes credentials strictly in the
//! `X-ClickHouse-User` and `X-ClickHouse-Key` headers (never in the URL),
//! discovers real schemas/tables/columns from `system.tables` and
//! `system.columns`, and executes read-only queries with `readonly=2`,
//! `max_execution_time`, `max_result_rows`, `max_result_bytes`, and
//! `FORMAT ArrowStream`.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use arrow::ipc::reader::StreamReader;
use async_trait::async_trait;
use calma_core::QueryCaps;
use calma_store::ConnectorRecord;
use chrono::{Timelike, Utc};
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::redirect::Policy;
use serde::Deserialize;
use uuid::Uuid;

use crate::allowlist::ensure_host_allowed;
use crate::arrow_util::{append_batch_rows, schema_to_columns};
use crate::engine::{
    ConnectorEngine, DiscoveredColumn, DiscoveredTable, EngineContext, QueryOutcome, QueryParam,
};
use crate::error::{EngineError, EngineResult};
use crate::postgres::validate_host;
use crate::redact::sanitize_error_with_secret;

/// Default ClickHouse HTTP port (no TLS).
pub const DEFAULT_CLICKHOUSE_HTTP_PORT: u16 = 8123;

/// Default ClickHouse HTTPS port (TLS enabled).
pub const DEFAULT_CLICKHOUSE_HTTPS_PORT: u16 = 8443;

/// Maximum time to establish a TCP/TLS connection.
const CONNECT_TIMEOUT_SECS: u64 = 10;

/// Timeout for schema discovery requests.
const DISCOVERY_TIMEOUT_SECS: u64 = 15;

/// Cap for error bodies read from ClickHouse.
const MAX_ERROR_BODY_BYTES: usize = 8 * 1024;

/// ClickHouse HTTP(S) data-plane engine.
#[derive(Debug, Default, Clone, Copy)]
pub struct ClickHouseEngine;

impl ClickHouseEngine {
    /// Construct a new ClickHouse engine instance.
    pub fn new() -> Self {
        Self
    }
}

/// Structured HTTP request specification for ClickHouse (unit-tested without a
/// network).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClickHouseRequestSpec {
    /// Base URL without credentials (`http(s)://host:port/`).
    pub url: String,
    /// Query parameters (settings, database, query params — never secrets).
    pub query_params: Vec<(String, String)>,
    /// Username header value (`X-ClickHouse-User`), if configured.
    pub username: Option<String>,
    /// SQL payload sent in the HTTP POST body.
    pub body: String,
    /// Resolved host and port used for the connect-time allowlist check.
    pub host: String,
    pub port: u16,
}

/// Resolve and validate the ClickHouse port.
pub fn resolve_port(connector: &ConnectorRecord) -> EngineResult<u16> {
    match connector.port {
        None => Ok(if connector.tls {
            DEFAULT_CLICKHOUSE_HTTPS_PORT
        } else {
            DEFAULT_CLICKHOUSE_HTTP_PORT
        }),
        Some(value) => u16::try_from(value).ok().filter(|&p| p > 0).ok_or_else(|| {
            EngineError::InvalidConfig(format!("invalid ClickHouse port '{value}'"))
        }),
    }
}

/// Build the base URL (`http(s)://host:port/`) without embedding credentials.
pub fn build_base_url(connector: &ConnectorRecord) -> EngineResult<(String, u16, String)> {
    let host = validate_host(connector.host.as_deref())?;
    let port = resolve_port(connector)?;
    let scheme = if connector.tls { "https" } else { "http" };
    let formatted_host = match host.parse::<IpAddr>() {
        Ok(IpAddr::V6(_)) => format!("[{host}]"),
        _ => host.clone(),
    };
    let url = format!("{scheme}://{formatted_host}:{port}/");
    Ok((host, port, url))
}

/// Encode a text value in ClickHouse's "escaped" format, which the HTTP
/// interface uses to parse `param_*` values. Mirrors clickhouse-go's
/// `namedStringEscaper`: backslash first, then TAB/LF/CR/NUL. `'` is left
/// untouched because it is not special in the escaped format.
fn escape_clickhouse_param_text(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for ch in v.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\0' => out.push_str("\\0"),
            other => out.push(other),
        }
    }
    out
}

/// Format a [`QueryParam`] for ClickHouse HTTP `param_calma_pN` query parameters.
pub fn format_clickhouse_param(param: &QueryParam) -> String {
    match param {
        QueryParam::Text(v) => escape_clickhouse_param_text(v),
        QueryParam::Int64(v) => v.to_string(),
        QueryParam::Float64(v) => v.to_string(),
        QueryParam::Bool(v) => {
            if *v {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        QueryParam::Date(v) => v.format("%Y-%m-%d").to_string(),
        QueryParam::Timestamp(v) => {
            if v.nanosecond() == 0 {
                v.format("%Y-%m-%d %H:%M:%S").to_string()
            } else {
                v.format("%Y-%m-%d %H:%M:%S%.6f").to_string()
            }
        }
        QueryParam::Timestamptz(v) => {
            if v.timestamp_subsec_nanos() == 0 {
                v.format("%Y-%m-%d %H:%M:%S").to_string()
            } else {
                v.format("%Y-%m-%d %H:%M:%S%.6f").to_string()
            }
        }
        QueryParam::Uuid(v) => v.to_string(),
    }
}

/// `result_overflow_mode=break` ends a result at `max_result_bytes` without an
/// error or a sign. ClickHouse counts memory there (32 bytes for a `UInt256`
/// that is 4 bytes of JSON), so at the same number it would cut results that
/// fit. With this margin Calma's own byte cap, which does fail, comes first.
const RESULT_BYTES_MARGIN: u64 = 16;

/// Build the guarded parameterized execution request specification for ClickHouse.
pub fn build_execute_parameterized_request_spec(
    connector: &ConnectorRecord,
    sql: &str,
    params: &[QueryParam],
    caps: &QueryCaps,
) -> EngineResult<ClickHouseRequestSpec> {
    let (host, port, url) = build_base_url(connector)?;
    let database = connector
        .database_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
        .to_string();

    let max_execution_time = caps.timeout_ms.div_ceil(1000).max(1);
    let max_result_rows = caps.max_rows.saturating_add(1);

    let mut query_params = vec![
        ("database".to_string(), database),
        ("readonly".to_string(), "2".to_string()),
        (
            "max_execution_time".to_string(),
            max_execution_time.to_string(),
        ),
        ("max_result_rows".to_string(), max_result_rows.to_string()),
        ("result_overflow_mode".to_string(), "break".to_string()),
        (
            "max_result_bytes".to_string(),
            caps.max_bytes
                .saturating_mul(RESULT_BYTES_MARGIN)
                .to_string(),
        ),
    ];
    for (idx, param) in params.iter().enumerate() {
        query_params.push((
            format!("param_calma_p{idx}"),
            format_clickhouse_param(param),
        ));
    }

    let trimmed = sql.trim().trim_end_matches(';').trim();
    let body = format!("{trimmed}\nFORMAT ArrowStream");

    let username = connector
        .username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    Ok(ClickHouseRequestSpec {
        url,
        query_params,
        username,
        body,
        host,
        port,
    })
}

/// Build the guarded execution request specification for ClickHouse.
pub fn build_execute_request_spec(
    connector: &ConnectorRecord,
    sql: &str,
    caps: &QueryCaps,
) -> EngineResult<ClickHouseRequestSpec> {
    build_execute_parameterized_request_spec(connector, sql, &[], caps)
}

/// Build HTTP headers carrying credentials — never placed in the URL (`NFR-1`).
fn build_auth_headers(username: Option<&str>, secret: &str) -> EngineResult<HeaderMap> {
    let mut headers = HeaderMap::new();
    if let Some(user) = username.filter(|u| !u.is_empty()) {
        let value = HeaderValue::from_str(user).map_err(|_| {
            EngineError::InvalidConfig("invalid characters in ClickHouse username".to_string())
        })?;
        headers.insert("X-ClickHouse-User", value);
    }
    if !secret.is_empty() {
        let value = HeaderValue::from_str(secret).map_err(|_| {
            EngineError::InvalidConfig("invalid characters in ClickHouse password".to_string())
        })?;
        headers.insert("X-ClickHouse-Key", value);
    }
    Ok(headers)
}

/// Build an HTTP client with redirects disabled (SSRF defense) and a bounded
/// connect timeout.
fn build_http_client(connect_timeout: Duration) -> EngineResult<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(Policy::none())
        .connect_timeout(connect_timeout)
        .build()
        .map_err(|e| EngineError::Connection(format!("failed to build HTTP client: {e}")))
}

/// Map a non-2xx ClickHouse HTTP response into a sanitized [`EngineError`].
pub fn map_http_error(status: reqwest::StatusCode, raw_body: &str, secret: &str) -> EngineError {
    let sanitized = sanitize_error_with_secret(raw_body.trim(), secret);
    let upper = sanitized.to_ascii_uppercase();
    if upper.contains("TIMEOUT_EXCEEDED") || upper.contains("MAXIMUM EXECUTION TIME") {
        return EngineError::Timeout;
    }
    if upper.contains("TOO_MANY_BYTES") || upper.contains("MAX_RESULT_BYTES") {
        return EngineError::ByteLimitExceeded;
    }
    if status == reqwest::StatusCode::UNAUTHORIZED
        || upper.contains("AUTHENTICATION_FAILED")
        || (status == reqwest::StatusCode::FORBIDDEN && !upper.contains("READONLY"))
    {
        return EngineError::Authentication(if sanitized.is_empty() {
            format!("ClickHouse rejected credentials (HTTP {})", status.as_u16())
        } else {
            sanitized
        });
    }
    let message = if sanitized.is_empty() {
        format!("ClickHouse returned HTTP {}", status.as_u16())
    } else {
        sanitized
    };
    // A proxy without a server behind it, or an overloaded server: the same
    // request can succeed later (`Spec 03 FR-11`).
    if matches!(status.as_u16(), 502..=504) || upper.contains("TOO_MANY_SIMULTANEOUS_QUERIES") {
        return EngineError::Connection(message);
    }
    EngineError::Upstream(message)
}

/// Decode an `ArrowStream` buffer into a [`QueryOutcome`] enforcing `caps`.
pub fn decode_arrow_stream(
    bytes: &[u8],
    caps: &QueryCaps,
    elapsed_ms: u64,
) -> EngineResult<QueryOutcome> {
    if bytes.is_empty() {
        return Ok(QueryOutcome {
            columns: Vec::new(),
            rows: Vec::new(),
            row_count: 0,
            truncated: false,
            elapsed_ms,
        });
    }

    let reader = StreamReader::try_new(Cursor::new(bytes), None).map_err(|e| {
        EngineError::Upstream(format!("failed to decode ClickHouse ArrowStream: {e}"))
    })?;

    let columns = schema_to_columns(reader.schema().as_ref());
    let mut rows = Vec::new();
    let mut total_bytes: u64 = 0;
    let mut truncated = false;

    for batch_result in reader {
        let batch = batch_result.map_err(|e| {
            EngineError::Upstream(format!("failed to read ClickHouse Arrow batch: {e}"))
        })?;
        append_batch_rows(&batch, caps, &mut rows, &mut total_bytes, &mut truncated)?;
        if truncated {
            break;
        }
    }

    let row_count = rows.len();
    Ok(QueryOutcome {
        columns,
        rows,
        row_count,
        truncated,
        elapsed_ms,
    })
}

/// Stream a ClickHouse HTTP response body while enforcing `max_bytes`
/// incrementally (`NFR-4`, `EC-5`).
async fn read_response_capped(
    mut response: reqwest::Response,
    max_bytes: u64,
    secret: &str,
) -> EngineResult<Vec<u8>> {
    let mut buf = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| EngineError::Connection(sanitize_error_with_secret(&e.to_string(), secret)))?
    {
        if (buf.len() as u64).saturating_add(chunk.len() as u64) > max_bytes {
            return Err(EngineError::ByteLimitExceeded);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Read up to [`MAX_ERROR_BODY_BYTES`] from an error response so huge error
/// payloads cannot exhaust memory.
async fn read_error_body(mut response: reqwest::Response) -> String {
    let mut buf = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        let remaining = MAX_ERROR_BODY_BYTES.saturating_sub(buf.len());
        if remaining == 0 {
            break;
        }
        let take = chunk.len().min(remaining);
        buf.extend_from_slice(&chunk[..take]);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

#[derive(Debug, Deserialize)]
struct ChSystemTable {
    database: String,
    name: String,
    engine: String,
    #[serde(default)]
    total_rows: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct ChSystemColumn {
    database: String,
    table: String,
    name: String,
    #[serde(rename = "type")]
    data_type: String,
    #[serde(default)]
    is_in_primary_key: u8,
}

fn parse_optional_i64(val: Option<&serde_json::Value>) -> Option<i64> {
    match val {
        Some(serde_json::Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_u64().and_then(|u| i64::try_from(u).ok())),
        Some(serde_json::Value::String(s)) => s.parse::<i64>().ok(),
        _ => None,
    }
}

fn parse_json_each_row<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> EngineResult<Vec<T>> {
    let text = String::from_utf8_lossy(bytes);
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let item = serde_json::from_str::<T>(trimmed).map_err(|e| {
            EngineError::Upstream(format!("failed to parse ClickHouse metadata row: {e}"))
        })?;
        out.push(item);
    }
    Ok(out)
}

#[async_trait]
impl ConnectorEngine for ClickHouseEngine {
    fn connector_type(&self) -> &'static str {
        "clickhouse"
    }

    async fn discover(&self, ctx: &EngineContext<'_>) -> EngineResult<Vec<DiscoveredTable>> {
        let secret = ctx.secret.expose();
        let (host, port, url) = build_base_url(ctx.connector)?;
        ensure_host_allowed(ctx.allowlist, &host, Some(port)).await?;

        let username = ctx
            .connector
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let headers = build_auth_headers(username, secret)?;
        let client = build_http_client(Duration::from_secs(CONNECT_TIMEOUT_SECS))?;

        let target_db = ctx
            .connector
            .database_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let (tables_sql, columns_sql, extra_params) = match target_db {
            Some(db) => (
                "SELECT database, name, engine, total_rows \
                 FROM system.tables \
                 WHERE database = {db:String} \
                   AND NOT is_temporary \
                 ORDER BY database, name \
                 FORMAT JSONEachRow",
                "SELECT database, table, name, type, is_in_primary_key \
                 FROM system.columns \
                 WHERE database = {db:String} \
                 ORDER BY database, table, position \
                 FORMAT JSONEachRow",
                vec![("param_db".to_string(), db)],
            ),
            None => (
                "SELECT database, name, engine, total_rows \
                 FROM system.tables \
                 WHERE database NOT IN ('system', 'INFORMATION_SCHEMA', 'information_schema') \
                   AND NOT is_temporary \
                 ORDER BY database, name \
                 FORMAT JSONEachRow",
                "SELECT database, table, name, type, is_in_primary_key \
                 FROM system.columns \
                 WHERE database NOT IN ('system', 'INFORMATION_SCHEMA', 'information_schema') \
                 ORDER BY database, table, position \
                 FORMAT JSONEachRow",
                Vec::new(),
            ),
        };

        let mut base_params = vec![
            ("readonly".to_string(), "2".to_string()),
            (
                "max_execution_time".to_string(),
                DISCOVERY_TIMEOUT_SECS.to_string(),
            ),
        ];
        base_params.extend(extra_params);

        let discovery_future = async {
            let tables_resp = client
                .post(&url)
                .query(&base_params)
                .headers(headers.clone())
                .body(tables_sql)
                .send()
                .await
                .map_err(|e| {
                    EngineError::Connection(sanitize_error_with_secret(&e.to_string(), secret))
                })?;

            if !tables_resp.status().is_success() {
                let status = tables_resp.status();
                let body = read_error_body(tables_resp).await;
                return Err(map_http_error(status, &body, secret));
            }
            let tables_bytes = read_response_capped(tables_resp, 10 * 1024 * 1024, secret).await?;
            let ch_tables: Vec<ChSystemTable> = parse_json_each_row(&tables_bytes)?;

            let cols_resp = client
                .post(&url)
                .query(&base_params)
                .headers(headers)
                .body(columns_sql)
                .send()
                .await
                .map_err(|e| {
                    EngineError::Connection(sanitize_error_with_secret(&e.to_string(), secret))
                })?;

            if !cols_resp.status().is_success() {
                let status = cols_resp.status();
                let body = read_error_body(cols_resp).await;
                return Err(map_http_error(status, &body, secret));
            }
            let cols_bytes = read_response_capped(cols_resp, 20 * 1024 * 1024, secret).await?;
            let ch_cols: Vec<ChSystemColumn> = parse_json_each_row(&cols_bytes)?;

            let mut columns_by_table: BTreeMap<(String, String), Vec<DiscoveredColumn>> =
                BTreeMap::new();
            for col in ch_cols {
                let nullable = col.data_type.starts_with("Nullable(");
                columns_by_table
                    .entry((col.database, col.table))
                    .or_default()
                    .push(DiscoveredColumn {
                        name: col.name,
                        data_type: col.data_type,
                        nullable,
                        is_primary_key: col.is_in_primary_key != 0,
                    });
            }

            let now = Utc::now().to_rfc3339();
            let mut tables = Vec::with_capacity(ch_tables.len());
            for tbl in ch_tables {
                let table_type = match tbl.engine.as_str() {
                    "View" => "view",
                    "MaterializedView" => "materialized_view",
                    _ => "table",
                }
                .to_string();
                let columns = columns_by_table
                    .remove(&(tbl.database.clone(), tbl.name.clone()))
                    .unwrap_or_default();

                tables.push(DiscoveredTable {
                    id: Uuid::new_v4().to_string(),
                    connector_id: ctx.connector.id.clone(),
                    schema_name: tbl.database,
                    name: tbl.name,
                    table_type,
                    file_path: None,
                    is_queryable: true,
                    row_count: parse_optional_i64(tbl.total_rows.as_ref()),
                    columns,
                    updated_at: now.clone(),
                });
            }

            Ok(tables)
        };

        match tokio::time::timeout(
            Duration::from_secs(DISCOVERY_TIMEOUT_SECS),
            discovery_future,
        )
        .await
        {
            Ok(res) => res,
            Err(_) => Err(EngineError::Timeout),
        }
    }

    async fn execute_parameterized(
        &self,
        ctx: &EngineContext<'_>,
        sql: &str,
        params: &[QueryParam],
        caps: &QueryCaps,
    ) -> EngineResult<QueryOutcome> {
        let secret = ctx.secret.expose();
        let started = Instant::now();
        let spec = build_execute_parameterized_request_spec(ctx.connector, sql, params, caps)?;

        // Enforce allowlist immediately before opening the socket (`FR-6`, `EC-13`).
        ensure_host_allowed(ctx.allowlist, &spec.host, Some(spec.port)).await?;

        let headers = build_auth_headers(spec.username.as_deref(), secret)?;
        let connect_timeout = Duration::from_millis(caps.timeout_ms.clamp(500, 10_000));
        let client = build_http_client(connect_timeout)?;

        let timeout = Duration::from_millis(caps.timeout_ms.max(1));
        let exec_future = async {
            let response = client
                .post(&spec.url)
                .query(&spec.query_params)
                .headers(headers)
                .body(spec.body)
                .send()
                .await
                .map_err(|e| {
                    if e.is_timeout() {
                        EngineError::Timeout
                    } else {
                        EngineError::Connection(sanitize_error_with_secret(&e.to_string(), secret))
                    }
                })?;

            if !response.status().is_success() {
                let status = response.status();
                let body = read_error_body(response).await;
                return Err(map_http_error(status, &body, secret));
            }

            let raw_bytes = read_response_capped(response, caps.max_bytes, secret).await?;
            decode_arrow_stream(&raw_bytes, caps, started.elapsed().as_millis() as u64)
        };

        match tokio::time::timeout(timeout, exec_future).await {
            Ok(res) => res,
            Err(_) => Err(EngineError::Timeout),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use arrow::array::{Int64Array, StringArray};
    use arrow::datatypes::{DataType, Field, Schema};
    use arrow::ipc::writer::StreamWriter;
    use arrow::record_batch::RecordBatch;
    use serde_json::Value;

    use super::*;

    fn sample_connector(tls: bool) -> ConnectorRecord {
        ConnectorRecord {
            id: "conn-ch-1".to_string(),
            name: "Analytics CH".to_string(),
            connector_type: "clickhouse".to_string(),
            host: Some("ch.internal".to_string()),
            port: None,
            database_name: Some("analytics".to_string()),
            schema_name: None,
            username: Some("calma_ro".to_string()),
            password_ciphertext: None,
            password_nonce: None,
            key_id: None,
            tls,
            status: "disconnected".to_string(),
            last_error: None,
            last_tested_at: None,
            created_by: "user-1".to_string(),
            created_at: "2026-12-21T00:00:00Z".to_string(),
            updated_at: "2026-12-21T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn request_spec_puts_no_secret_in_url_and_sets_readonly_caps() {
        let connector = sample_connector(false);
        let caps = QueryCaps::new(15_000, 100, 1_048_576);
        let spec = build_execute_request_spec(&connector, "SELECT count(*) FROM events;", &caps)
            .expect("spec");

        assert_eq!(spec.url, "http://ch.internal:8123/");
        assert!(!spec.url.contains("calma_ro"));
        assert!(!spec.url.contains("password"));
        assert_eq!(spec.username.as_deref(), Some("calma_ro"));
        assert!(spec.body.ends_with("\nFORMAT ArrowStream"));
        assert!(spec.query_params.contains(&("readonly".into(), "2".into())));
        assert!(spec
            .query_params
            .contains(&("max_execution_time".into(), "15".into())));
        assert!(spec
            .query_params
            .contains(&("max_result_rows".into(), "101".into())));
        assert!(spec
            .query_params
            .contains(&("max_result_bytes".into(), "16777216".into())));
        assert!(spec
            .query_params
            .iter()
            .all(|(k, _)| k != "password" && k != "user"));

        let tls_connector = sample_connector(true);
        let tls_spec = build_execute_request_spec(&tls_connector, "SELECT 1", &caps).expect("tls");
        assert_eq!(tls_spec.url, "https://ch.internal:8443/");
    }

    #[test]
    fn decode_arrow_stream_roundtrips_batches_and_enforces_caps() {
        let schema = Arc::new(Schema::new(vec![
            Field::new("cnt", DataType::Int64, false),
            Field::new("label", DataType::Utf8, true),
        ]));
        let batch = RecordBatch::try_new(
            schema.clone(),
            vec![
                Arc::new(Int64Array::from(vec![10, 20, 30])),
                Arc::new(StringArray::from(vec![Some("a"), Some("b"), None])),
            ],
        )
        .expect("batch");

        let mut buf = Vec::new();
        {
            let mut writer = StreamWriter::try_new(&mut buf, &schema).expect("writer");
            writer.write(&batch).expect("write");
            writer.finish().expect("finish");
        }

        let caps = QueryCaps::new(5_000, 2, 1_048_576);
        let outcome = decode_arrow_stream(&buf, &caps, 12).expect("decode");
        assert_eq!(
            outcome.columns,
            vec![
                ("cnt".to_string(), "Int64".to_string()),
                ("label".to_string(), "Utf8".to_string())
            ]
        );
        assert_eq!(outcome.row_count, 2);
        assert!(outcome.truncated);
        assert_eq!(outcome.elapsed_ms, 12);
        assert_eq!(outcome.rows[0], vec![Value::from(10), Value::from("a")]);
        assert_eq!(outcome.rows[1], vec![Value::from(20), Value::from("b")]);
    }

    #[test]
    fn map_http_error_sanitizes_secret_and_classifies_timeout_and_auth() {
        let auth_err = map_http_error(
            reqwest::StatusCode::UNAUTHORIZED,
            "Authentication failed for hunter2",
            "hunter2",
        );
        assert!(matches!(auth_err, EngineError::Authentication(ref m) if !m.contains("hunter2")));

        let timeout_err = map_http_error(
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            "Code: 159. DB::Exception: Timeout exceeded: TIMEOUT_EXCEEDED",
            "hunter2",
        );
        assert_eq!(timeout_err, EngineError::Timeout);

        let bytes_err = map_http_error(
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            "Code: 307. DB::Exception: Limit for result exceeded: TOO_MANY_BYTES",
            "hunter2",
        );
        assert_eq!(bytes_err, EngineError::ByteLimitExceeded);

        let ro_err = map_http_error(
            reqwest::StatusCode::FORBIDDEN,
            "Code: 164. DB::Exception: Cannot execute query in readonly mode. (READONLY)",
            "hunter2",
        );
        assert!(matches!(ro_err, EngineError::Upstream(_)));

        for (status, body) in [
            (503, ""),
            (502, "bad gateway"),
            (
                500,
                "Code: 202. DB::Exception: (TOO_MANY_SIMULTANEOUS_QUERIES)",
            ),
        ] {
            let status = reqwest::StatusCode::from_u16(status).unwrap();
            assert!(matches!(
                map_http_error(status, body, ""),
                EngineError::Connection(_)
            ));
        }
    }

    #[test]
    fn parameterized_request_spec_emits_param_calma_p_without_url_secrets() {
        use chrono::NaiveDate;

        use crate::engine::QueryParam;

        let connector = sample_connector(false);
        let caps = QueryCaps::new(15_000, 100, 1_048_576);
        let params = vec![
            QueryParam::Text("APAC' OR 1=1 --".to_string()),
            QueryParam::Int64(42),
            QueryParam::Bool(true),
            QueryParam::Date(NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()),
        ];

        let spec = build_execute_parameterized_request_spec(
            &connector,
            "SELECT count() FROM events WHERE region = {calma_p0:String} AND qty >= {calma_p1:Int64}",
            &params,
            &caps,
        )
        .expect("parameterized spec");

        assert!(!spec.url.contains("calma_ro"));
        assert!(!spec.url.contains("APAC"));
        assert!(spec.query_params.contains(&("readonly".into(), "2".into())));
        assert!(spec
            .query_params
            .contains(&("param_calma_p0".into(), "APAC' OR 1=1 --".into())));
        assert!(spec
            .query_params
            .contains(&("param_calma_p1".into(), "42".into())));
        assert!(spec
            .query_params
            .contains(&("param_calma_p2".into(), "true".into())));
        assert!(spec
            .query_params
            .contains(&("param_calma_p3".into(), "2026-12-01".into())));
    }
    /// Decode ClickHouse's escaped format (test-only inverse of the encoder).
    fn unescape_clickhouse_text(v: &str) -> String {
        let mut out = String::new();
        let mut chars = v.chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('0') => out.push('\0'),
                Some(other) => out.push(other),
                None => panic!("dangling backslash in escaped value"),
            }
        }
        out
    }

    #[test]
    fn text_params_use_clickhouse_escaped_format() {
        let original = "O'Brien\\path\nline2";
        let encoded = format_clickhouse_param(&QueryParam::Text(original.into()));
        assert_eq!(encoded, "O'Brien\\\\path\\nline2");
        assert_eq!(unescape_clickhouse_text(&encoded), original);

        // `'` is not special in the escaped format and must stay as-is.
        assert_eq!(
            format_clickhouse_param(&QueryParam::Text("it's".into())),
            "it's"
        );

        // A literal `\N` must not reach ClickHouse as the NULL marker.
        assert_eq!(
            format_clickhouse_param(&QueryParam::Text("\\N".into())),
            "\\\\N"
        );

        let controls = "a\tb\rc\0d\\";
        let encoded = format_clickhouse_param(&QueryParam::Text(controls.into()));
        assert_eq!(encoded, "a\\tb\\rc\\0d\\\\");
        assert!(!encoded.contains(['\t', '\r', '\0', '\n']));
        assert_eq!(unescape_clickhouse_text(&encoded), controls);
    }
}
