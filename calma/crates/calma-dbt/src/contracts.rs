//! Warehouse-executed SQL Data Contract verification engine (`Spec 02 FR-13`, `EC-9`, `EC-11`).

use std::collections::HashMap;
use std::time::Instant;

use calma_bi::{ColumnContractDef, ContractColumnType, DatasetContractDef, FreshnessContractDef};
use calma_connector::{guard, ConnectorEngine, EngineContext, EngineError, SqlDialect};
use calma_core::QueryCaps;
use calma_store::{ContractViolationRecord, DbtNodeColumnRecord, DbtNodeRecord};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use serde_json::Value;

use crate::error::DbtError;

fn map_engine_error(err: EngineError) -> DbtError {
    DbtError::Engine(err.into_api_error())
}

/// Unwraps `Dictionary(_, inner)` and `Nullable(inner)` / `LowCardinality(inner)`
/// wrappers and maps an Arrow or SQL type string into one of the 9 canonical
/// [`ContractColumnType`] families (Review Focus #4).
pub fn normalize_arrow_type_family(
    arrow_type: &str,
    raw_db_type_hint: Option<&str>,
) -> Option<ContractColumnType> {
    if let Some(hint) = raw_db_type_hint {
        let h = unwrap_wrapper_type(hint).to_ascii_lowercase();
        if h == "uuid" {
            return Some(ContractColumnType::Uuid);
        }
        if h == "json" || h == "jsonb" {
            return Some(ContractColumnType::Json);
        }
    }

    let mut cur = unwrap_wrapper_type(arrow_type).trim();
    loop {
        if let Some(rest) = cur
            .strip_prefix("Dictionary(")
            .and_then(|s| s.strip_suffix(')'))
        {
            if let Some((_, val_ty)) = rest.split_once(',') {
                cur = unwrap_wrapper_type(val_ty).trim();
                continue;
            }
        }
        break;
    }

    let lc = cur.to_ascii_lowercase();
    if lc == "boolean" || lc == "bool" {
        return Some(ContractColumnType::Boolean);
    }
    if matches!(
        lc.as_str(),
        "int8"
            | "int16"
            | "int32"
            | "int64"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "smallint"
            | "int"
            | "integer"
            | "bigint"
            | "int2"
            | "int4"
            | "int8_t"
    ) {
        return Some(ContractColumnType::Int64);
    }
    if matches!(
        lc.as_str(),
        "float16"
            | "float32"
            | "float64"
            | "float4"
            | "float8"
            | "real"
            | "float"
            | "double"
            | "double precision"
    ) {
        return Some(ContractColumnType::Float64);
    }
    if lc.starts_with("decimal") || lc.starts_with("numeric") {
        return Some(ContractColumnType::Decimal);
    }
    if lc.starts_with("date32") || lc.starts_with("date64") || lc == "date" {
        return Some(ContractColumnType::Date);
    }
    if lc.starts_with("timestamp") || lc.starts_with("datetime") {
        return Some(ContractColumnType::Timestamp);
    }
    if lc == "uuid" || lc == "fixedsizebinary(16)" {
        return Some(ContractColumnType::Uuid);
    }
    if lc == "json" || lc == "jsonb" {
        return Some(ContractColumnType::Json);
    }
    if matches!(
        lc.as_str(),
        "utf8" | "largeutf8" | "utf8view" | "string" | "text" | "varchar" | "char"
    ) || lc.starts_with("varchar(")
        || lc.starts_with("character varying")
        || lc.starts_with("fixedstring(")
    {
        return Some(ContractColumnType::String);
    }
    None
}

fn unwrap_wrapper_type(raw: &str) -> &str {
    let mut s = raw.trim();
    loop {
        if let Some(inner) = strip_ci_wrapper(s, "Nullable") {
            s = inner.trim();
            continue;
        }
        if let Some(inner) = strip_ci_wrapper(s, "LowCardinality") {
            s = inner.trim();
            continue;
        }
        break;
    }
    s
}

fn strip_ci_wrapper<'a>(s: &'a str, wrapper: &str) -> Option<&'a str> {
    if s.len() > wrapper.len() + 2
        && s[..wrapper.len()].eq_ignore_ascii_case(wrapper)
        && s.as_bytes()[wrapper.len()] == b'('
        && s.ends_with(')')
    {
        Some(&s[wrapper.len() + 1..s.len() - 1])
    } else {
        None
    }
}

fn quote_ident(dialect: SqlDialect, ident: &str) -> Result<String, DbtError> {
    let trimmed = ident.trim();
    if trimmed.is_empty() {
        return Err(DbtError::Validation(
            "SQL identifier must not be empty".into(),
        ));
    }
    match dialect {
        SqlDialect::ClickHouse => {
            if trimmed.contains('`') || trimmed.contains('\\') || trimmed.contains('\0') {
                return Err(DbtError::Validation(format!(
                    "unsafe ClickHouse identifier: {trimmed:?}"
                )));
            }
            Ok(format!("`{trimmed}`"))
        }
        SqlDialect::Postgres | SqlDialect::LocalFile => {
            if trimmed.contains('\0') {
                return Err(DbtError::Validation("identifier contains NUL byte".into()));
            }
            Ok(format!("\"{}\"", trimmed.replace('"', "\"\"")))
        }
    }
}

fn quote_sql_string(dialect: SqlDialect, value: &str) -> Result<String, DbtError> {
    if value.contains('\0') {
        return Err(DbtError::Validation(
            "contract acceptedValues entry contains NUL byte".into(),
        ));
    }
    let escaped = match dialect {
        SqlDialect::ClickHouse => value.replace('\\', "\\\\").replace('\'', "''"),
        SqlDialect::Postgres | SqlDialect::LocalFile => value.replace('\'', "''"),
    };
    Ok(format!("'{escaped}'"))
}

fn text_cast_type(dialect: SqlDialect) -> &'static str {
    match dialect {
        SqlDialect::ClickHouse => "String",
        SqlDialect::Postgres => "TEXT",
        SqlDialect::LocalFile => "VARCHAR",
    }
}

/// Builds a guarded `SELECT * FROM <schema>.<relation>` query for a `dbt` model.
pub fn build_dbt_model_relation_sql(
    dialect: SqlDialect,
    node: &DbtNodeRecord,
) -> Result<String, DbtError> {
    let rel = quote_ident(dialect, &node.relation_name)?;
    if node.schema_name.trim().is_empty() {
        Ok(format!("SELECT * FROM {rel}"))
    } else {
        let schema = quote_ident(dialect, &node.schema_name)?;
        Ok(format!("SELECT * FROM {schema}.{rel}"))
    }
}

/// Synthesizes a [`DatasetContractDef`] from parsed `dbt_node_columns` metadata
/// and attached generic tests (`FR-7`, `FR-13`).
pub fn synthesize_dbt_model_contract(
    node: &DbtNodeRecord,
    columns: &[DbtNodeColumnRecord],
) -> Result<DatasetContractDef, DbtError> {
    if columns.is_empty() {
        return Err(DbtError::Validation(format!(
            "dbt model '{}' has no declared columns or schema tests to verify",
            node.unique_id
        )));
    }
    let mut out_cols = Vec::with_capacity(columns.len());
    for col in columns {
        let recognized_type = col
            .data_type
            .as_deref()
            .and_then(|dt| normalize_arrow_type_family(dt, Some(dt)));
        if recognized_type.is_none()
            && !col.not_null
            && !col.is_unique
            && col.accepted_values.is_none()
        {
            continue;
        }
        out_cols.push(ColumnContractDef {
            name: col.column_name.clone(),
            expected_type: recognized_type.unwrap_or(ContractColumnType::String),
            nullable: !col.not_null,
            unique: if col.is_unique { Some(true) } else { None },
            accepted_values: col.accepted_values.clone(),
            description: col.description.clone(),
        });
    }
    if out_cols.is_empty() {
        return Err(DbtError::Validation(format!(
            "dbt model '{}' has no typed columns or constraints to verify",
            node.unique_id
        )));
    }
    Ok(DatasetContractDef {
        columns: out_cols,
        freshness: None,
    })
}

fn value_as_i64(val: &Value) -> i64 {
    match val {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_u64().and_then(|u| i64::try_from(u).ok()))
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Value::String(s) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

fn parse_timestamp_utc(val: &Value) -> Option<DateTime<Utc>> {
    let raw = match val {
        Value::String(s) => s.trim(),
        _ => return None,
    };
    if raw.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.with_timezone(&Utc));
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(raw, fmt) {
            return Some(ndt.and_utc());
        }
    }
    if let Ok(nd) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        return nd.and_hms_opt(0, 0, 0).map(|ndt| ndt.and_utc());
    }
    None
}

fn types_compatible(expected: ContractColumnType, actual_arrow: &str) -> bool {
    let Some(actual) = normalize_arrow_type_family(actual_arrow, None) else {
        return false;
    };
    if actual == expected {
        return true;
    }
    // UUID and JSON columns are commonly transported over Arrow as Utf8/String.
    matches!(
        (expected, actual),
        (ContractColumnType::Uuid, ContractColumnType::String)
            | (ContractColumnType::Json, ContractColumnType::String)
    )
}

/// Evaluates a [`DatasetContractDef`] against a real warehouse relation via
/// `ConnectorEngine`, executing guarded read-only schema probe + aggregate SQL
/// (`Spec 02 FR-13`, `EC-9`, `EC-11`).
///
/// Returns `(passed, row_count_checked, violations, elapsed_ms)`.
pub async fn evaluate_sql_contract(
    engine: &dyn ConnectorEngine,
    ctx: &EngineContext<'_>,
    dialect: SqlDialect,
    relation_sql: &str,
    contract: &DatasetContractDef,
    caps: &QueryCaps,
    is_admin: bool,
) -> Result<(bool, i64, Vec<ContractViolationRecord>, u64), DbtError> {
    let skip_type_check_for: HashMap<String, bool> = HashMap::new();
    evaluate_sql_contract_inner(
        engine,
        ctx,
        dialect,
        relation_sql,
        contract,
        &skip_type_check_for,
        caps,
        is_admin,
    )
    .await
}

/// Evaluates a `dbt` model's synthesized contract, skipping type comparison for
/// columns that only declared generic tests (`not_null`/`unique`/`accepted_values`)
/// without an explicit `data_type` in `manifest.json`.
pub async fn evaluate_dbt_model_contract(
    engine: &dyn ConnectorEngine,
    ctx: &EngineContext<'_>,
    dialect: SqlDialect,
    node: &DbtNodeRecord,
    columns: &[DbtNodeColumnRecord],
    caps: &QueryCaps,
    is_admin: bool,
) -> Result<(bool, i64, Vec<ContractViolationRecord>, u64), DbtError> {
    let contract = synthesize_dbt_model_contract(node, columns)?;
    let relation_sql = build_dbt_model_relation_sql(dialect, node)?;
    let mut skip_type_check_for = HashMap::new();
    for col in columns {
        let has_recognized_type = col
            .data_type
            .as_deref()
            .and_then(|dt| normalize_arrow_type_family(dt, Some(dt)))
            .is_some();
        if !has_recognized_type {
            skip_type_check_for.insert(col.column_name.to_ascii_lowercase(), true);
        }
    }
    evaluate_sql_contract_inner(
        engine,
        ctx,
        dialect,
        &relation_sql,
        &contract,
        &skip_type_check_for,
        caps,
        is_admin,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn evaluate_sql_contract_inner(
    engine: &dyn ConnectorEngine,
    ctx: &EngineContext<'_>,
    dialect: SqlDialect,
    relation_sql: &str,
    contract: &DatasetContractDef,
    skip_type_check_for: &HashMap<String, bool>,
    caps: &QueryCaps,
    is_admin: bool,
) -> Result<(bool, i64, Vec<ContractViolationRecord>, u64), DbtError> {
    let started = Instant::now();
    let trimmed_sql = relation_sql.trim().trim_end_matches(';');
    if trimmed_sql.is_empty() {
        return Err(DbtError::Validation(
            "relation SQL must not be empty".into(),
        ));
    }

    // Guard the inner relation SQL first (`NFR-4`).
    guard(trimmed_sql, dialect, ctx.tables, is_admin)
        .map_err(|e| map_engine_error(e.into_engine_error()))?;

    // Step 1: Schema probe (`LIMIT 0`) — also verifies host allowlist (`EC-9`).
    let probe_sql = format!("SELECT * FROM (\n{trimmed_sql}\n) AS _calma_probe LIMIT 0");
    guard(&probe_sql, dialect, ctx.tables, is_admin)
        .map_err(|e| map_engine_error(e.into_engine_error()))?;
    let probe_out = engine
        .execute(ctx, &probe_sql, caps)
        .await
        .map_err(map_engine_error)?;

    let mut live_cols: HashMap<String, (String, String)> = HashMap::new();
    for (col_name, arrow_ty) in &probe_out.columns {
        live_cols.insert(
            col_name.to_ascii_lowercase(),
            (col_name.clone(), arrow_ty.clone()),
        );
    }

    // ClickHouse 24.8 exports `Date`/`DateTime` to Arrow as UInt16/UInt32, so ask
    // the server for the real type. `any` over zero rows still returns one row.
    if dialect == SqlDialect::ClickHouse && !live_cols.is_empty() {
        let names: Vec<(String, String)> = live_cols
            .iter()
            .map(|(k, (name, _))| (k.clone(), name.clone()))
            .collect();
        let selects = names
            .iter()
            .enumerate()
            .map(|(i, (_, name))| {
                Ok(format!(
                    "toTypeName(any({})) AS _t{i}",
                    quote_ident(dialect, name)?
                ))
            })
            .collect::<Result<Vec<_>, DbtError>>()?;
        let type_sql = format!(
            "SELECT {} FROM (SELECT * FROM (\n{trimmed_sql}\n) AS _calma_types_src LIMIT 0)",
            selects.join(", ")
        );
        guard(&type_sql, dialect, ctx.tables, is_admin)
            .map_err(|e| map_engine_error(e.into_engine_error()))?;
        let type_out = engine
            .execute(ctx, &type_sql, caps)
            .await
            .map_err(map_engine_error)?;
        if let Some(row) = type_out.rows.first() {
            for ((key, _), native) in names.iter().zip(row) {
                let Some(native) = native.as_str() else {
                    continue;
                };
                if unwrap_wrapper_type(native).starts_with("Date") {
                    if let Some(col) = live_cols.get_mut(key) {
                        col.1 = native.to_string();
                    }
                }
            }
        }
    }

    let mut violations: Vec<ContractViolationRecord> = Vec::new();
    let mut agg_selects: Vec<String> = vec!["COUNT(*) AS _calma_total".to_string()];

    enum AggSlot {
        NotNull { col_name: String },
        Unique { col_name: String },
        AcceptedValues { col_name: String, expected: String },
        Freshness { freshness: FreshnessContractDef },
    }
    let mut slots: Vec<(usize, AggSlot)> = Vec::new();
    let cast_ty = text_cast_type(dialect);

    for (idx, col) in contract.columns.iter().enumerate() {
        let key = col.name.to_ascii_lowercase();
        let Some((actual_name, actual_arrow)) = live_cols.get(&key) else {
            violations.push(ContractViolationRecord {
                column: Some(col.name.clone()),
                rule: "missing_column".to_string(),
                expected: col.expected_type.as_str().to_string(),
                actual: "missing".to_string(),
                violation_count: 1,
            });
            continue;
        };

        let skip_type = skip_type_check_for.get(&key).copied().unwrap_or(false);
        if !skip_type && !types_compatible(col.expected_type, actual_arrow) {
            let actual_label = normalize_arrow_type_family(actual_arrow, None)
                .map(|t| t.as_str().to_string())
                .unwrap_or_else(|| actual_arrow.clone());
            violations.push(ContractViolationRecord {
                column: Some(col.name.clone()),
                rule: "incompatible_type".to_string(),
                expected: col.expected_type.as_str().to_string(),
                actual: actual_label,
                violation_count: 1,
            });
            continue;
        }

        let qcol = quote_ident(dialect, actual_name)?;

        if !col.nullable {
            let slot_idx = agg_selects.len();
            agg_selects.push(format!(
                "COALESCE(SUM(CASE WHEN {qcol} IS NULL THEN 1 ELSE 0 END), 0) AS _c_null_{idx}"
            ));
            slots.push((
                slot_idx,
                AggSlot::NotNull {
                    col_name: col.name.clone(),
                },
            ));
        }

        if col.unique == Some(true) {
            let slot_idx = agg_selects.len();
            // Review Focus #5: COUNT(col) - COUNT(DISTINCT col) ignores NULLs.
            agg_selects.push(format!(
                "COUNT({qcol}) - COUNT(DISTINCT {qcol}) AS _c_uniq_{idx}"
            ));
            slots.push((
                slot_idx,
                AggSlot::Unique {
                    col_name: col.name.clone(),
                },
            ));
        }

        if let Some(allowed) = col.accepted_values.as_ref().filter(|v| !v.is_empty()) {
            let slot_idx = agg_selects.len();
            let literals = allowed
                .iter()
                .map(|v| quote_sql_string(dialect, v))
                .collect::<Result<Vec<_>, DbtError>>()?
                .join(", ");
            agg_selects.push(format!(
                "COALESCE(SUM(CASE WHEN {qcol} IS NOT NULL AND CAST({qcol} AS {cast_ty}) NOT IN ({literals}) THEN 1 ELSE 0 END), 0) AS _c_acc_{idx}"
            ));
            slots.push((
                slot_idx,
                AggSlot::AcceptedValues {
                    col_name: col.name.clone(),
                    expected: allowed.join(", "),
                },
            ));
        }
    }

    if let Some(freshness) = &contract.freshness {
        let key = freshness.timestamp_column.to_ascii_lowercase();
        if let Some((actual_ts_name, actual_ty)) = live_cols.get(&key) {
            let qts = quote_ident(dialect, actual_ts_name)?;
            let slot_idx = agg_selects.len();
            let is_ch_date = dialect == SqlDialect::ClickHouse
                && unwrap_wrapper_type(actual_ty).starts_with("Date");
            agg_selects.push(if is_ch_date {
                format!("toString(toTimeZone(toDateTime64(MAX({qts}), 3), 'UTC')) AS _calma_max_ts")
            } else {
                format!("MAX({qts}) AS _calma_max_ts")
            });
            slots.push((
                slot_idx,
                AggSlot::Freshness {
                    freshness: freshness.clone(),
                },
            ));
        } else {
            violations.push(ContractViolationRecord {
                column: Some(freshness.timestamp_column.clone()),
                rule: "missing_column".to_string(),
                expected: "timestamp".to_string(),
                actual: "missing".to_string(),
                violation_count: 1,
            });
        }
    }

    // Step 2: Execute single-pass guarded read-only aggregate SQL (`FR-13`, `NFR-4`).
    let agg_sql = format!(
        "SELECT {} FROM (\n{trimmed_sql}\n) AS _calma_contract_src",
        agg_selects.join(", ")
    );
    guard(&agg_sql, dialect, ctx.tables, is_admin)
        .map_err(|e| map_engine_error(e.into_engine_error()))?;
    let agg_out = engine
        .execute(ctx, &agg_sql, caps)
        .await
        .map_err(map_engine_error)?;

    let row = agg_out.rows.first().ok_or_else(|| {
        DbtError::Upstream("contract aggregate query returned no result row".to_string())
    })?;
    let total_rows = row.first().map(value_as_i64).unwrap_or(0);

    for (slot_idx, slot) in slots {
        let cell = row.get(slot_idx).unwrap_or(&Value::Null);
        match slot {
            AggSlot::NotNull { col_name } => {
                if total_rows > 0 {
                    let count = value_as_i64(cell);
                    if count > 0 {
                        violations.push(ContractViolationRecord {
                            column: Some(col_name),
                            rule: "null_violation".to_string(),
                            expected: "NOT NULL".to_string(),
                            actual: format!("{count} null row(s)"),
                            violation_count: count,
                        });
                    }
                }
            }
            AggSlot::Unique { col_name } => {
                if total_rows > 0 {
                    let count = value_as_i64(cell);
                    if count > 0 {
                        violations.push(ContractViolationRecord {
                            column: Some(col_name),
                            rule: "uniqueness_violation".to_string(),
                            expected: "unique non-null values".to_string(),
                            actual: format!("{count} duplicate row(s)"),
                            violation_count: count,
                        });
                    }
                }
            }
            AggSlot::AcceptedValues { col_name, expected } => {
                if total_rows > 0 {
                    let count = value_as_i64(cell);
                    if count > 0 {
                        violations.push(ContractViolationRecord {
                            column: Some(col_name),
                            rule: "accepted_values_violation".to_string(),
                            expected,
                            actual: format!("{count} disallowed value row(s)"),
                            violation_count: count,
                        });
                    }
                }
            }
            AggSlot::Freshness { freshness } => {
                if total_rows == 0 || cell.is_null() {
                    violations.push(ContractViolationRecord {
                        column: Some(freshness.timestamp_column),
                        rule: "freshness_violation".to_string(),
                        expected: format!("<= {}s old", freshness.max_age_seconds),
                        actual: "no_rows".to_string(),
                        violation_count: 1,
                    });
                } else if let Some(max_ts) = parse_timestamp_utc(cell) {
                    let age_secs = Utc::now().signed_duration_since(max_ts).num_seconds();
                    if age_secs > freshness.max_age_seconds as i64 {
                        violations.push(ContractViolationRecord {
                            column: Some(freshness.timestamp_column),
                            rule: "freshness_violation".to_string(),
                            expected: format!("<= {}s old", freshness.max_age_seconds),
                            actual: format!("{age_secs}s old (max={})", max_ts.to_rfc3339()),
                            violation_count: 1,
                        });
                    }
                } else {
                    violations.push(ContractViolationRecord {
                        column: Some(freshness.timestamp_column),
                        rule: "freshness_violation".to_string(),
                        expected: format!(
                            "parseable timestamp <= {}s old",
                            freshness.max_age_seconds
                        ),
                        actual: format!("unparseable timestamp: {cell}"),
                        violation_count: 1,
                    });
                }
            }
        }
    }

    let elapsed_ms = started.elapsed().as_millis() as u64;
    let passed = violations.is_empty();
    Ok((passed, total_rows, violations, elapsed_ms))
}
