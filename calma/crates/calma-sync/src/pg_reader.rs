//! PostgreSQL schema introspection, incremental window SQL builder, and
//! bounded Arrow `RecordBatch` streaming reader (`FR-11`, `FR-12`, `NFR-3`).

use std::sync::Arc;
use std::time::Duration;

use arrow::array::{
    ArrayRef, BooleanBuilder, Date32Builder, Decimal128Builder, Decimal256Builder, Float32Builder,
    Float64Builder, Int16Builder, Int32Builder, Int64Builder, StringBuilder,
    TimestampMicrosecondBuilder, UInt64Array, UInt8Array,
};
use arrow::datatypes::{i256, DataType, Field, Schema, SchemaRef, TimeUnit};
use arrow::record_batch::RecordBatch;
use calma_connector::postgres::{build_connect_options, map_pg_error};
use calma_connector::{ensure_host_allowed, EngineError};
use calma_core::{HostAllowlist, SecretString};
use calma_store::{ConnectorRecord, CursorType};
use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, SecondsFormat, TimeDelta, Utc};
use sqlx::postgres::{PgArguments, PgConnection, PgRow};
use sqlx::query::Query;
use sqlx::{Connection, Postgres, Row};
use uuid::Uuid;

use crate::error::SyncError;
use crate::schema::{
    quote_pg_ident, validate_identifier, SYSTEM_IS_DELETED_COL, SYSTEM_VERSION_COL,
};
use crate::types::{MappedColumn, PgSourceColumn};

/// Upper bound for establishing a PostgreSQL TCP/TLS connection.
const CONNECT_TIMEOUT_MS: u64 = 10_000;

/// Timeout for `pg_catalog` table introspection queries.
const INTROSPECT_TIMEOUT_MS: u64 = 15_000;

/// Days between `0001-01-01` (CE day 1) and `1970-01-01` (Unix epoch).
const UNIX_EPOCH_CE_DAYS: i32 = 719_163;

/// Typed bind parameter produced by [`build_incremental_window_sql`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CursorParam {
    Timestamp(DateTime<Utc>),
    Int64(i64),
    Text(String),
}

/// Parameterized incremental `SELECT` statement with typed bind arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncrementalWindowQuery {
    pub sql: String,
    pub params: Vec<CursorParam>,
}

/// Decoded PostgreSQL scalar cell ready to append to [`PgBatchBuilder`].
#[derive(Debug, Clone, PartialEq)]
pub enum PgValue {
    Null,
    Bool(bool),
    Int16(i16),
    Int32(i32),
    Int64(i64),
    Float32(f32),
    Float64(f64),
    /// Exact decimal text (e.g. from `"col"::text`) for `Decimal128` / `Decimal256`.
    DecimalText(String),
    Text(String),
    Date(NaiveDate),
    Timestamp(NaiveDateTime),
    Timestamptz(DateTime<Utc>),
}

/// Bind typed cursor window parameters onto a `sqlx::query::Query`.
pub fn bind_cursor_params<'q>(
    mut query: Query<'q, Postgres, PgArguments>,
    params: &'q [CursorParam],
) -> Query<'q, Postgres, PgArguments> {
    for param in params {
        query = match param {
            CursorParam::Timestamp(ts) => query.bind(*ts),
            CursorParam::Int64(n) => query.bind(*n),
            CursorParam::Text(s) => query.bind(s.as_str()),
        };
    }
    query
}

pub(crate) fn map_engine_error(err: EngineError) -> SyncError {
    match err {
        EngineError::HostNotAllowed(msg) | EngineError::InvalidConfig(msg) => {
            SyncError::Validation(msg)
        }
        EngineError::Connection(msg) | EngineError::HostUnresolved(msg) => {
            SyncError::Connection(msg)
        }
        EngineError::Authentication(msg) => SyncError::Authentication(msg),
        EngineError::NotReadOnly(msg) => SyncError::Validation(msg),
        EngineError::TableNotQueryable(msg) => SyncError::Validation(msg),
        EngineError::Timeout => SyncError::Connection("PostgreSQL request timed out".to_string()),
        EngineError::ByteLimitExceeded => {
            SyncError::Upstream("PostgreSQL response exceeded byte limit".to_string())
        }
        EngineError::SecretDecryptionFailed => {
            SyncError::Upstream("stored PostgreSQL secret could not be decrypted".to_string())
        }
        EngineError::Upstream(msg) => SyncError::Upstream(msg),
    }
}

/// Open a PostgreSQL connection from structured options after enforcing the
/// host allowlist immediately before connecting (`EC-13`).
pub(crate) async fn open_pg_connection(
    connector: &ConnectorRecord,
    secret: &str,
    allowlist: Option<&HostAllowlist>,
) -> Result<PgConnection, SyncError> {
    let (host, port, options) =
        build_connect_options(connector, secret).map_err(map_engine_error)?;

    ensure_host_allowed(allowlist, &host, Some(port))
        .await
        .map_err(map_engine_error)?;

    let timeout = Duration::from_millis(CONNECT_TIMEOUT_MS);
    match tokio::time::timeout(timeout, PgConnection::connect_with(&options)).await {
        Ok(Ok(conn)) => Ok(conn),
        Ok(Err(err)) => Err(map_engine_error(map_pg_error(err, secret))),
        Err(_) => Err(SyncError::Connection(
            "timed out while connecting to PostgreSQL".to_string(),
        )),
    }
}

/// Introspect a PostgreSQL table's column metadata on an existing connection.
///
/// Queries `pg_catalog` directly so custom domains (`typtype = 'd'`), enums
/// (`typtype = 'e'`), arrays, ranges, `interval`, and `bytea` keep their exact
/// type names for `map_pg_columns` rejection (`FR-11`), and extracts exact
/// `(precision, scale)` from `atttypmod` for constrained `numeric(p,s)`.
pub(crate) async fn introspect_pg_table_on_conn(
    conn: &mut PgConnection,
    secret: &str,
    schema: &str,
    table: &str,
) -> Result<Vec<PgSourceColumn>, SyncError> {
    let valid_schema = validate_identifier(schema, "source schema")?;
    let valid_table = validate_identifier(table, "source table")?;

    let timeout = Duration::from_millis(INTROSPECT_TIMEOUT_MS);
    tokio::time::timeout(timeout, async {
        let mut tx = conn
            .begin_with("BEGIN TRANSACTION READ ONLY")
            .await
            .map_err(|e| map_engine_error(map_pg_error(e, secret)))?;

        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SET LOCAL statement_timeout = {INTROSPECT_TIMEOUT_MS}"
        )))
        .execute(&mut *tx)
        .await
        .map_err(|e| map_engine_error(map_pg_error(e, secret)))?;

        let rows = sqlx::query(
            "SELECT a.attname AS column_name,
                    CASE
                        WHEN tn.nspname <> 'pg_catalog'
                             AND t.typname IN (
                                 'bool', 'int2', 'int4', 'int8', 'float4', 'float8',
                                 'numeric', 'text', 'varchar', 'bpchar', 'uuid',
                                 'json', 'jsonb', 'date', 'timestamp', 'timestamptz'
                             )
                        THEN tn.nspname || '.' || t.typname
                        ELSE t.typname
                    END AS udt_name,
                    pg_catalog.format_type(a.atttypid, a.atttypmod) AS format_type,
                    CASE
                        WHEN t.typtype = 'b'
                             AND tn.nspname = 'pg_catalog'
                             AND t.typname = 'numeric'
                             AND a.atttypmod <> -1
                        THEN ((a.atttypmod - 4) >> 16) & 65535
                        ELSE NULL
                    END::int4 AS numeric_precision,
                    CASE
                        WHEN t.typtype = 'b'
                             AND tn.nspname = 'pg_catalog'
                             AND t.typname = 'numeric'
                             AND a.atttypmod <> -1
                        THEN (a.atttypmod - 4) & 65535
                        ELSE NULL
                    END::int4 AS numeric_scale,
                    NOT a.attnotnull AS nullable,
                    ((a.atthasdef AND d.oid IS NOT NULL)
                     OR a.attidentity <> ''
                     OR a.attgenerated <> '') AS has_default
             FROM pg_catalog.pg_attribute a
             JOIN pg_catalog.pg_class c ON c.oid = a.attrelid
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             JOIN pg_catalog.pg_type t ON t.oid = a.atttypid
             JOIN pg_catalog.pg_namespace tn ON tn.oid = t.typnamespace
             LEFT JOIN pg_catalog.pg_attrdef d
                    ON d.adrelid = c.oid AND d.adnum = a.attnum
             WHERE n.nspname = $1
               AND c.relname = $2
               AND c.relkind IN ('r', 'p', 'v', 'm', 'f')
               AND a.attnum > 0
               AND NOT a.attisdropped
             ORDER BY a.attnum",
        )
        .bind(valid_schema)
        .bind(valid_table)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| map_engine_error(map_pg_error(e, secret)))?;

        let _ = tx.rollback().await;

        if rows.is_empty() {
            return Err(SyncError::Validation(format!(
                "source table '{valid_schema}.{valid_table}' does not exist or has no visible columns"
            )));
        }

        let mut columns = Vec::with_capacity(rows.len());
        for row in rows {
            columns.push(PgSourceColumn {
                name: row
                    .try_get("column_name")
                    .map_err(|e| map_engine_error(map_pg_error(e, secret)))?,
                udt_name: row
                    .try_get("udt_name")
                    .map_err(|e| map_engine_error(map_pg_error(e, secret)))?,
                format_type: row
                    .try_get("format_type")
                    .map_err(|e| map_engine_error(map_pg_error(e, secret)))?,
                precision: row
                    .try_get("numeric_precision")
                    .map_err(|e| map_engine_error(map_pg_error(e, secret)))?,
                scale: row
                    .try_get("numeric_scale")
                    .map_err(|e| map_engine_error(map_pg_error(e, secret)))?,
                nullable: row
                    .try_get("nullable")
                    .map_err(|e| map_engine_error(map_pg_error(e, secret)))?,
                has_default: row
                    .try_get("has_default")
                    .map_err(|e| map_engine_error(map_pg_error(e, secret)))?,
            });
        }

        Ok(columns)
    })
    .await
    .map_err(|_| SyncError::Connection("PostgreSQL schema introspection timed out".to_string()))?
}

/// Introspect a PostgreSQL table's column metadata from `pg_catalog`.
pub async fn introspect_pg_table(
    connector: &ConnectorRecord,
    secret: &SecretString,
    allowlist: Option<&HostAllowlist>,
    schema: &str,
    table: &str,
) -> Result<Vec<PgSourceColumn>, SyncError> {
    let mut conn = open_pg_connection(connector, secret.expose(), allowlist).await?;
    let result = introspect_pg_table_on_conn(&mut conn, secret.expose(), schema, table).await;
    let _ = conn.close().await;
    result
}

fn needs_text_cast(col: &MappedColumn) -> bool {
    matches!(
        col.arrow_type,
        DataType::Decimal128(_, _) | DataType::Decimal256(_, _)
    ) || col.is_unconstrained_numeric
        || matches!(col.pg_type.to_ascii_lowercase().as_str(), "json" | "jsonb")
}

fn build_select_projection(columns: &[MappedColumn]) -> Result<String, SyncError> {
    if columns.is_empty() {
        return Err(SyncError::Validation(
            "at least one column must be selected for sync".to_string(),
        ));
    }

    let mut exprs = Vec::with_capacity(columns.len());
    for col in columns {
        let quoted = quote_pg_ident(&col.name)?;
        if needs_text_cast(col) {
            exprs.push(format!("{quoted}::text AS {quoted}"));
        } else {
            exprs.push(quoted);
        }
    }
    Ok(exprs.join(", "))
}

/// Build the `SELECT` query for a `full_snapshot` stream.
pub fn build_full_snapshot_sql(
    schema: &str,
    table: &str,
    columns: &[MappedColumn],
) -> Result<String, SyncError> {
    let quoted_schema = quote_pg_ident(schema)?;
    let quoted_table = quote_pg_ident(table)?;
    let projection = build_select_projection(columns)?;
    Ok(format!(
        "SELECT {projection} FROM {quoted_schema}.{quoted_table}"
    ))
}

/// Build the `COUNT(*)` query counting `NULL` cursor rows excluded from an
/// incremental window (`FR-12`).
pub fn build_null_cursor_count_sql(
    schema: &str,
    table: &str,
    cursor_column: &str,
) -> Result<String, SyncError> {
    let quoted_schema = quote_pg_ident(schema)?;
    let quoted_table = quote_pg_ident(table)?;
    let quoted_cursor = quote_pg_ident(cursor_column)?;
    Ok(format!(
        "SELECT COUNT(*)::bigint FROM {quoted_schema}.{quoted_table} WHERE {quoted_cursor} IS NULL"
    ))
}

/// Build a parameterized incremental window `SELECT` query for `timestamp`,
/// `int64`, or `text` cursors with late-commit lookback and safety lag.
#[allow(clippy::too_many_arguments)]
pub fn build_incremental_window_sql(
    schema: &str,
    table: &str,
    columns: &[MappedColumn],
    primary_key: &[String],
    cursor_column: &str,
    cursor_type: CursorType,
    last_cursor: Option<&str>,
    lookback_seconds: i64,
    safety_lag_seconds: i64,
) -> Result<IncrementalWindowQuery, SyncError> {
    let quoted_schema = quote_pg_ident(schema)?;
    let quoted_table = quote_pg_ident(table)?;
    let quoted_cursor = quote_pg_ident(cursor_column)?;
    let projection = build_select_projection(columns)?;

    if lookback_seconds < 0 {
        return Err(SyncError::Validation(
            "cursorLookbackSeconds must be non-negative".to_string(),
        ));
    }
    if safety_lag_seconds < 0 {
        return Err(SyncError::Validation(
            "cursorSafetyLagSeconds must be non-negative".to_string(),
        ));
    }
    if primary_key.is_empty() {
        return Err(SyncError::Validation(
            "primaryKey must contain at least one column".to_string(),
        ));
    }

    let cursor_col = columns
        .iter()
        .find(|c| c.name == cursor_column)
        .ok_or_else(|| {
            SyncError::Validation(format!(
                "cursor column '{cursor_column}' not found in selected columns"
            ))
        })?;

    let compatible = match cursor_type {
        CursorType::Timestamp => matches!(cursor_col.arrow_type, DataType::Timestamp(_, _)),
        CursorType::Int64 => matches!(
            cursor_col.arrow_type,
            DataType::Int16 | DataType::Int32 | DataType::Int64
        ),
        CursorType::Text => {
            cursor_col.arrow_type == DataType::Utf8
                && !needs_text_cast(cursor_col)
                && !cursor_col.pg_type.eq_ignore_ascii_case("uuid")
        }
    };
    if !compatible {
        return Err(SyncError::Validation(format!(
            "cursor column '{cursor_column}' (type '{}') is incompatible with cursorType '{}'",
            cursor_col.pg_type,
            cursor_type.as_str()
        )));
    }

    let mut predicates = vec![format!("{quoted_cursor} IS NOT NULL")];
    let mut params = Vec::new();

    if let Some(raw_cursor) = last_cursor {
        match cursor_type {
            CursorType::Timestamp => {
                let parsed = DateTime::parse_from_rfc3339(raw_cursor)
                    .map_err(|_| {
                        SyncError::Validation(format!(
                            "invalid timestamp cursor value '{raw_cursor}'"
                        ))
                    })?
                    .with_timezone(&Utc);
                let delta = TimeDelta::try_seconds(lookback_seconds).ok_or_else(|| {
                    SyncError::Validation("cursorLookbackSeconds overflows timestamp".to_string())
                })?;
                let lower = parsed.checked_sub_signed(delta).ok_or_else(|| {
                    SyncError::Validation("cursor lookback underflows timestamp range".to_string())
                })?;
                params.push(CursorParam::Timestamp(lower));
                predicates.push(format!("{quoted_cursor} >= ${}", params.len()));
            }
            CursorType::Int64 => {
                let parsed = raw_cursor.parse::<i64>().map_err(|_| {
                    SyncError::Validation(format!("invalid int64 cursor value '{raw_cursor}'"))
                })?;
                let lower = parsed.saturating_sub(lookback_seconds);
                params.push(CursorParam::Int64(lower));
                predicates.push(format!("{quoted_cursor} >= ${}", params.len()));
            }
            CursorType::Text => {
                params.push(CursorParam::Text(raw_cursor.to_string()));
                predicates.push(format!("{quoted_cursor} >= ${}", params.len()));
            }
        }
    }

    if cursor_type == CursorType::Timestamp && safety_lag_seconds > 0 {
        params.push(CursorParam::Int64(safety_lag_seconds));
        predicates.push(format!(
            "{quoted_cursor} <= (NOW() - (${}::bigint * INTERVAL '1 second'))",
            params.len()
        ));
    }

    let mut order_by = vec![format!("{quoted_cursor} ASC")];
    let mut seen_order = vec![cursor_column];
    for pk in primary_key {
        let quoted_pk = quote_pg_ident(pk)?;
        if !seen_order.contains(&pk.as_str()) {
            seen_order.push(pk.as_str());
            order_by.push(format!("{quoted_pk} ASC"));
        }
    }

    let sql = format!(
        "SELECT {projection} FROM {quoted_schema}.{quoted_table} WHERE {} ORDER BY {}",
        predicates.join(" AND "),
        order_by.join(", ")
    );

    Ok(IncrementalWindowQuery { sql, params })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CursorValue {
    Timestamp(DateTime<Utc>),
    Int64(i64),
    Text(String),
}

impl CursorValue {
    fn parse(cursor_type: CursorType, raw: &str) -> Result<Self, SyncError> {
        match cursor_type {
            CursorType::Timestamp => {
                let dt = DateTime::parse_from_rfc3339(raw)
                    .map_err(|_| {
                        SyncError::Validation(format!("invalid timestamp cursor value '{raw}'"))
                    })?
                    .with_timezone(&Utc);
                Ok(Self::Timestamp(dt))
            }
            CursorType::Int64 => {
                let n = raw.parse::<i64>().map_err(|_| {
                    SyncError::Validation(format!("invalid int64 cursor value '{raw}'"))
                })?;
                Ok(Self::Int64(n))
            }
            CursorType::Text => Ok(Self::Text(raw.to_string())),
        }
    }

    fn is_greater_than(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Timestamp(a), Self::Timestamp(b)) => a > b,
            (Self::Int64(a), Self::Int64(b)) => a > b,
            (Self::Text(a), Self::Text(b)) => a > b,
            _ => false,
        }
    }

    fn to_canonical_string(&self) -> String {
        match self {
            // Preserve microsecond precision so TimestampMicrosecond cursors
            // do not truncate and re-read unnecessary boundary rows.
            Self::Timestamp(dt) => dt.to_rfc3339_opts(SecondsFormat::Micros, true),
            Self::Int64(n) => n.to_string(),
            Self::Text(s) => s.clone(),
        }
    }
}

/// Return `Some(canonical_observed)` only when `observed` is strictly greater
/// than `previous` (or `previous` is `None`); otherwise return `None` so
/// `complete_sync_run` preserves the existing watermark.
pub(crate) fn advance_cursor_if_greater(
    cursor_type: CursorType,
    previous: Option<&str>,
    observed: Option<&str>,
) -> Result<Option<String>, SyncError> {
    let Some(observed_raw) = observed else {
        return Ok(None);
    };
    let obs = CursorValue::parse(cursor_type, observed_raw)?;
    match previous {
        None => Ok(Some(obs.to_canonical_string())),
        Some(prev_raw) => {
            let prev = CursorValue::parse(cursor_type, prev_raw)?;
            if obs.is_greater_than(&prev) {
                Ok(Some(obs.to_canonical_string()))
            } else {
                Ok(None)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PgDecodeKind {
    Bool,
    Int16,
    Int32,
    Int64,
    Float32,
    Float64,
    DecimalText,
    Text,
    Uuid,
    Date,
    Timestamp,
    Timestamptz,
}

impl PgDecodeKind {
    fn for_column(col: &MappedColumn) -> Result<Self, SyncError> {
        let pg_lower = col.pg_type.to_ascii_lowercase();
        match &col.arrow_type {
            DataType::Boolean => Ok(Self::Bool),
            DataType::Int16 => Ok(Self::Int16),
            DataType::Int32 => Ok(Self::Int32),
            DataType::Int64 => Ok(Self::Int64),
            DataType::Float32 => Ok(Self::Float32),
            DataType::Float64 => Ok(Self::Float64),
            DataType::Decimal128(_, _) | DataType::Decimal256(_, _) => Ok(Self::DecimalText),
            DataType::Utf8 if pg_lower == "uuid" => Ok(Self::Uuid),
            DataType::Utf8 => Ok(Self::Text),
            DataType::Date32 => Ok(Self::Date),
            DataType::Timestamp(TimeUnit::Microsecond, Some(_)) => {
                if pg_lower.contains("with time zone") || pg_lower == "timestamptz" {
                    Ok(Self::Timestamptz)
                } else {
                    Ok(Self::Timestamp)
                }
            }
            other => Err(SyncError::Validation(format!(
                "unsupported Arrow type {other:?} for column '{}'",
                col.name
            ))),
        }
    }
}

enum ColumnBuilder {
    Bool(BooleanBuilder),
    Int16(Int16Builder),
    Int32(Int32Builder),
    Int64(Int64Builder),
    Float32(Float32Builder),
    Float64(Float64Builder),
    Decimal128 {
        builder: Decimal128Builder,
        precision: u8,
        scale: i8,
    },
    Decimal256 {
        builder: Decimal256Builder,
        precision: u8,
        scale: i8,
    },
    Utf8(StringBuilder),
    Date32(Date32Builder),
    TimestampMicros(TimestampMicrosecondBuilder),
}

impl ColumnBuilder {
    fn new_for(col: &MappedColumn) -> Result<Self, SyncError> {
        match &col.arrow_type {
            DataType::Boolean => Ok(Self::Bool(BooleanBuilder::new())),
            DataType::Int16 => Ok(Self::Int16(Int16Builder::new())),
            DataType::Int32 => Ok(Self::Int32(Int32Builder::new())),
            DataType::Int64 => Ok(Self::Int64(Int64Builder::new())),
            DataType::Float32 => Ok(Self::Float32(Float32Builder::new())),
            DataType::Float64 => Ok(Self::Float64(Float64Builder::new())),
            DataType::Decimal128(precision, scale) => {
                let builder = Decimal128Builder::new()
                    .with_precision_and_scale(*precision, *scale)
                    .map_err(|e| {
                        SyncError::Validation(format!(
                            "invalid Decimal128({precision}, {scale}) for '{}': {e}",
                            col.name
                        ))
                    })?;
                Ok(Self::Decimal128 {
                    builder,
                    precision: *precision,
                    scale: *scale,
                })
            }
            DataType::Decimal256(precision, scale) => {
                let builder = Decimal256Builder::new()
                    .with_precision_and_scale(*precision, *scale)
                    .map_err(|e| {
                        SyncError::Validation(format!(
                            "invalid Decimal256({precision}, {scale}) for '{}': {e}",
                            col.name
                        ))
                    })?;
                Ok(Self::Decimal256 {
                    builder,
                    precision: *precision,
                    scale: *scale,
                })
            }
            DataType::Utf8 => Ok(Self::Utf8(StringBuilder::new())),
            DataType::Date32 => Ok(Self::Date32(Date32Builder::new())),
            DataType::Timestamp(TimeUnit::Microsecond, Some(tz)) => Ok(Self::TimestampMicros(
                TimestampMicrosecondBuilder::new().with_timezone(tz.clone()),
            )),
            other => Err(SyncError::Validation(format!(
                "unsupported Arrow type {other:?} for column '{}'",
                col.name
            ))),
        }
    }

    fn append_null(&mut self) {
        match self {
            Self::Bool(b) => b.append_null(),
            Self::Int16(b) => b.append_null(),
            Self::Int32(b) => b.append_null(),
            Self::Int64(b) => b.append_null(),
            Self::Float32(b) => b.append_null(),
            Self::Float64(b) => b.append_null(),
            Self::Decimal128 { builder, .. } => builder.append_null(),
            Self::Decimal256 { builder, .. } => builder.append_null(),
            Self::Utf8(b) => b.append_null(),
            Self::Date32(b) => b.append_null(),
            Self::TimestampMicros(b) => b.append_null(),
        }
    }

    fn finish_and_reset(&mut self, col: &MappedColumn) -> Result<ArrayRef, SyncError> {
        let array: ArrayRef = match self {
            Self::Bool(b) => Arc::new(b.finish()),
            Self::Int16(b) => Arc::new(b.finish()),
            Self::Int32(b) => Arc::new(b.finish()),
            Self::Int64(b) => Arc::new(b.finish()),
            Self::Float32(b) => Arc::new(b.finish()),
            Self::Float64(b) => Arc::new(b.finish()),
            Self::Decimal128 { builder, .. } => Arc::new(builder.finish()),
            Self::Decimal256 { builder, .. } => Arc::new(builder.finish()),
            Self::Utf8(b) => Arc::new(b.finish()),
            Self::Date32(b) => Arc::new(b.finish()),
            Self::TimestampMicros(b) => Arc::new(b.finish()),
        };
        *self = Self::new_for(col)?;
        Ok(array)
    }
}

/// Normalize decimal text into `(is_negative, scaled_digits)` aligned to
/// `precision` and non-negative `scale` without floating-point rounding.
fn normalize_decimal_digits(
    raw: &str,
    precision: u8,
    scale: i8,
) -> Result<(bool, String), SyncError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SyncError::Upstream("empty decimal text".to_string()));
    }
    if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "nan" | "infinity" | "-infinity" | "+infinity" | "inf" | "-inf" | "+inf"
    ) {
        return Err(SyncError::Upstream(format!(
            "cannot convert non-finite numeric value '{trimmed}' to Decimal({precision}, {scale})"
        )));
    }
    if scale < 0 || precision == 0 {
        return Err(SyncError::Validation(format!(
            "invalid Decimal({precision}, {scale})"
        )));
    }

    let (negative, unsigned) = if let Some(rest) = trimmed.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        (false, rest)
    } else {
        (false, trimmed)
    };

    let (int_part, frac_part) = match unsigned.split_once('.') {
        Some((i, f)) => {
            if f.contains('.') {
                return Err(SyncError::Upstream(format!(
                    "invalid decimal text '{trimmed}'"
                )));
            }
            (i, f)
        }
        None => (unsigned, ""),
    };

    if int_part.is_empty() && frac_part.is_empty() {
        return Err(SyncError::Upstream(format!(
            "invalid decimal text '{trimmed}'"
        )));
    }
    if !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(SyncError::Upstream(format!(
            "invalid decimal text '{trimmed}'"
        )));
    }

    let target_scale = scale as usize;
    let mut scaled = String::with_capacity(int_part.len() + target_scale);
    scaled.push_str(int_part);

    if frac_part.len() <= target_scale {
        scaled.push_str(frac_part);
        for _ in 0..(target_scale - frac_part.len()) {
            scaled.push('0');
        }
    } else {
        let (keep, extra) = frac_part.split_at(target_scale);
        if !extra.bytes().all(|b| b == b'0') {
            return Err(SyncError::Upstream(format!(
                "numeric value '{trimmed}' has more fractional digits than Decimal({precision}, {scale})"
            )));
        }
        scaled.push_str(keep);
    }

    let stripped = scaled.trim_start_matches('0');
    if stripped.is_empty() {
        return Ok((false, "0".to_string()));
    }
    if stripped.len() > precision as usize {
        return Err(SyncError::Upstream(format!(
            "numeric value '{trimmed}' exceeds precision of Decimal({precision}, {scale})"
        )));
    }

    Ok((negative, stripped.to_string()))
}

fn parse_decimal_i128(raw: &str, precision: u8, scale: i8) -> Result<i128, SyncError> {
    let (negative, digits) = normalize_decimal_digits(raw, precision, scale)?;
    let mut acc: i128 = 0;
    for b in digits.bytes() {
        acc = acc
            .checked_mul(10)
            .and_then(|v| v.checked_add((b - b'0') as i128))
            .ok_or_else(|| {
                SyncError::Upstream(format!(
                    "numeric value '{raw}' overflows Decimal128({precision}, {scale})"
                ))
            })?;
    }
    if negative {
        acc.checked_neg().ok_or_else(|| {
            SyncError::Upstream(format!(
                "numeric value '{raw}' overflows Decimal128({precision}, {scale})"
            ))
        })
    } else {
        Ok(acc)
    }
}

fn parse_decimal_i256(raw: &str, precision: u8, scale: i8) -> Result<i256, SyncError> {
    let (negative, digits) = normalize_decimal_digits(raw, precision, scale)?;
    let ten = i256::from_i128(10);
    let mut acc = i256::ZERO;
    for b in digits.bytes() {
        acc = acc
            .checked_mul(ten)
            .and_then(|v| v.checked_add(i256::from_i128((b - b'0') as i128)))
            .ok_or_else(|| {
                SyncError::Upstream(format!(
                    "numeric value '{raw}' overflows Decimal256({precision}, {scale})"
                ))
            })?;
    }
    if negative {
        acc.checked_neg().ok_or_else(|| {
            SyncError::Upstream(format!(
                "numeric value '{raw}' overflows Decimal256({precision}, {scale})"
            ))
        })
    } else {
        Ok(acc)
    }
}

fn date_to_days_since_epoch(date: NaiveDate) -> Result<i32, SyncError> {
    date.num_days_from_ce()
        .checked_sub(UNIX_EPOCH_CE_DAYS)
        .ok_or_else(|| SyncError::Upstream(format!("date '{date}' out of Arrow Date32 range")))
}

fn decode_pg_cell(
    row: &PgRow,
    idx: usize,
    kind: PgDecodeKind,
    secret: &str,
) -> Result<PgValue, SyncError> {
    let map_err = |e: sqlx::Error| map_engine_error(map_pg_error(e, secret));
    match kind {
        PgDecodeKind::Bool => Ok(row
            .try_get::<Option<bool>, _>(idx)
            .map_err(map_err)?
            .map_or(PgValue::Null, PgValue::Bool)),
        PgDecodeKind::Int16 => Ok(row
            .try_get::<Option<i16>, _>(idx)
            .map_err(map_err)?
            .map_or(PgValue::Null, PgValue::Int16)),
        PgDecodeKind::Int32 => Ok(row
            .try_get::<Option<i32>, _>(idx)
            .map_err(map_err)?
            .map_or(PgValue::Null, PgValue::Int32)),
        PgDecodeKind::Int64 => Ok(row
            .try_get::<Option<i64>, _>(idx)
            .map_err(map_err)?
            .map_or(PgValue::Null, PgValue::Int64)),
        PgDecodeKind::Float32 => Ok(row
            .try_get::<Option<f32>, _>(idx)
            .map_err(map_err)?
            .map_or(PgValue::Null, PgValue::Float32)),
        PgDecodeKind::Float64 => Ok(row
            .try_get::<Option<f64>, _>(idx)
            .map_err(map_err)?
            .map_or(PgValue::Null, PgValue::Float64)),
        PgDecodeKind::DecimalText => Ok(row
            .try_get::<Option<String>, _>(idx)
            .map_err(map_err)?
            .map_or(PgValue::Null, PgValue::DecimalText)),
        PgDecodeKind::Text => Ok(row
            .try_get::<Option<String>, _>(idx)
            .map_err(map_err)?
            .map_or(PgValue::Null, PgValue::Text)),
        PgDecodeKind::Uuid => Ok(row
            .try_get::<Option<Uuid>, _>(idx)
            .map_err(map_err)?
            .map_or(PgValue::Null, |u| PgValue::Text(u.to_string()))),
        PgDecodeKind::Date => Ok(row
            .try_get::<Option<NaiveDate>, _>(idx)
            .map_err(map_err)?
            .map_or(PgValue::Null, PgValue::Date)),
        PgDecodeKind::Timestamp => Ok(row
            .try_get::<Option<NaiveDateTime>, _>(idx)
            .map_err(map_err)?
            .map_or(PgValue::Null, PgValue::Timestamp)),
        PgDecodeKind::Timestamptz => Ok(row
            .try_get::<Option<DateTime<Utc>>, _>(idx)
            .map_err(map_err)?
            .map_or(PgValue::Null, PgValue::Timestamptz)),
    }
}

/// Bounded streaming Arrow `RecordBatch` builder for PostgreSQL rows.
///
/// Accumulates rows into typed Arrow `ArrayBuilder`s until the caller calls
/// [`Self::flush`], resetting the builders after each emitted batch so peak
/// memory remains `O(batch_size)` (`NFR-3`).
pub struct PgBatchBuilder {
    columns: Vec<MappedColumn>,
    decode_kinds: Vec<PgDecodeKind>,
    builders: Vec<ColumnBuilder>,
    schema: SchemaRef,
    version_val: u64,
    row_count: usize,
    cursor_spec: Option<(usize, CursorType)>,
    max_cursor: Option<CursorValue>,
}

impl PgBatchBuilder {
    pub fn new(
        columns: &[MappedColumn],
        run_seq: i64,
        cursor_column: Option<(&str, CursorType)>,
    ) -> Result<Self, SyncError> {
        if columns.is_empty() {
            return Err(SyncError::Validation(
                "at least one column is required to build Arrow batches".to_string(),
            ));
        }
        if run_seq < 0 {
            return Err(SyncError::Validation(
                "run_seq must be non-negative".to_string(),
            ));
        }

        let mut fields = Vec::with_capacity(columns.len() + 2);
        let mut builders = Vec::with_capacity(columns.len());
        let mut decode_kinds = Vec::with_capacity(columns.len());
        for col in columns {
            fields.push(Field::new(&col.name, col.arrow_type.clone(), col.nullable));
            builders.push(ColumnBuilder::new_for(col)?);
            decode_kinds.push(PgDecodeKind::for_column(col)?);
        }
        fields.push(Field::new(SYSTEM_VERSION_COL, DataType::UInt64, false));
        fields.push(Field::new(SYSTEM_IS_DELETED_COL, DataType::UInt8, false));

        let cursor_spec = match cursor_column {
            None => None,
            Some((name, cursor_type)) => {
                let idx = columns.iter().position(|c| c.name == name).ok_or_else(|| {
                    SyncError::Validation(format!(
                        "cursor column '{name}' not found in selected columns"
                    ))
                })?;
                Some((idx, cursor_type))
            }
        };

        Ok(Self {
            columns: columns.to_vec(),
            decode_kinds,
            builders,
            schema: Arc::new(Schema::new(fields)),
            version_val: run_seq as u64,
            row_count: 0,
            cursor_spec,
            max_cursor: None,
        })
    }

    pub fn len(&self) -> usize {
        self.row_count
    }

    pub fn is_empty(&self) -> bool {
        self.row_count == 0
    }

    fn record_cursor_if_needed(&mut self, col_idx: usize, value: &PgValue) {
        let Some((_, cursor_type)) = self.cursor_spec.filter(|(idx, _)| *idx == col_idx) else {
            return;
        };

        let candidate = match (cursor_type, value) {
            (CursorType::Timestamp, PgValue::Timestamptz(dt)) => Some(CursorValue::Timestamp(*dt)),
            (CursorType::Timestamp, PgValue::Timestamp(dt)) => {
                Some(CursorValue::Timestamp(dt.and_utc()))
            }
            (CursorType::Int64, PgValue::Int64(n)) => Some(CursorValue::Int64(*n)),
            (CursorType::Int64, PgValue::Int32(n)) => Some(CursorValue::Int64(i64::from(*n))),
            (CursorType::Int64, PgValue::Int16(n)) => Some(CursorValue::Int64(i64::from(*n))),
            (CursorType::Text, PgValue::Text(s)) => Some(CursorValue::Text(s.clone())),
            _ => None,
        };

        if let Some(cand) = candidate {
            let should_replace = match &self.max_cursor {
                None => true,
                Some(existing) => cand.is_greater_than(existing),
            };
            if should_replace {
                self.max_cursor = Some(cand);
            }
        }
    }

    fn append_cell(&mut self, col_idx: usize, value: PgValue) -> Result<(), SyncError> {
        if matches!(value, PgValue::Null) {
            if !self.columns[col_idx].nullable {
                return Err(SyncError::Upstream(format!(
                    "unexpected NULL in non-nullable column '{}'",
                    self.columns[col_idx].name
                )));
            }
            self.builders[col_idx].append_null();
            return Ok(());
        }

        self.record_cursor_if_needed(col_idx, &value);

        match (&mut self.builders[col_idx], value) {
            (ColumnBuilder::Bool(b), PgValue::Bool(v)) => b.append_value(v),
            (ColumnBuilder::Int16(b), PgValue::Int16(v)) => b.append_value(v),
            (ColumnBuilder::Int32(b), PgValue::Int32(v)) => b.append_value(v),
            (ColumnBuilder::Int64(b), PgValue::Int64(v)) => b.append_value(v),
            (ColumnBuilder::Float32(b), PgValue::Float32(v)) => b.append_value(v),
            (ColumnBuilder::Float64(b), PgValue::Float64(v)) => b.append_value(v),
            (
                ColumnBuilder::Decimal128 {
                    builder,
                    precision,
                    scale,
                },
                PgValue::DecimalText(s) | PgValue::Text(s),
            ) => {
                let val = parse_decimal_i128(&s, *precision, *scale)?;
                builder.append_value(val);
            }
            (
                ColumnBuilder::Decimal256 {
                    builder,
                    precision,
                    scale,
                },
                PgValue::DecimalText(s) | PgValue::Text(s),
            ) => {
                let val = parse_decimal_i256(&s, *precision, *scale)?;
                builder.append_value(val);
            }
            (ColumnBuilder::Utf8(b), PgValue::Text(s) | PgValue::DecimalText(s)) => {
                b.append_value(s);
            }
            (ColumnBuilder::Date32(b), PgValue::Date(d)) => {
                b.append_value(date_to_days_since_epoch(d)?);
            }
            (ColumnBuilder::TimestampMicros(b), PgValue::Timestamptz(dt)) => {
                b.append_value(dt.timestamp_micros());
            }
            (ColumnBuilder::TimestampMicros(b), PgValue::Timestamp(dt)) => {
                b.append_value(dt.and_utc().timestamp_micros());
            }
            (_, other) => {
                return Err(SyncError::Upstream(format!(
                    "mismatched PostgreSQL value {other:?} for column '{}'",
                    self.columns[col_idx].name
                )));
            }
        }
        Ok(())
    }

    /// Append one decoded row into the bounded Arrow builders.
    pub fn append_row(&mut self, values: &[PgValue]) -> Result<(), SyncError> {
        if values.len() != self.columns.len() {
            return Err(SyncError::Validation(format!(
                "expected {} column values, got {}",
                self.columns.len(),
                values.len()
            )));
        }
        for (idx, value) in values.iter().enumerate() {
            self.append_cell(idx, value.clone())?;
        }
        self.row_count += 1;
        Ok(())
    }

    /// Decode a live `PgRow` directly into the Arrow builders with zero
    /// per-row `Vec` allocation (`NFR-3`).
    pub fn append_pg_row(&mut self, row: &PgRow, secret: &str) -> Result<(), SyncError> {
        if row.len() != self.columns.len() {
            return Err(SyncError::Upstream(format!(
                "expected {} PostgreSQL columns in result row, got {}",
                self.columns.len(),
                row.len()
            )));
        }
        for idx in 0..self.columns.len() {
            let value = decode_pg_cell(row, idx, self.decode_kinds[idx], secret)?;
            self.append_cell(idx, value)?;
        }
        self.row_count += 1;
        Ok(())
    }

    /// Finish the current batch, append `_calma_version` and `_calma_is_deleted`,
    /// and reset fresh builders for the next chunk.
    pub fn flush(&mut self) -> Result<Option<RecordBatch>, SyncError> {
        if self.row_count == 0 {
            return Ok(None);
        }
        let count = self.row_count;
        let mut arrays = Vec::with_capacity(self.builders.len() + 2);
        for (builder, col) in self.builders.iter_mut().zip(self.columns.iter()) {
            arrays.push(builder.finish_and_reset(col)?);
        }
        arrays.push(Arc::new(UInt64Array::from(vec![self.version_val; count])));
        arrays.push(Arc::new(UInt8Array::from(vec![0u8; count])));
        self.row_count = 0;

        let batch = RecordBatch::try_new(self.schema.clone(), arrays)
            .map_err(|e| SyncError::Upstream(format!("failed to assemble Arrow batch: {e}")))?;
        Ok(Some(batch))
    }

    /// Return the canonical string of the largest non-null cursor value seen
    /// across all rows and flushed batches in this stream.
    pub fn max_cursor_string(&self) -> Option<String> {
        self.max_cursor
            .as_ref()
            .map(CursorValue::to_canonical_string)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{SYSTEM_IS_DELETED_COL, SYSTEM_VERSION_COL};
    use arrow::array::{
        Array, BooleanArray, Date32Array, Decimal128Array, Decimal256Array, Float32Array,
        Float64Array, Int16Array, Int32Array, Int64Array, StringArray, TimestampMicrosecondArray,
        UInt64Array, UInt8Array,
    };
    use arrow::datatypes::{DataType, TimeUnit};
    use chrono::TimeZone;

    fn mapped_col(
        name: &str,
        pg_type: &str,
        arrow_type: DataType,
        clickhouse_type: &str,
        nullable: bool,
        is_unconstrained_numeric: bool,
    ) -> MappedColumn {
        MappedColumn {
            name: name.to_string(),
            pg_type: pg_type.to_string(),
            arrow_type,
            clickhouse_type: clickhouse_type.to_string(),
            nullable,
            has_default: false,
            is_unconstrained_numeric,
        }
    }

    fn sample_window_columns() -> Vec<MappedColumn> {
        vec![
            mapped_col("id", "bigint", DataType::Int64, "Int64", false, false),
            mapped_col(
                "price",
                "numeric(10,2)",
                DataType::Decimal128(10, 2),
                "Decimal(10, 2)",
                false,
                false,
            ),
            mapped_col(
                "updated_at",
                "timestamp with time zone",
                DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
                "DateTime64(6, 'UTC')",
                true,
                false,
            ),
            mapped_col(
                "seq",
                "bigint",
                DataType::Int64,
                "Nullable(Int64)",
                true,
                false,
            ),
            mapped_col(
                "cursor_key",
                "text",
                DataType::Utf8,
                "Nullable(String)",
                true,
                false,
            ),
            mapped_col("payload", "jsonb", DataType::Utf8, "String", false, false),
        ]
    }

    #[test]
    fn full_snapshot_sql_casts_numeric_and_json_and_validates_identifiers() {
        let cols = sample_window_columns();
        let sql = build_full_snapshot_sql("public", "orders", &cols).expect("snapshot sql");
        assert_eq!(
            sql,
            r#"SELECT "id", "price"::text AS "price", "updated_at", "seq", "cursor_key", "payload"::text AS "payload" FROM "public"."orders""#
        );
        assert!(matches!(
            build_full_snapshot_sql("public; DROP TABLE x", "orders", &cols),
            Err(SyncError::Validation(_))
        ));
        assert!(matches!(
            build_full_snapshot_sql("public", "orders", &[]),
            Err(SyncError::Validation(_))
        ));
    }

    #[test]
    fn incremental_window_sql_initial_and_null_cursor_count() {
        let cols = sample_window_columns();
        let query = build_incremental_window_sql(
            "public",
            "orders",
            &cols,
            &["id".to_string()],
            "updated_at",
            CursorType::Timestamp,
            None,
            300,
            10,
        )
        .expect("initial timestamp window query");

        assert!(
            query.sql.contains(r#""price"::text AS "price""#),
            "numeric must be cast to text: {}",
            query.sql
        );
        assert!(
            query.sql.contains(r#""payload"::text AS "payload""#),
            "jsonb must be cast to text: {}",
            query.sql
        );
        assert!(
            query.sql.contains(r#"FROM "public"."orders""#),
            "{}",
            query.sql
        );
        assert!(
            query.sql.contains(r#"WHERE "updated_at" IS NOT NULL"#),
            "{}",
            query.sql
        );
        assert!(
            query
                .sql
                .contains(r#"AND "updated_at" <= (NOW() - ($1::bigint * INTERVAL '1 second'))"#),
            "{}",
            query.sql
        );
        assert!(
            query.sql.contains(r#"ORDER BY "updated_at" ASC, "id" ASC"#),
            "{}",
            query.sql
        );
        assert_eq!(query.params, vec![CursorParam::Int64(10)]);

        let null_sql = build_null_cursor_count_sql("public", "orders", "updated_at")
            .expect("null cursor count sql");
        assert_eq!(
            null_sql,
            r#"SELECT COUNT(*)::bigint FROM "public"."orders" WHERE "updated_at" IS NULL"#
        );
    }

    #[test]
    fn incremental_window_sql_timestamp_int64_and_text_lookback() {
        let cols = sample_window_columns();

        // Subsequent timestamp run with lookback = 300s and safety_lag = 10s.
        let ts_query = build_incremental_window_sql(
            "public",
            "orders",
            &cols,
            &["id".to_string()],
            "updated_at",
            CursorType::Timestamp,
            Some("2026-12-21T10:00:00.123456Z"),
            300,
            10,
        )
        .expect("timestamp window query");

        let expected_lower = Utc
            .with_ymd_and_hms(2026, 12, 21, 9, 55, 0)
            .single()
            .unwrap()
            + chrono::Duration::microseconds(123_456);
        assert!(
            ts_query.sql.contains(r#"WHERE "updated_at" IS NOT NULL"#),
            "{}",
            ts_query.sql
        );
        assert!(
            ts_query.sql.contains(r#"AND "updated_at" >= $1"#),
            "{}",
            ts_query.sql
        );
        assert!(
            ts_query
                .sql
                .contains(r#"AND "updated_at" <= (NOW() - ($2::bigint * INTERVAL '1 second'))"#),
            "{}",
            ts_query.sql
        );
        assert!(
            ts_query
                .sql
                .contains(r#"ORDER BY "updated_at" ASC, "id" ASC"#),
            "{}",
            ts_query.sql
        );
        assert_eq!(
            ts_query.params,
            vec![
                CursorParam::Timestamp(expected_lower),
                CursorParam::Int64(10)
            ]
        );

        // Int64 run with lookback = 5.
        let i64_query = build_incremental_window_sql(
            "public",
            "orders",
            &cols,
            &["id".to_string(), "seq".to_string()],
            "seq",
            CursorType::Int64,
            Some("100"),
            5,
            0,
        )
        .expect("int64 window query");
        assert!(
            i64_query
                .sql
                .contains(r#"WHERE "seq" IS NOT NULL AND "seq" >= $1"#),
            "{}",
            i64_query.sql
        );
        assert!(
            i64_query.sql.ends_with(r#"ORDER BY "seq" ASC, "id" ASC"#),
            "should deduplicate cursor col from ORDER BY: {}",
            i64_query.sql
        );
        assert_eq!(i64_query.params, vec![CursorParam::Int64(95)]);

        // Text run with parameterized cursor (no SQL interpolation of user cursor value).
        let text_query = build_incremental_window_sql(
            "public",
            "orders",
            &cols,
            &["id".to_string()],
            "cursor_key",
            CursorType::Text,
            Some("k' OR 1=1 --"),
            300,
            10,
        )
        .expect("text window query");
        assert!(
            text_query
                .sql
                .contains(r#"WHERE "cursor_key" IS NOT NULL AND "cursor_key" >= $1"#),
            "{}",
            text_query.sql
        );
        assert!(!text_query.sql.contains("OR 1=1"), "{}", text_query.sql);
        assert!(
            text_query
                .sql
                .ends_with(r#"ORDER BY "cursor_key" ASC, "id" ASC"#),
            "{}",
            text_query.sql
        );
        assert_eq!(
            text_query.params,
            vec![CursorParam::Text("k' OR 1=1 --".to_string())]
        );
    }

    #[test]
    fn incremental_window_sql_rejects_injection_and_invalid_inputs() {
        let cols = sample_window_columns();
        for (schema, table, cursor) in [
            ("public; DROP TABLE x", "orders", "updated_at"),
            ("public", "orders\"x", "updated_at"),
            ("public", "orders", "updated_at; DROP TABLE x"),
            ("public", "orders", "missing_col"),
            ("public", "orders", "payload"), // jsonb not valid cursor
        ] {
            assert!(
                matches!(
                    build_incremental_window_sql(
                        schema,
                        table,
                        &cols,
                        &["id".to_string()],
                        cursor,
                        CursorType::Text,
                        None,
                        0,
                        0,
                    ),
                    Err(SyncError::Validation(_))
                ),
                "expected validation error for ({schema:?}, {table:?}, {cursor:?})"
            );
        }

        assert!(matches!(
            build_incremental_window_sql(
                "public",
                "orders",
                &cols,
                &["id".to_string()],
                "updated_at",
                CursorType::Timestamp,
                Some("not-a-timestamp"),
                0,
                0,
            ),
            Err(SyncError::Validation(_))
        ));

        assert!(matches!(
            build_incremental_window_sql(
                "public",
                "orders",
                &cols,
                &["id".to_string()],
                "seq",
                CursorType::Int64,
                Some("42"),
                -1,
                0,
            ),
            Err(SyncError::Validation(_))
        ));

        assert!(matches!(
            build_null_cursor_count_sql("public", "orders; DROP TABLE x", "updated_at"),
            Err(SyncError::Validation(_))
        ));
    }

    #[test]
    fn parse_decimal_handles_exact_scales_negative_zero_and_rejects_loss() {
        assert_eq!(parse_decimal_i128("-0.00", 10, 2).unwrap(), 0);
        assert_eq!(parse_decimal_i128("12.3400", 10, 2).unwrap(), 1234);
        assert_eq!(parse_decimal_i128("+42", 10, 2).unwrap(), 4200);
        assert!(parse_decimal_i128("NaN", 10, 2).is_err());
        assert!(parse_decimal_i128("Infinity", 10, 2).is_err());
        assert!(parse_decimal_i128("12.345", 10, 2).is_err());
        assert!(parse_decimal_i128("123456789.01", 10, 2).is_err());

        let neg_d256 =
            parse_decimal_i256("-1234567890123456789012345678901234567890.1234", 50, 4).unwrap();
        let pos_d256 =
            parse_decimal_i256("1234567890123456789012345678901234567890.1234", 50, 4).unwrap();
        assert_eq!(neg_d256, pos_d256.checked_neg().unwrap());
    }

    #[test]
    fn pg_batch_builder_converts_all_core_types_nulls_and_tracks_max_cursor() {
        let cols = vec![
            mapped_col(
                "flag",
                "boolean",
                DataType::Boolean,
                "Nullable(Bool)",
                true,
                false,
            ),
            mapped_col(
                "i16",
                "smallint",
                DataType::Int16,
                "Nullable(Int16)",
                true,
                false,
            ),
            mapped_col(
                "i32",
                "integer",
                DataType::Int32,
                "Nullable(Int32)",
                true,
                false,
            ),
            mapped_col("i64", "bigint", DataType::Int64, "Int64", false, false),
            mapped_col(
                "f32",
                "real",
                DataType::Float32,
                "Nullable(Float32)",
                true,
                false,
            ),
            mapped_col(
                "f64",
                "double precision",
                DataType::Float64,
                "Nullable(Float64)",
                true,
                false,
            ),
            mapped_col(
                "dec128",
                "numeric(10,2)",
                DataType::Decimal128(10, 2),
                "Nullable(Decimal(10, 2))",
                true,
                false,
            ),
            mapped_col(
                "dec256",
                "numeric(50,4)",
                DataType::Decimal256(50, 4),
                "Nullable(Decimal(50, 4))",
                true,
                false,
            ),
            mapped_col(
                "raw_num",
                "numeric",
                DataType::Utf8,
                "Nullable(String)",
                true,
                true,
            ),
            mapped_col(
                "uid",
                "uuid",
                DataType::Utf8,
                "Nullable(String)",
                true,
                false,
            ),
            mapped_col(
                "payload",
                "jsonb",
                DataType::Utf8,
                "Nullable(String)",
                true,
                false,
            ),
            mapped_col(
                "dt",
                "date",
                DataType::Date32,
                "Nullable(Date32)",
                true,
                false,
            ),
            mapped_col(
                "tstz",
                "timestamp with time zone",
                DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
                "Nullable(DateTime64(6, 'UTC'))",
                true,
                false,
            ),
        ];

        let mut builder = PgBatchBuilder::new(&cols, 7, Some(("tstz", CursorType::Timestamp)))
            .expect("batch builder");
        let ts1 = Utc
            .with_ymd_and_hms(2026, 12, 21, 10, 0, 0)
            .single()
            .unwrap()
            + chrono::Duration::microseconds(123_456);
        let ts2 = Utc
            .with_ymd_and_hms(2026, 12, 21, 10, 5, 0)
            .single()
            .unwrap()
            + chrono::Duration::microseconds(654_321);
        let date1 = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();

        builder
            .append_row(&[
                PgValue::Bool(true),
                PgValue::Int16(12),
                PgValue::Int32(345),
                PgValue::Int64(1),
                PgValue::Float32(1.5),
                PgValue::Float64(2.25),
                PgValue::DecimalText("-12345.67".to_string()),
                PgValue::DecimalText("1234567890123456789012345678901234567890.1234".to_string()),
                PgValue::DecimalText("99999999999999999999999999999999999999999.0001".to_string()),
                PgValue::Text("550e8400-e29b-41d4-a716-446655440000".to_string()),
                PgValue::Text(r#"{"a":1}"#.to_string()),
                PgValue::Date(date1),
                PgValue::Timestamptz(ts1),
            ])
            .expect("append row 1");

        // Flush mid-stream to confirm max_cursor survives across batches.
        let batch1 = builder
            .flush()
            .expect("flush 1")
            .expect("non-empty batch 1");
        assert!(builder.is_empty());
        assert_eq!(batch1.num_rows(), 1);
        assert_eq!(batch1.num_columns(), cols.len() + 2);

        let schema = batch1.schema();
        assert_eq!(schema.field(cols.len()).name(), SYSTEM_VERSION_COL);
        assert_eq!(schema.field(cols.len() + 1).name(), SYSTEM_IS_DELETED_COL);
        assert_eq!(
            schema.field(12).data_type(),
            &DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into()))
        );

        assert!(batch1
            .column(0)
            .as_any()
            .downcast_ref::<BooleanArray>()
            .unwrap()
            .value(0));
        assert_eq!(
            batch1
                .column(1)
                .as_any()
                .downcast_ref::<Int16Array>()
                .unwrap()
                .value(0),
            12
        );
        assert_eq!(
            batch1
                .column(2)
                .as_any()
                .downcast_ref::<Int32Array>()
                .unwrap()
                .value(0),
            345
        );
        assert_eq!(
            batch1
                .column(3)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap()
                .value(0),
            1
        );
        assert_eq!(
            batch1
                .column(4)
                .as_any()
                .downcast_ref::<Float32Array>()
                .unwrap()
                .value(0),
            1.5
        );
        assert_eq!(
            batch1
                .column(5)
                .as_any()
                .downcast_ref::<Float64Array>()
                .unwrap()
                .value(0),
            2.25
        );
        assert_eq!(
            batch1
                .column(6)
                .as_any()
                .downcast_ref::<Decimal128Array>()
                .unwrap()
                .value(0),
            -1_234_567i128
        );
        let expected_d256 =
            parse_decimal_i256("1234567890123456789012345678901234567890.1234", 50, 4).unwrap();
        assert_eq!(
            batch1
                .column(7)
                .as_any()
                .downcast_ref::<Decimal256Array>()
                .unwrap()
                .value(0),
            expected_d256
        );
        assert_eq!(
            batch1
                .column(8)
                .as_any()
                .downcast_ref::<StringArray>()
                .unwrap()
                .value(0),
            "99999999999999999999999999999999999999999.0001"
        );
        assert_eq!(
            batch1
                .column(9)
                .as_any()
                .downcast_ref::<StringArray>()
                .unwrap()
                .value(0),
            "550e8400-e29b-41d4-a716-446655440000"
        );
        assert_eq!(
            batch1
                .column(10)
                .as_any()
                .downcast_ref::<StringArray>()
                .unwrap()
                .value(0),
            r#"{"a":1}"#
        );
        let expected_days =
            (date1 - NaiveDate::from_ymd_opt(1970, 1, 1).unwrap()).num_days() as i32;
        assert_eq!(
            batch1
                .column(11)
                .as_any()
                .downcast_ref::<Date32Array>()
                .unwrap()
                .value(0),
            expected_days
        );
        assert_eq!(
            batch1
                .column(12)
                .as_any()
                .downcast_ref::<TimestampMicrosecondArray>()
                .unwrap()
                .value(0),
            ts1.timestamp_micros()
        );
        assert_eq!(
            batch1
                .column(13)
                .as_any()
                .downcast_ref::<UInt64Array>()
                .unwrap()
                .value(0),
            7
        );
        assert_eq!(
            batch1
                .column(14)
                .as_any()
                .downcast_ref::<UInt8Array>()
                .unwrap()
                .value(0),
            0
        );

        // Append a row with NULLs (must not clear max_cursor), then a newer timestamp row.
        builder
            .append_row(&[
                PgValue::Null,
                PgValue::Null,
                PgValue::Null,
                PgValue::Int64(2),
                PgValue::Null,
                PgValue::Null,
                PgValue::Null,
                PgValue::Null,
                PgValue::Null,
                PgValue::Null,
                PgValue::Null,
                PgValue::Null,
                PgValue::Null,
            ])
            .expect("append null row");
        builder
            .append_row(&[
                PgValue::Bool(false),
                PgValue::Null,
                PgValue::Null,
                PgValue::Int64(3),
                PgValue::Null,
                PgValue::Null,
                PgValue::DecimalText("42".to_string()),
                PgValue::Null,
                PgValue::Null,
                PgValue::Null,
                PgValue::Null,
                PgValue::Null,
                PgValue::Timestamptz(ts2),
            ])
            .expect("append row 3");

        let batch2 = builder
            .flush()
            .expect("flush 2")
            .expect("non-empty batch 2");
        assert_eq!(batch2.num_rows(), 2);
        assert!(batch2.column(0).is_null(0));
        assert!(batch2.column(6).is_null(0));
        assert_eq!(
            batch2
                .column(6)
                .as_any()
                .downcast_ref::<Decimal128Array>()
                .unwrap()
                .value(1),
            4200i128
        );
        assert!(batch2.column(12).is_null(0));
        assert_eq!(
            batch2
                .column(13)
                .as_any()
                .downcast_ref::<UInt64Array>()
                .unwrap()
                .values(),
            &[7, 7]
        );
        assert_eq!(
            batch2
                .column(14)
                .as_any()
                .downcast_ref::<UInt8Array>()
                .unwrap()
                .values(),
            &[0, 0]
        );
        assert!(builder.flush().expect("empty flush").is_none());
        assert_eq!(
            builder.max_cursor_string().as_deref(),
            Some("2026-12-21T10:05:00.654321Z")
        );
    }

    #[test]
    fn pg_batch_builder_tracks_int64_numerically_and_rejects_null_on_not_null() {
        let cols = vec![mapped_col(
            "seq",
            "bigint",
            DataType::Int64,
            "Int64",
            false,
            false,
        )];
        let mut builder =
            PgBatchBuilder::new(&cols, 1, Some(("seq", CursorType::Int64))).expect("int64 builder");

        builder.append_row(&[PgValue::Int64(10)]).expect("10");
        builder.append_row(&[PgValue::Int64(2)]).expect("2");
        assert_eq!(builder.max_cursor_string().as_deref(), Some("10"));

        let err = builder
            .append_row(&[PgValue::Null])
            .expect_err("null on non-nullable must fail");
        assert!(matches!(err, SyncError::Upstream(_)));
    }

    #[test]
    fn decode_kind_distinguishes_precision_qualified_timestamp_and_timestamptz() {
        let naive_prec = mapped_col(
            "created_at",
            "timestamp(3) without time zone",
            DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
            "DateTime64(6, 'UTC')",
            false,
            false,
        );
        let tz_prec = mapped_col(
            "updated_at",
            "timestamp(6) with time zone",
            DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
            "DateTime64(6, 'UTC')",
            false,
            false,
        );
        let naive_plain = mapped_col(
            "event_at",
            "timestamp",
            DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
            "DateTime64(6, 'UTC')",
            false,
            false,
        );
        let tz_plain = mapped_col(
            "synced_at",
            "timestamptz",
            DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
            "DateTime64(6, 'UTC')",
            false,
            false,
        );

        assert_eq!(
            PgDecodeKind::for_column(&naive_prec).unwrap(),
            PgDecodeKind::Timestamp
        );
        assert_eq!(
            PgDecodeKind::for_column(&tz_prec).unwrap(),
            PgDecodeKind::Timestamptz
        );
        assert_eq!(
            PgDecodeKind::for_column(&naive_plain).unwrap(),
            PgDecodeKind::Timestamp
        );
        assert_eq!(
            PgDecodeKind::for_column(&tz_plain).unwrap(),
            PgDecodeKind::Timestamptz
        );
    }

    #[test]
    fn incremental_window_sql_rejects_uuid_as_text_cursor() {
        let cols = vec![
            mapped_col("id", "uuid", DataType::Utf8, "String", false, false),
            mapped_col("name", "text", DataType::Utf8, "String", false, false),
        ];
        let err = build_incremental_window_sql(
            "public",
            "items",
            &cols,
            &["id".to_string()],
            "id",
            CursorType::Text,
            None,
            0,
            0,
        )
        .expect_err("uuid must be rejected as text cursor");
        assert!(
            matches!(err, SyncError::Validation(ref msg) if msg.contains("uuid")),
            "expected Validation mentioning uuid, got {err:?}"
        );
    }
}
