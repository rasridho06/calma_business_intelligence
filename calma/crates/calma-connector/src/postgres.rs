//! PostgreSQL connector engine (`FR-6`, `FR-7`, `FR-9`, `FR-10a.3`, `EC-5`).
//!
//! Connects directly with `sqlx::postgres::PgConnection` built from structured
//! [`PgConnectOptions`] (never from a free-form connection string), verifies
//! the host allowlist right before opening the socket (`EC-13`), discovers real
//! schemas/tables/columns from `pg_catalog`, and executes queries inside
//! `BEGIN TRANSACTION READ ONLY` with `SET LOCAL statement_timeout` while
//! streaming rows and enforcing `max_rows` and `max_bytes` incrementally.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use calma_core::QueryCaps;
use calma_store::ConnectorRecord;
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use futures_util::TryStreamExt;
use serde_json::Value;
use sqlx::postgres::{PgConnectOptions, PgConnection, PgRow, PgSslMode, PgValueFormat};
use sqlx::{
    AssertSqlSafe, Column, ConnectOptions, Connection, Executor, Row, SqlSafeStr, TypeInfo,
    ValueRef,
};
use uuid::Uuid;

use crate::allowlist::ensure_host_allowed;
use crate::engine::{
    ConnectorEngine, DiscoveredColumn, DiscoveredTable, EngineContext, QueryOutcome, QueryParam,
};
use crate::error::{EngineError, EngineResult};
use crate::redact::sanitize_error_with_secret;

/// Default PostgreSQL port.
pub const DEFAULT_POSTGRES_PORT: u16 = 5432;

/// Upper bound for establishing a PostgreSQL TCP/TLS connection.
const MAX_CONNECT_TIMEOUT_MS: u64 = 10_000;

/// Timeout for schema discovery queries.
const DISCOVERY_TIMEOUT_MS: u64 = 15_000;

/// PostgreSQL data-plane engine.
#[derive(Debug, Default, Clone, Copy)]
pub struct PostgresEngine;

impl PostgresEngine {
    /// Construct a new PostgreSQL engine instance.
    pub fn new() -> Self {
        Self
    }
}

/// Validate a PostgreSQL host string so URI userinfo or option smuggling is
/// impossible before building [`PgConnectOptions`].
pub fn validate_host(raw: Option<&str>) -> EngineResult<String> {
    let host = raw.map(str::trim).unwrap_or("");
    if host.is_empty() {
        return Err(EngineError::InvalidConfig(
            "the connector host must not be empty".to_string(),
        ));
    }

    // Strip brackets around IPv6 literals if present (`[::1]` -> `::1`).
    let normalized = if host.starts_with('[') && host.ends_with(']') && host.len() > 2 {
        &host[1..host.len() - 1]
    } else {
        host
    };

    if normalized.parse::<IpAddr>().is_ok() {
        return Ok(normalized.to_string());
    }

    // Reject whitespace, control chars, and URI delimiters (`@`, `/`, `?`, `#`, `:`, `\`).
    let valid_hostname = normalized.len() <= 253
        && normalized.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        });

    if !valid_hostname {
        return Err(EngineError::InvalidConfig(format!(
            "invalid PostgreSQL host '{normalized}'"
        )));
    }

    Ok(normalized.to_string())
}

/// Resolve and validate the port of a PostgreSQL connector.
pub fn resolve_port(port: Option<i64>) -> EngineResult<u16> {
    match port {
        None => Ok(DEFAULT_POSTGRES_PORT),
        Some(value) => u16::try_from(value).ok().filter(|&p| p > 0).ok_or_else(|| {
            EngineError::InvalidConfig(format!("invalid PostgreSQL port '{value}'"))
        }),
    }
}

/// Build structured [`PgConnectOptions`] from a [`ConnectorRecord`] and
/// decrypted secret.
///
/// Never parses a user-supplied connection string and never reads `~/.pgpass`.
pub fn build_connect_options(
    connector: &ConnectorRecord,
    secret: &str,
) -> EngineResult<(String, u16, PgConnectOptions)> {
    let host = validate_host(connector.host.as_deref())?;
    let port = resolve_port(connector.port)?;

    let username = connector
        .username
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            EngineError::InvalidConfig("the PostgreSQL username is required".to_string())
        })?;

    let database = connector
        .database_name
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("postgres");

    let ssl_mode = if connector.tls {
        PgSslMode::Require
    } else {
        PgSslMode::Prefer
    };

    let mut options = PgConnectOptions::new_without_pgpass()
        .host(&host)
        .port(port)
        .username(username)
        .database(database)
        .ssl_mode(ssl_mode)
        .application_name("calma")
        // Spec 04 NFR-6: never emit raw user SQL in sqlx query/slow-query logs.
        .disable_statement_logging();

    if !secret.is_empty() {
        options = options.password(secret);
    }

    Ok((host, port, options))
}

/// Quote a PostgreSQL identifier safely (`"` doubled).
fn quote_pg_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

/// Open a real PostgreSQL connection after enforcing the host allowlist.
async fn connect(ctx: &EngineContext<'_>, connect_timeout_ms: u64) -> EngineResult<PgConnection> {
    let secret = ctx.secret.expose();
    let (host, port, options) = build_connect_options(ctx.connector, secret)?;

    // Re-check the allowlist right before opening a socket (`FR-6`, `EC-13`).
    ensure_host_allowed(ctx.allowlist, &host, Some(port)).await?;

    let timeout = Duration::from_millis(connect_timeout_ms.clamp(500, MAX_CONNECT_TIMEOUT_MS));
    match tokio::time::timeout(timeout, PgConnection::connect_with(&options)).await {
        Ok(Ok(conn)) => Ok(conn),
        Ok(Err(err)) => Err(map_pg_error(err, secret)),
        Err(_) => Err(EngineError::Connection(
            "timed out while connecting to PostgreSQL".to_string(),
        )),
    }
}

/// Map a `sqlx::Error` onto a sanitized [`EngineError`].
pub fn map_pg_error(err: sqlx::Error, secret: &str) -> EngineError {
    if let sqlx::Error::Database(db_err) = &err {
        let code = db_err.code().map(|c| c.into_owned()).unwrap_or_default();
        if code == "57014" {
            return EngineError::Timeout;
        }
        let sanitized = sanitize_error_with_secret(db_err.message(), secret);
        if code == "28P01" || code == "28000" {
            return EngineError::Authentication(sanitized);
        }
        // The server is restarting or has no free connection: the same request
        // can succeed later (`Spec 03 FR-11`).
        if matches!(code.as_str(), "57P01" | "57P02" | "57P03" | "53300") || code.starts_with("08")
        {
            return EngineError::Connection(sanitized);
        }
        return EngineError::Upstream(sanitized);
    }

    let sanitized = sanitize_error_with_secret(&err.to_string(), secret);
    match err {
        sqlx::Error::Io(_) | sqlx::Error::Tls(_) | sqlx::Error::PoolTimedOut => {
            EngineError::Connection(sanitized)
        }
        _ => EngineError::Upstream(sanitized),
    }
}

/// Map a PostgreSQL type name onto an Arrow-style display type name.
pub fn pg_type_to_arrow_name(pg_type: &str) -> String {
    match pg_type.to_ascii_uppercase().as_str() {
        "BOOL" => "Boolean".to_string(),
        "INT2" => "Int16".to_string(),
        "INT4" => "Int32".to_string(),
        "INT8" => "Int64".to_string(),
        "OID" => "UInt32".to_string(),
        "FLOAT4" => "Float32".to_string(),
        "FLOAT8" => "Float64".to_string(),
        "NUMERIC" => "Decimal".to_string(),
        "TEXT" | "VARCHAR" | "BPCHAR" | "CHAR" | "NAME" | "CITEXT" | "UUID" | "JSON" | "JSONB"
        | "UNKNOWN" => "Utf8".to_string(),
        "DATE" => "Date32".to_string(),
        "TIME" | "TIMETZ" => "Time64".to_string(),
        "TIMESTAMP" | "TIMESTAMPTZ" => "Timestamp".to_string(),
        "BYTEA" => "Binary".to_string(),
        other => other.to_string(),
    }
}

/// Decode a PostgreSQL binary `NUMERIC` payload into a decimal string.
///
/// Format: `ndigits: u16`, `weight: i16`, `sign: u16`, `dscale: u16`, followed
/// by `ndigits` big-endian base-10000 `u16` digits.
pub fn decode_pg_numeric_bytes(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 8 {
        return None;
    }
    let ndigits = u16::from_be_bytes([bytes[0], bytes[1]]) as usize;
    let weight = i16::from_be_bytes([bytes[2], bytes[3]]);
    let sign = u16::from_be_bytes([bytes[4], bytes[5]]);
    let dscale = u16::from_be_bytes([bytes[6], bytes[7]]) as usize;

    match sign {
        0xC000 => return Some("NaN".to_string()),
        0xD000 => return Some("Infinity".to_string()),
        0xF000 => return Some("-Infinity".to_string()),
        0x0000 | 0x4000 => {}
        _ => return None,
    }

    if bytes.len() < 8 + ndigits * 2 {
        return None;
    }

    let mut digits = Vec::with_capacity(ndigits);
    for idx in 0..ndigits {
        let offset = 8 + idx * 2;
        digits.push(u16::from_be_bytes([bytes[offset], bytes[offset + 1]]));
    }

    let mut out = String::new();
    if sign == 0x4000 {
        out.push('-');
    }

    // Integer part: weight >= 0 means digits[0..=weight] are before the decimal point.
    if weight < 0 || digits.is_empty() {
        out.push('0');
    } else {
        let int_groups = (weight as usize) + 1;
        for group_idx in 0..int_groups {
            let group = digits.get(group_idx).copied().unwrap_or(0);
            if group_idx == 0 {
                out.push_str(&group.to_string());
            } else {
                out.push_str(&format!("{group:04}"));
            }
        }
    }

    if dscale > 0 {
        out.push('.');
        let mut frac = String::new();
        // Leading zero groups when weight < -1 (e.g. 0.00005 has weight = -2).
        if weight < -1 {
            let zero_groups = (-weight - 1) as usize;
            for _ in 0..zero_groups {
                frac.push_str("0000");
                if frac.len() >= dscale {
                    break;
                }
            }
        }
        let first_frac_idx = if weight < 0 { 0 } else { (weight as usize) + 1 };
        for &group in digits.iter().skip(first_frac_idx) {
            if frac.len() >= dscale {
                break;
            }
            frac.push_str(&format!("{group:04}"));
        }
        while frac.len() < dscale {
            frac.push('0');
        }
        frac.truncate(dscale);
        out.push_str(&frac);
    }

    Some(out)
}

/// Convert a single PostgreSQL cell into a [`serde_json::Value`].
fn decode_pg_cell(row: &PgRow, index: usize) -> Value {
    let raw = match row.try_get_raw(index) {
        Ok(v) => v,
        Err(_) => return Value::Null,
    };
    if raw.is_null() {
        return Value::Null;
    }

    let type_name = row.column(index).type_info().name().to_ascii_uppercase();

    if raw.format() == PgValueFormat::Text {
        return match raw.as_str() {
            Ok(text) => decode_pg_text_value(&type_name, text),
            Err(_) => Value::Null,
        };
    }

    match type_name.as_str() {
        "BOOL" => row
            .try_get::<bool, _>(index)
            .map(Value::Bool)
            .unwrap_or(Value::Null),
        "INT2" => row
            .try_get::<i16, _>(index)
            .map(Value::from)
            .unwrap_or(Value::Null),
        "INT4" => row
            .try_get::<i32, _>(index)
            .map(Value::from)
            .unwrap_or(Value::Null),
        "INT8" => row
            .try_get::<i64, _>(index)
            .map(Value::from)
            .unwrap_or(Value::Null),
        "OID" => raw
            .as_bytes()
            .ok()
            .and_then(|b| <[u8; 4]>::try_from(b).ok())
            .map(|b| Value::from(u32::from_be_bytes(b)))
            .unwrap_or(Value::Null),
        "FLOAT4" => row
            .try_get::<f32, _>(index)
            .ok()
            .and_then(|v| serde_json::Number::from_f64(f64::from(v)))
            .map(Value::Number)
            .unwrap_or(Value::Null),
        "FLOAT8" => row
            .try_get::<f64, _>(index)
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        "NUMERIC" => raw
            .as_bytes()
            .ok()
            .and_then(decode_pg_numeric_bytes)
            .map(Value::String)
            .unwrap_or(Value::Null),
        "TEXT" | "VARCHAR" | "BPCHAR" | "CHAR" | "NAME" | "CITEXT" | "UNKNOWN" => row
            .try_get::<String, _>(index)
            .map(Value::String)
            .unwrap_or(Value::Null),
        "UUID" => row
            .try_get::<Uuid, _>(index)
            .map(|u| Value::String(u.to_string()))
            .unwrap_or(Value::Null),
        "JSON" | "JSONB" => row.try_get::<Value, _>(index).unwrap_or(Value::Null),
        "DATE" => row
            .try_get::<NaiveDate, _>(index)
            .map(|d| Value::String(d.to_string()))
            .unwrap_or(Value::Null),
        "TIME" => row
            .try_get::<NaiveTime, _>(index)
            .map(|t| Value::String(t.to_string()))
            .unwrap_or(Value::Null),
        "TIMESTAMP" => row
            .try_get::<NaiveDateTime, _>(index)
            .map(|dt| Value::String(dt.to_string()))
            .unwrap_or(Value::Null),
        "TIMESTAMPTZ" => row
            .try_get::<DateTime<Utc>, _>(index)
            .map(|dt| Value::String(dt.to_rfc3339()))
            .unwrap_or(Value::Null),
        "BYTEA" => row
            .try_get::<Vec<u8>, _>(index)
            .map(|bytes| Value::String(format!("\\x{}", hex::encode(bytes))))
            .unwrap_or(Value::Null),
        _ => match raw.as_str() {
            Ok(s) => Value::String(s.to_string()),
            Err(_) => raw
                .as_bytes()
                .map(|b| Value::String(format!("\\x{}", hex::encode(b))))
                .unwrap_or(Value::Null),
        },
    }
}

/// Convert a text-formatted PostgreSQL value into JSON according to its type.
pub fn decode_pg_text_value(type_name: &str, text: &str) -> Value {
    match type_name {
        "BOOL" => match text {
            "t" | "true" | "TRUE" => Value::Bool(true),
            "f" | "false" | "FALSE" => Value::Bool(false),
            _ => Value::String(text.to_string()),
        },
        "INT2" | "INT4" | "INT8" => text
            .parse::<i64>()
            .map(Value::from)
            .unwrap_or_else(|_| Value::String(text.to_string())),
        "OID" => text
            .parse::<u64>()
            .map(Value::from)
            .unwrap_or_else(|_| Value::String(text.to_string())),
        "FLOAT4" | "FLOAT8" => text
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        "JSON" | "JSONB" => {
            serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string()))
        }
        _ => Value::String(text.to_string()),
    }
}

/// Convert a full [`PgRow`] into a JSON row vector.
fn decode_pg_row(row: &PgRow) -> Vec<Value> {
    (0..row.len()).map(|i| decode_pg_cell(row, i)).collect()
}

/// Estimate the serialized JSON byte size of a decoded row so `max_bytes` is
/// enforced incrementally as rows arrive (`NFR-4`, `EC-5`).
pub fn serialized_row_bytes(row: &[Value]) -> u64 {
    serde_json::to_vec(row)
        .map(|buf| buf.len() as u64)
        .unwrap_or(0)
}

/// Bind one typed [`QueryParam`] onto a PostgreSQL `sqlx` query (`$1..$N`).
fn bind_pg_param<'q>(
    query: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
    param: &'q QueryParam,
) -> sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments> {
    match param {
        QueryParam::Text(v) => query.bind(v.as_str()),
        QueryParam::Int64(v) => query.bind(*v),
        QueryParam::Float64(v) => query.bind(*v),
        QueryParam::Bool(v) => query.bind(*v),
        QueryParam::Date(v) => query.bind(*v),
        QueryParam::Timestamp(v) => query.bind(*v),
        QueryParam::Timestamptz(v) => query.bind(*v),
        QueryParam::Uuid(v) => query.bind(*v),
    }
}

#[async_trait]
impl ConnectorEngine for PostgresEngine {
    fn connector_type(&self) -> &'static str {
        "postgres"
    }

    async fn discover(&self, ctx: &EngineContext<'_>) -> EngineResult<Vec<DiscoveredTable>> {
        let secret = ctx.secret.expose();
        let mut conn = connect(ctx, MAX_CONNECT_TIMEOUT_MS).await?;

        let schema_filter = ctx
            .connector
            .schema_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let result = tokio::time::timeout(Duration::from_millis(DISCOVERY_TIMEOUT_MS), async {
            sqlx::query("BEGIN TRANSACTION READ ONLY")
                .execute(&mut conn)
                .await
                .map_err(|e| map_pg_error(e, secret))?;

            sqlx::query(AssertSqlSafe(format!(
                "SET LOCAL statement_timeout = {DISCOVERY_TIMEOUT_MS}"
            )))
            .execute(&mut conn)
            .await
            .map_err(|e| map_pg_error(e, secret))?;

            let table_rows = sqlx::query(
                "SELECT n.nspname AS schema_name,
                        c.relname AS table_name,
                        CASE c.relkind
                            WHEN 'v' THEN 'view'
                            WHEN 'm' THEN 'materialized_view'
                            ELSE 'table'
                        END AS table_type,
                        CASE WHEN c.reltuples >= 0 THEN c.reltuples::bigint ELSE NULL END AS row_count
                 FROM pg_catalog.pg_class c
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                 WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f')
                   AND n.nspname NOT IN ('pg_catalog', 'information_schema', 'pg_toast')
                   AND n.nspname NOT LIKE 'pg_temp_%'
                   AND n.nspname NOT LIKE 'pg_toast_temp_%'
                   AND ($1::text IS NULL OR n.nspname = $1)
                 ORDER BY n.nspname, c.relname",
            )
            .bind(schema_filter.as_deref())
            .fetch_all(&mut conn)
            .await
            .map_err(|e| map_pg_error(e, secret))?;

            let column_rows = sqlx::query(
                "SELECT n.nspname AS schema_name,
                        c.relname AS table_name,
                        a.attname AS column_name,
                        pg_catalog.format_type(a.atttypid, a.atttypmod) AS data_type,
                        NOT a.attnotnull AS nullable,
                        EXISTS (
                            SELECT 1
                            FROM pg_catalog.pg_index i
                            WHERE i.indrelid = c.oid
                              AND i.indisprimary
                              AND a.attnum = ANY(i.indkey)
                        ) AS is_primary_key
                 FROM pg_catalog.pg_attribute a
                 JOIN pg_catalog.pg_class c ON c.oid = a.attrelid
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                 WHERE a.attnum > 0
                   AND NOT a.attisdropped
                   AND c.relkind IN ('r', 'p', 'v', 'm', 'f')
                   AND n.nspname NOT IN ('pg_catalog', 'information_schema', 'pg_toast')
                   AND n.nspname NOT LIKE 'pg_temp_%'
                   AND n.nspname NOT LIKE 'pg_toast_temp_%'
                   AND ($1::text IS NULL OR n.nspname = $1)
                 ORDER BY n.nspname, c.relname, a.attnum",
            )
            .bind(schema_filter.as_deref())
            .fetch_all(&mut conn)
            .await
            .map_err(|e| map_pg_error(e, secret))?;

            let _ = sqlx::query("ROLLBACK").execute(&mut conn).await;

            let mut columns_by_table: BTreeMap<(String, String), Vec<DiscoveredColumn>> =
                BTreeMap::new();
            for row in column_rows {
                let schema_name: String = row.try_get("schema_name").unwrap_or_default();
                let table_name: String = row.try_get("table_name").unwrap_or_default();
                let column = DiscoveredColumn {
                    name: row.try_get("column_name").unwrap_or_default(),
                    data_type: row.try_get("data_type").unwrap_or_default(),
                    nullable: row.try_get("nullable").unwrap_or(true),
                    is_primary_key: row.try_get("is_primary_key").unwrap_or(false),
                };
                columns_by_table
                    .entry((schema_name, table_name))
                    .or_default()
                    .push(column);
            }

            let now = Utc::now().to_rfc3339();
            let mut tables = Vec::with_capacity(table_rows.len());
            for row in table_rows {
                let schema_name: String = row.try_get("schema_name").unwrap_or_default();
                let name: String = row.try_get("table_name").unwrap_or_default();
                let table_type: String = row
                    .try_get("table_type")
                    .unwrap_or_else(|_| "table".to_string());
                let row_count: Option<i64> = row.try_get("row_count").ok().flatten();
                let columns = columns_by_table
                    .remove(&(schema_name.clone(), name.clone()))
                    .unwrap_or_default();

                tables.push(DiscoveredTable {
                    id: Uuid::new_v4().to_string(),
                    connector_id: ctx.connector.id.clone(),
                    schema_name,
                    name,
                    table_type,
                    file_path: None,
                    is_queryable: true,
                    row_count,
                    columns,
                    updated_at: now.clone(),
                });
            }

            Ok::<Vec<DiscoveredTable>, EngineError>(tables)
        })
        .await;

        let _ = conn.close().await;

        match result {
            Ok(inner) => inner,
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
        let mut conn = connect(ctx, caps.timeout_ms.min(MAX_CONNECT_TIMEOUT_MS)).await?;

        let schema_name = ctx
            .connector
            .schema_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let timeout = Duration::from_millis(caps.timeout_ms.max(1));
        let exec_result = tokio::time::timeout(timeout, async {
            sqlx::query("BEGIN TRANSACTION READ ONLY")
                .execute(&mut conn)
                .await
                .map_err(|e| map_pg_error(e, secret))?;

            sqlx::query(AssertSqlSafe(format!(
                "SET LOCAL statement_timeout = {}",
                caps.timeout_ms
            )))
            .execute(&mut conn)
            .await
            .map_err(|e| map_pg_error(e, secret))?;

            if let Some(schema) = schema_name.as_deref() {
                let search_path =
                    format!("SET LOCAL search_path = {}, public", quote_pg_ident(schema));
                sqlx::query(AssertSqlSafe(search_path))
                    .execute(&mut conn)
                    .await
                    .map_err(|e| map_pg_error(e, secret))?;
            }

            let mut columns: Vec<(String, String)> = Vec::new();
            let mut rows: Vec<Vec<Value>> = Vec::new();
            let mut truncated = false;
            let mut total_bytes: u64 = 0;

            {
                let mut query = sqlx::query(AssertSqlSafe(sql)).persistent(false);
                for param in params {
                    query = bind_pg_param(query, param);
                }
                let mut stream = query.fetch(&mut conn);

                while let Some(row) = stream
                    .try_next()
                    .await
                    .map_err(|e| map_pg_error(e, secret))?
                {
                    if columns.is_empty() {
                        columns = row
                            .columns()
                            .iter()
                            .map(|col| {
                                (
                                    col.name().to_string(),
                                    pg_type_to_arrow_name(col.type_info().name()),
                                )
                            })
                            .collect();
                    }

                    // Fetch up to max_rows + 1 to detect truncation without materializing everything.
                    if rows.len() as u64 >= caps.max_rows {
                        truncated = true;
                        break;
                    }

                    let decoded = decode_pg_row(&row);
                    total_bytes = total_bytes.saturating_add(serialized_row_bytes(&decoded));
                    if total_bytes > caps.max_bytes {
                        return Err(EngineError::ByteLimitExceeded);
                    }

                    rows.push(decoded);
                }
            }

            // Populate column metadata on 0-row SELECT results when supported.
            if columns.is_empty() {
                if let Ok(desc) = conn
                    .describe(AssertSqlSafe(sql.to_string()).into_sql_str())
                    .await
                {
                    columns = desc
                        .columns()
                        .iter()
                        .map(|col| {
                            (
                                col.name().to_string(),
                                pg_type_to_arrow_name(col.type_info().name()),
                            )
                        })
                        .collect();
                }
            }

            let _ = sqlx::query("ROLLBACK").execute(&mut conn).await;

            let row_count = rows.len();
            Ok(QueryOutcome {
                columns,
                rows,
                row_count,
                truncated,
                elapsed_ms: started.elapsed().as_millis() as u64,
            })
        })
        .await;

        let _ = conn.close().await;

        match exec_result {
            Ok(inner) => inner,
            Err(_) => Err(EngineError::Timeout),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_connector() -> ConnectorRecord {
        ConnectorRecord {
            id: "conn-pg-1".to_string(),
            name: "Analytics PG".to_string(),
            connector_type: "postgres".to_string(),
            host: Some("db.internal".to_string()),
            port: Some(5432),
            database_name: Some("analytics".to_string()),
            schema_name: Some("public".to_string()),
            username: Some("calma_ro".to_string()),
            password_ciphertext: None,
            password_nonce: None,
            key_id: None,
            tls: true,
            status: "disconnected".to_string(),
            last_error: None,
            last_tested_at: None,
            created_by: "user-1".to_string(),
            created_at: "2026-12-21T00:00:00Z".to_string(),
            updated_at: "2026-12-21T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn build_connect_options_sets_structured_fields_and_tls() {
        let connector = sample_connector();
        let (host, port, opts) =
            build_connect_options(&connector, "s3cr3t").expect("valid options");
        assert_eq!(host, "db.internal");
        assert_eq!(port, 5432);
        assert_eq!(opts.get_host(), "db.internal");
        assert_eq!(opts.get_port(), 5432);
        assert_eq!(opts.get_username(), "calma_ro");
        assert_eq!(opts.get_database(), Some("analytics"));
        assert!(matches!(opts.get_ssl_mode(), PgSslMode::Require));
        assert_eq!(opts.get_application_name(), Some("calma"));
    }

    #[test]
    fn validate_host_rejects_uri_smuggling_and_accepts_ipv6() {
        assert!(validate_host(Some("user:pass@evil.host")).is_err());
        assert!(validate_host(Some("db.internal/other?sslmode=disable")).is_err());
        assert!(validate_host(Some("")).is_err());
        assert_eq!(validate_host(Some("[::1]")).expect("bracketed ipv6"), "::1");
        assert_eq!(validate_host(Some("10.20.0.5")).expect("ipv4"), "10.20.0.5");
    }

    #[test]
    fn decode_pg_numeric_handles_positive_negative_fraction_and_nan() {
        // 123.45: ndigits=2, weight=0, sign=0, dscale=2, digits=[123, 4500]
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&2u16.to_be_bytes());
        bytes.extend_from_slice(&0i16.to_be_bytes());
        bytes.extend_from_slice(&0u16.to_be_bytes());
        bytes.extend_from_slice(&2u16.to_be_bytes());
        bytes.extend_from_slice(&123u16.to_be_bytes());
        bytes.extend_from_slice(&4500u16.to_be_bytes());
        assert_eq!(decode_pg_numeric_bytes(&bytes).as_deref(), Some("123.45"));

        // -0.00005: ndigits=1, weight=-2, sign=0x4000, dscale=5, digits=[5000]
        let mut neg = Vec::new();
        neg.extend_from_slice(&1u16.to_be_bytes());
        neg.extend_from_slice(&(-2i16).to_be_bytes());
        neg.extend_from_slice(&0x4000u16.to_be_bytes());
        neg.extend_from_slice(&5u16.to_be_bytes());
        neg.extend_from_slice(&5000u16.to_be_bytes());
        assert_eq!(decode_pg_numeric_bytes(&neg).as_deref(), Some("-0.00005"));

        // NaN: sign=0xC000
        let mut nan = Vec::new();
        nan.extend_from_slice(&0u16.to_be_bytes());
        nan.extend_from_slice(&0i16.to_be_bytes());
        nan.extend_from_slice(&0xC000u16.to_be_bytes());
        nan.extend_from_slice(&0u16.to_be_bytes());
        assert_eq!(decode_pg_numeric_bytes(&nan).as_deref(), Some("NaN"));
    }

    #[test]
    fn decode_pg_text_value_parses_primitives_and_json() {
        assert_eq!(decode_pg_text_value("BOOL", "t"), Value::Bool(true));
        assert_eq!(decode_pg_text_value("INT8", "42"), Value::from(42));
        assert_eq!(
            decode_pg_text_value("JSONB", r#"{"ok":true}"#),
            serde_json::json!({"ok": true})
        );
        assert_eq!(
            decode_pg_text_value("TEXT", "hello"),
            Value::String("hello".to_string())
        );
    }

    #[test]
    fn pg_type_to_arrow_name_maps_core_types() {
        assert_eq!(pg_type_to_arrow_name("int8"), "Int64");
        assert_eq!(pg_type_to_arrow_name("bool"), "Boolean");
        assert_eq!(pg_type_to_arrow_name("timestamptz"), "Timestamp");
        assert_eq!(pg_type_to_arrow_name("numeric"), "Decimal");
    }
}
