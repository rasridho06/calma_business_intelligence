//! Thin SQL dialect compiler for BI datasets, metrics, charts, and runtime
//! dashboard filters (`FR-10a.5`, `FR-14`, `AC-10`, `AC-13`).
//!
//! Security guarantees:
//! - Every dataset SQL, metric `expression`, metric `filterSql`, and the final
//!   composed chart query pass [`calma_connector::sqlguard`] (fail-closed AST
//!   guard).
//! - Every identifier is quoted per dialect (`"..."` in Postgres/DataFusion,
//!   `` `...` `` in ClickHouse).
//! - Every runtime dashboard filter value is bound via typed [`QueryParam`]
//!   placeholders (`$1..$N` in Postgres/DataFusion, `{calma_pN:Type}` in
//!   ClickHouse) — never string-interpolated.

use std::collections::{HashMap, HashSet};

use calma_connector::{
    guard, guard_expression, DiscoveredTable, GuardError, QueryParam, SqlDialect,
};
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlparser::ast::{
    BinaryOperator, DuplicateTreatment, Expr, FunctionArg, FunctionArgExpr, FunctionArguments,
    Ident, ObjectName, ObjectNamePart, Query, SelectItem, SetExpr, Statement, TableFactor,
};
use sqlparser::dialect::{ClickHouseDialect, Dialect, GenericDialect, PostgreSqlDialect};
use sqlparser::parser::Parser;
use uuid::Uuid;

use crate::error::BiError;
use crate::models::{
    AssetPayload, ChartDef, DashboardFilterDef, DatasetDef, FilterOperator, MetricDef,
    SortDirection, TimeGrain,
};

/// Runtime value supplied for one dashboard filter definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeFilterInput {
    pub filter_id: String,
    pub value: Value,
}

/// Guarded SQL statement paired with ordered typed runtime parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledChartQuery {
    pub sql: String,
    pub params: Vec<QueryParam>,
}

fn map_guard_error(err: GuardError) -> BiError {
    match err {
        GuardError::NotReadOnly(msg) => BiError::NotReadOnly(msg),
        GuardError::TableNotQueryable(msg) => BiError::Forbidden(msg),
    }
}

fn parser_dialect(dialect: SqlDialect) -> Box<dyn Dialect> {
    match dialect {
        SqlDialect::Postgres => Box::new(PostgreSqlDialect {}),
        SqlDialect::ClickHouse => Box::new(ClickHouseDialect {}),
        SqlDialect::LocalFile => Box::new(GenericDialect {}),
    }
}

fn quote_ident(dialect: SqlDialect, ident: &str) -> Result<String, BiError> {
    let trimmed = ident.trim();
    if trimmed.is_empty() {
        return Err(BiError::Validation(
            "SQL identifier must not be empty".into(),
        ));
    }
    if trimmed.contains('\0') {
        return Err(BiError::Validation(
            "SQL identifier must not contain NUL bytes".into(),
        ));
    }
    // ClickHouse's lexer treats `\` as an escape inside quoted identifiers while
    // sqlparser does not, so a trailing `\` would let ClickHouse read past the
    // closing backtick. Fail closed instead of trying to escape it.
    if dialect == SqlDialect::ClickHouse && trimmed.contains('\\') {
        return Err(BiError::Validation(
            "ClickHouse SQL identifier must not contain a backslash".into(),
        ));
    }
    Ok(match dialect {
        SqlDialect::Postgres | SqlDialect::LocalFile => {
            format!("\"{}\"", trimmed.replace('"', "\"\""))
        }
        SqlDialect::ClickHouse => format!("`{}`", trimmed.replace('`', "``")),
    })
}

/// Validate an asset's SQL fragments at VCS commit time (`FR-10a.5`, `AC-13`).
///
/// Charts and Dashboards carry no raw SQL fragments and pass immediately.
pub fn validate_asset_sql_at_commit(
    asset: &AssetPayload,
    dialect: SqlDialect,
    known_tables: &[DiscoveredTable],
    is_admin: bool,
) -> Result<(), BiError> {
    match asset {
        AssetPayload::Dataset(ds) => {
            guard(&ds.sql, dialect, known_tables, is_admin)
                .map(|_| ())
                .map_err(map_guard_error)?;
        }
        AssetPayload::Metric(metric) => {
            guard_expression(&metric.expression, dialect).map_err(map_guard_error)?;
            if let Some(filter_sql) = metric.filter_sql.as_deref() {
                guard_expression(filter_sql, dialect).map_err(map_guard_error)?;
            }
        }
        AssetPayload::Chart(chart) => validate_chart_echarts_options(chart)?,
        AssetPayload::Dashboard(_) => {}
    }
    Ok(())
}

/// Reject `echartsOptions` that could carry HTML into the browser (stored XSS
/// via ECharts' HTML tooltip renderer). Fail closed: any key or string value
/// anywhere in the tree containing `<` or `>` is a validation error.
pub fn validate_chart_echarts_options(chart: &ChartDef) -> Result<(), BiError> {
    fn walk(value: &Value, path: &str) -> Result<(), BiError> {
        match value {
            Value::String(s) if s.contains(['<', '>']) => Err(BiError::Validation(format!(
                "echartsOptions{path} must not contain '<' or '>'"
            ))),
            Value::Array(items) => items
                .iter()
                .enumerate()
                .try_for_each(|(i, v)| walk(v, &format!("{path}[{i}]"))),
            Value::Object(map) => walk_map(map, path),
            _ => Ok(()),
        }
    }
    fn walk_map(map: &Map<String, Value>, path: &str) -> Result<(), BiError> {
        map.iter().try_for_each(|(k, v)| {
            if k.contains(['<', '>']) {
                return Err(BiError::Validation(
                    "echartsOptions keys must not contain '<' or '>'".into(),
                ));
            }
            walk(v, &format!("{path}.{k}"))
        })
    }
    match &chart.echarts_options {
        Some(map) => walk_map(map, ""),
        None => Ok(()),
    }
}

fn compile_time_grain(dialect: SqlDialect, col_sql: &str, grain: TimeGrain) -> String {
    match dialect {
        SqlDialect::Postgres | SqlDialect::LocalFile => {
            let unit = match grain {
                TimeGrain::Hour => "hour",
                TimeGrain::Day => "day",
                TimeGrain::Week => "week",
                TimeGrain::Month => "month",
                TimeGrain::Quarter => "quarter",
                TimeGrain::Year => "year",
            };
            format!("DATE_TRUNC('{unit}', {col_sql})")
        }
        SqlDialect::ClickHouse => {
            let func = match grain {
                TimeGrain::Hour => "toStartOfHour",
                TimeGrain::Day => "toStartOfDay",
                TimeGrain::Week => "toStartOfWeek",
                TimeGrain::Month => "toStartOfMonth",
                TimeGrain::Quarter => "toStartOfQuarter",
                TimeGrain::Year => "toStartOfYear",
            };
            format!("{func}({col_sql})")
        }
    }
}

fn parse_single_select_expr(sql_expr: &str, dialect: SqlDialect) -> Result<Expr, BiError> {
    let wrapped = format!("SELECT {sql_expr}");
    let p_dialect = parser_dialect(dialect);
    let mut stmts = Parser::parse_sql(p_dialect.as_ref(), &wrapped).map_err(|err| {
        BiError::NotReadOnly(format!(
            "failed to parse SQL expression '{sql_expr}': {err}"
        ))
    })?;
    if stmts.len() != 1 {
        return Err(BiError::NotReadOnly(
            "expected a single SQL expression".into(),
        ));
    }
    let Statement::Query(query) = stmts.remove(0) else {
        return Err(BiError::NotReadOnly("expected SELECT expression".into()));
    };
    let SetExpr::Select(select) = *query.body else {
        return Err(BiError::NotReadOnly("expected SELECT expression".into()));
    };
    if select.projection.len() != 1 {
        return Err(BiError::NotReadOnly(
            "expected exactly one SQL expression".into(),
        ));
    }
    match select.projection.into_iter().next() {
        Some(SelectItem::UnnamedExpr(expr)) => Ok(expr),
        Some(_) => Err(BiError::NotReadOnly(
            "metric expression must not contain an alias".into(),
        )),
        None => Err(BiError::NotReadOnly(
            "expected exactly one SQL expression".into(),
        )),
    }
}

fn is_base_aggregate_name(lower: &str) -> bool {
    matches!(
        lower,
        "sum"
            | "count"
            | "avg"
            | "min"
            | "max"
            | "stddev"
            | "stddev_pop"
            | "stddev_samp"
            | "var_pop"
            | "var_samp"
            | "variance"
            | "bool_and"
            | "bool_or"
            | "every"
            | "bit_and"
            | "bit_or"
            | "bit_xor"
            | "array_agg"
            | "string_agg"
            | "group_concat"
            | "group_array"
            | "grouparray"
            | "groupuniqarray"
            | "median"
            | "any"
            | "any_value"
            | "anylast"
            | "argmin"
            | "argmax"
            | "uniq"
            | "uniqexact"
            | "uniqcombined"
            | "uniqcombined64"
            | "uniqhll12"
            | "quantile"
            | "quantiles"
            | "quantileexact"
            | "approx_distinct"
            | "approx_percentile"
    )
}

fn is_aggregate_function(name: &ObjectName) -> bool {
    let Some(last) = name.0.iter().filter_map(|p| p.as_ident()).next_back() else {
        return false;
    };
    let lower = last.value.to_ascii_lowercase();
    is_base_aggregate_name(&lower) || lower.strip_suffix("if").is_some_and(is_base_aggregate_name)
}

fn combine_and(existing: Expr, extra: Expr) -> Expr {
    Expr::BinaryOp {
        left: Box::new(Expr::Nested(Box::new(existing))),
        op: BinaryOperator::And,
        right: Box::new(Expr::Nested(Box::new(extra))),
    }
}

fn canonical_clickhouse_if_name(lower: &str) -> &'static str {
    match lower {
        "sum" => "sumIf",
        "count" => "countIf",
        "avg" => "avgIf",
        "min" => "minIf",
        "max" => "maxIf",
        "stddev" | "stddev_samp" => "stddevSampIf",
        "stddev_pop" => "stddevPopIf",
        "var_samp" | "variance" => "varSampIf",
        "var_pop" => "varPopIf",
        "array_agg" | "group_array" | "grouparray" => "groupArrayIf",
        "groupuniqarray" => "groupUniqArrayIf",
        "median" => "medianIf",
        "any" | "any_value" => "anyIf",
        "anylast" => "anyLastIf",
        "argmin" => "argMinIf",
        "argmax" => "argMaxIf",
        "uniq" => "uniqIf",
        "uniqexact" => "uniqExactIf",
        "uniqcombined" => "uniqCombinedIf",
        "uniqcombined64" => "uniqCombined64If",
        "uniqhll12" => "uniqHLL12If",
        "quantile" => "quantileIf",
        "quantiles" => "quantilesIf",
        "quantileexact" => "quantileExactIf",
        _ => "countIf",
    }
}

fn attach_clickhouse_if_combinator(
    func: &mut sqlparser::ast::Function,
    filter_expr: &Expr,
) -> Result<(), BiError> {
    let Some(last_part) = func.name.0.last_mut() else {
        return Err(BiError::Validation(
            "aggregate function name must not be empty".into(),
        ));
    };
    let Some(ident) = last_part.as_ident() else {
        return Err(BiError::Validation(
            "unsupported ClickHouse aggregate function name".into(),
        ));
    };
    let lower = ident.value.to_ascii_lowercase();
    let already_if = lower.strip_suffix("if").is_some_and(is_base_aggregate_name);

    let FunctionArguments::List(list) = &mut func.args else {
        return Err(BiError::Validation(format!(
            "cannot apply filterSql to ClickHouse aggregate '{}'",
            func.name
        )));
    };

    if already_if {
        let Some(FunctionArg::Unnamed(FunctionArgExpr::Expr(last_arg))) = list.args.last_mut()
        else {
            return Err(BiError::Validation(format!(
                "cannot combine filterSql with ClickHouse aggregate '{}'",
                func.name
            )));
        };
        let prev = std::mem::replace(last_arg, Expr::Value(sqlparser::ast::Value::Null.into()));
        *last_arg = combine_and(prev, filter_expr.clone());
        return Ok(());
    }

    let is_count_distinct =
        lower == "count" && matches!(list.duplicate_treatment, Some(DuplicateTreatment::Distinct));
    if is_count_distinct {
        list.duplicate_treatment = None;
        *last_part = ObjectNamePart::Identifier(Ident::new("uniqExactIf"));
    } else if is_base_aggregate_name(&lower) {
        let mapped = match lower.as_str() {
            "bool_and" | "bool_or" | "every" | "bit_and" | "bit_or" | "bit_xor" | "string_agg"
            | "group_concat" | "approx_distinct" | "approx_percentile" => {
                return Err(BiError::Validation(format!(
                    "filterSql cannot be rewritten to a ClickHouse -If combinator for '{}'",
                    ident.value
                )));
            }
            other => canonical_clickhouse_if_name(other),
        };
        *last_part = ObjectNamePart::Identifier(Ident::new(mapped));
    } else {
        return Err(BiError::Validation(format!(
            "unsupported ClickHouse aggregate function '{}' for filterSql",
            ident.value
        )));
    }

    // `COUNT(*)` becomes `countIf(cond)` (drop wildcard arg).
    if lower == "count"
        && list.args.len() == 1
        && matches!(
            list.args[0],
            FunctionArg::Unnamed(FunctionArgExpr::Wildcard)
        )
    {
        list.args.clear();
    }

    list.args.push(FunctionArg::Unnamed(FunctionArgExpr::Expr(
        filter_expr.clone(),
    )));
    Ok(())
}

fn attach_filter_to_expr(
    dialect: SqlDialect,
    expr: &mut Expr,
    filter_expr: &Expr,
) -> Result<usize, BiError> {
    match expr {
        Expr::Function(func) => {
            if is_aggregate_function(&func.name) {
                if dialect == SqlDialect::ClickHouse {
                    attach_clickhouse_if_combinator(func, filter_expr)?;
                } else {
                    let next_filter = match func.filter.take() {
                        Some(existing) => Box::new(combine_and(*existing, filter_expr.clone())),
                        None => Box::new(filter_expr.clone()),
                    };
                    func.filter = Some(next_filter);
                }
                return Ok(1);
            }
            let mut count = 0;
            if let FunctionArguments::List(list) = &mut func.args {
                for arg in &mut list.args {
                    match arg {
                        FunctionArg::Unnamed(FunctionArgExpr::Expr(e))
                        | FunctionArg::Named {
                            arg: FunctionArgExpr::Expr(e),
                            ..
                        }
                        | FunctionArg::ExprNamed {
                            arg: FunctionArgExpr::Expr(e),
                            ..
                        } => {
                            count += attach_filter_to_expr(dialect, e, filter_expr)?;
                        }
                        _ => {}
                    }
                }
            }
            Ok(count)
        }
        Expr::BinaryOp { left, right, .. } => {
            Ok(attach_filter_to_expr(dialect, left, filter_expr)?
                + attach_filter_to_expr(dialect, right, filter_expr)?)
        }
        Expr::UnaryOp { expr: inner, .. }
        | Expr::Nested(inner)
        | Expr::Cast { expr: inner, .. } => attach_filter_to_expr(dialect, inner, filter_expr),
        Expr::Case {
            operand,
            conditions,
            else_result,
            ..
        } => {
            let mut count = 0;
            if let Some(op) = operand {
                count += attach_filter_to_expr(dialect, op, filter_expr)?;
            }
            for when in conditions {
                count += attach_filter_to_expr(dialect, &mut when.condition, filter_expr)?;
                count += attach_filter_to_expr(dialect, &mut when.result, filter_expr)?;
            }
            if let Some(els) = else_result {
                count += attach_filter_to_expr(dialect, els, filter_expr)?;
            }
            Ok(count)
        }
        _ => Ok(0),
    }
}

fn compile_metric_expression(
    dialect: SqlDialect,
    metric_id: &str,
    metric: &MetricDef,
) -> Result<String, BiError> {
    guard_expression(&metric.expression, dialect).map_err(map_guard_error)?;

    let Some(filter_sql) = metric.filter_sql.as_deref() else {
        return Ok(metric.expression.trim().to_string());
    };

    guard_expression(filter_sql, dialect).map_err(map_guard_error)?;
    let mut expr = parse_single_select_expr(metric.expression.trim(), dialect)?;
    let filter_expr = parse_single_select_expr(filter_sql.trim(), dialect)?;

    let attached = attach_filter_to_expr(dialect, &mut expr, &filter_expr)?;
    if attached == 0 {
        return Err(BiError::Validation(format!(
            "metric '{metric_id}' defines filterSql but its expression contains no aggregate function"
        )));
    }
    Ok(expr.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ColumnKind {
    Uuid,
    Date,
    Timestamptz,
    Timestamp,
    Int64,
    Float64,
    Bool,
    Text,
}

fn unwrap_ch_type(mut raw: &str) -> &str {
    loop {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("nullable(") && trimmed.ends_with(')') {
            raw = &trimmed[9..trimmed.len() - 1];
        } else if lower.starts_with("lowcardinality(") && trimmed.ends_with(')') {
            raw = &trimmed[15..trimmed.len() - 1];
        } else {
            return trimmed;
        }
    }
}

fn classify_column_type(raw_type: &str) -> ColumnKind {
    let lower = unwrap_ch_type(raw_type).trim().to_ascii_lowercase();
    if lower == "uuid" {
        return ColumnKind::Uuid;
    }
    if matches!(lower.as_str(), "date" | "date32" | "date64") {
        return ColumnKind::Date;
    }
    if lower == "timestamptz"
        || lower.starts_with("timestamp with time zone")
        || (lower.starts_with("timestamp(")
            && (lower.contains("with time zone") || lower.contains("some(")))
    {
        return ColumnKind::Timestamptz;
    }
    if lower == "timestamp"
        || lower.starts_with("timestamp without time zone")
        || lower.starts_with("timestamp(")
        || lower == "datetime"
        || lower.starts_with("datetime(")
        || lower.starts_with("datetime64")
    {
        return ColumnKind::Timestamp;
    }
    if matches!(lower.as_str(), "bool" | "boolean") {
        return ColumnKind::Bool;
    }
    if matches!(
        lower.as_str(),
        "smallint"
            | "integer"
            | "int"
            | "bigint"
            | "int2"
            | "int4"
            | "int8"
            | "int16"
            | "int32"
            | "int64"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "serial"
            | "bigserial"
            | "smallserial"
    ) {
        return ColumnKind::Int64;
    }
    if matches!(
        lower.as_str(),
        "real" | "double precision" | "float" | "float4" | "float8" | "float32" | "float64"
    ) || lower.starts_with("numeric")
        || lower.starts_with("decimal")
    {
        return ColumnKind::Float64;
    }
    ColumnKind::Text
}

fn collect_table_names_from_query(query: &Query, out: &mut HashSet<String>) {
    if let Some(with) = &query.with {
        for cte in &with.cte_tables {
            collect_table_names_from_query(&cte.query, out);
        }
    }
    collect_table_names_from_set_expr(&query.body, out);
}

fn collect_table_names_from_set_expr(set_expr: &SetExpr, out: &mut HashSet<String>) {
    match set_expr {
        SetExpr::Select(select) => {
            for twj in &select.from {
                collect_table_names_from_factor(&twj.relation, out);
                for join in &twj.joins {
                    collect_table_names_from_factor(&join.relation, out);
                }
            }
        }
        SetExpr::Query(q) => collect_table_names_from_query(q, out),
        SetExpr::SetOperation { left, right, .. } => {
            collect_table_names_from_set_expr(left, out);
            collect_table_names_from_set_expr(right, out);
        }
        _ => {}
    }
}

fn collect_table_names_from_factor(factor: &TableFactor, out: &mut HashSet<String>) {
    match factor {
        TableFactor::Table { name, .. } => {
            if let Some(last) = name.0.iter().filter_map(|p| p.as_ident()).next_back() {
                out.insert(last.value.to_ascii_lowercase());
            }
        }
        TableFactor::Derived { subquery, .. } => collect_table_names_from_query(subquery, out),
        TableFactor::NestedJoin {
            table_with_joins, ..
        } => {
            collect_table_names_from_factor(&table_with_joins.relation, out);
            for join in &table_with_joins.joins {
                collect_table_names_from_factor(&join.relation, out);
            }
        }
        _ => {}
    }
}

fn referenced_table_names(sql: &str, dialect: SqlDialect) -> HashSet<String> {
    let mut out = HashSet::new();
    let p_dialect = parser_dialect(dialect);
    let Ok(stmts) = Parser::parse_sql(p_dialect.as_ref(), sql) else {
        return out;
    };
    if let Some(Statement::Query(query)) = stmts.first() {
        collect_table_names_from_query(query, &mut out);
    }
    out
}

fn resolve_column_kind(
    column: &str,
    dataset_tables: &HashSet<String>,
    known_tables: &[DiscoveredTable],
) -> Option<ColumnKind> {
    let mut matched_kinds = HashSet::new();
    let search_scope: Vec<&DiscoveredTable> = if dataset_tables.is_empty() {
        known_tables.iter().collect()
    } else {
        let scoped: Vec<&DiscoveredTable> = known_tables
            .iter()
            .filter(|t| dataset_tables.contains(&t.name.to_ascii_lowercase()))
            .collect();
        if scoped.is_empty() {
            return None;
        }
        scoped
    };

    for table in search_scope {
        for col in &table.columns {
            if col.name.eq_ignore_ascii_case(column) {
                matched_kinds.insert(classify_column_type(&col.data_type));
            }
        }
    }

    if matched_kinds.len() == 1 {
        matched_kinds.into_iter().next()
    } else {
        None
    }
}

fn parse_naive_datetime(s: &str) -> Option<NaiveDateTime> {
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(s, fmt) {
            return Some(dt);
        }
    }
    None
}

fn coerce_filter_value(
    filter_id: &str,
    value: &Value,
    column_kind: Option<ColumnKind>,
) -> Result<QueryParam, BiError> {
    let bad = |expected: &str| {
        BiError::Validation(format!(
            "filter '{filter_id}' expects a valid {expected} value, got {value}"
        ))
    };

    match column_kind {
        Some(ColumnKind::Date) => {
            let s = value.as_str().ok_or_else(|| bad("ISO date (YYYY-MM-DD)"))?;
            let date = NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d")
                .map_err(|_| bad("ISO date (YYYY-MM-DD)"))?;
            Ok(QueryParam::Date(date))
        }
        Some(ColumnKind::Timestamptz) => {
            let s = value.as_str().ok_or_else(|| bad("RFC 3339 timestamp"))?;
            let trimmed = s.trim();
            if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
                return Ok(QueryParam::Timestamptz(dt.with_timezone(&Utc)));
            }
            if let Some(ndt) = parse_naive_datetime(trimmed) {
                return Ok(QueryParam::Timestamptz(ndt.and_utc()));
            }
            if let Ok(d) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
                return Ok(QueryParam::Timestamptz(
                    d.and_time(NaiveTime::MIN).and_utc(),
                ));
            }
            Err(bad("RFC 3339 timestamp"))
        }
        Some(ColumnKind::Timestamp) => {
            let s = value.as_str().ok_or_else(|| bad("ISO timestamp"))?;
            let trimmed = s.trim();
            if let Some(ndt) = parse_naive_datetime(trimmed) {
                return Ok(QueryParam::Timestamp(ndt));
            }
            if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
                return Ok(QueryParam::Timestamp(dt.naive_utc()));
            }
            if let Ok(d) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
                return Ok(QueryParam::Timestamp(d.and_time(NaiveTime::MIN)));
            }
            Err(bad("ISO timestamp"))
        }
        Some(ColumnKind::Uuid) => {
            let s = value.as_str().ok_or_else(|| bad("UUID"))?;
            let id = Uuid::parse_str(s.trim()).map_err(|_| bad("UUID"))?;
            Ok(QueryParam::Uuid(id))
        }
        Some(ColumnKind::Int64) => match value {
            Value::Number(n) => n
                .as_i64()
                .map(QueryParam::Int64)
                .ok_or_else(|| bad("integer")),
            Value::String(s) => s
                .trim()
                .parse::<i64>()
                .map(QueryParam::Int64)
                .map_err(|_| bad("integer")),
            _ => Err(bad("integer")),
        },
        Some(ColumnKind::Float64) => match value {
            Value::Number(n) => n
                .as_f64()
                .filter(|f| f.is_finite())
                .map(QueryParam::Float64)
                .ok_or_else(|| bad("number")),
            Value::String(s) => s
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|f| f.is_finite())
                .map(QueryParam::Float64)
                .ok_or_else(|| bad("number")),
            _ => Err(bad("number")),
        },
        Some(ColumnKind::Bool) => match value {
            Value::Bool(b) => Ok(QueryParam::Bool(*b)),
            Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "true" => Ok(QueryParam::Bool(true)),
                "false" => Ok(QueryParam::Bool(false)),
                _ => Err(bad("boolean")),
            },
            _ => Err(bad("boolean")),
        },
        Some(ColumnKind::Text) | None => match value {
            Value::String(s) => Ok(QueryParam::Text(s.clone())),
            Value::Bool(b) => Ok(QueryParam::Bool(*b)),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Ok(QueryParam::Int64(i))
                } else if let Some(f) = n.as_f64().filter(|f| f.is_finite()) {
                    Ok(QueryParam::Float64(f))
                } else {
                    Err(bad("scalar"))
                }
            }
            _ => Err(bad("scalar")),
        },
    }
}

fn clickhouse_param_type(param: &QueryParam) -> &'static str {
    match param {
        QueryParam::Text(_) => "String",
        QueryParam::Int64(_) => "Int64",
        QueryParam::Float64(_) => "Float64",
        QueryParam::Bool(_) => "Bool",
        QueryParam::Date(_) => "Date",
        QueryParam::Timestamp(dt) => {
            if dt.and_utc().timestamp_subsec_nanos() == 0 {
                "DateTime"
            } else {
                "DateTime64(6)"
            }
        }
        QueryParam::Timestamptz(dt) => {
            if dt.timestamp_subsec_nanos() == 0 {
                "DateTime"
            } else {
                "DateTime64(6)"
            }
        }
        QueryParam::Uuid(_) => "UUID",
    }
}

fn push_param(dialect: SqlDialect, params: &mut Vec<QueryParam>, param: QueryParam) -> String {
    let idx = params.len();
    let placeholder = match dialect {
        SqlDialect::Postgres | SqlDialect::LocalFile => format!("${}", idx + 1),
        SqlDialect::ClickHouse => {
            let ch_type = clickhouse_param_type(&param);
            format!("{{calma_p{idx}:{ch_type}}}")
        }
    };
    params.push(param);
    placeholder
}

/// Compile a chart definition, its dataset, metrics, and runtime dashboard
/// filters into a guarded dialect SQL query with typed bound parameters
/// (`FR-10a.5`, `FR-14`, `AC-10`, `AC-13`).
#[allow(clippy::too_many_arguments)]
pub fn compile_chart_query(
    dialect: SqlDialect,
    dataset: &DatasetDef,
    metrics: &[(&str, &MetricDef)],
    chart: &ChartDef,
    dashboard_filters: &[DashboardFilterDef],
    runtime_filters: &[RuntimeFilterInput],
    known_tables: &[DiscoveredTable],
    max_rows_cap: u64,
    enforce_table_acl: bool,
    is_admin: bool,
) -> Result<CompiledChartQuery, BiError> {
    let guard_is_admin = if enforce_table_acl { is_admin } else { true };

    // 1. Guard dataset SQL first (checks single-statement, read-only, denied functions, table ACL).
    guard(&dataset.sql, dialect, known_tables, guard_is_admin).map_err(map_guard_error)?;
    let trimmed_dataset_sql = dataset.sql.trim().trim_end_matches(';').trim();

    if chart.metric_ids.is_empty()
        && chart.dimension_columns.is_empty()
        && chart.time_column.is_none()
    {
        return Err(BiError::Validation(
            "chart must specify at least one metric, dimension, or time column".into(),
        ));
    }

    // 2. Index provided metrics by ID.
    let metric_map: HashMap<&str, &MetricDef> = metrics.iter().copied().collect();

    // 3. Build SELECT list and GROUP BY expressions.
    let mut select_items: Vec<String> = Vec::new();
    let mut group_by_items: Vec<String> = Vec::new();
    let mut metric_alias_by_id: HashMap<&str, String> = HashMap::new();
    let mut seen_metric_aliases: HashSet<String> = HashSet::new();
    // ORDER BY expression per time column. The SELECT list aliases the grain
    // expression with the *source column name* (`toStartOfDay(t) AS t`), so the
    // alias collides with the underlying column. ClickHouse resolves such a
    // name to the column (default `prefer_column_name_to_alias=1`), which would
    // make `ORDER BY t` point at the raw column instead of the group key and
    // fail with `NOT_AN_AGGREGATE` (code 215). Ordering by the grain expression
    // itself matches the GROUP BY key in both dialects.
    let mut time_order_expr: HashMap<&str, String> = HashMap::new();

    if let Some(time_col) = chart.time_column.as_deref() {
        let quoted_col = quote_ident(dialect, time_col)?;
        // Qualify the source column: an unqualified `t` inside `f(t) AS t` is
        // rewritten by ClickHouse's alias substitution (self-reference), so the
        // GROUP BY key no longer matches the SELECT expression (code 215).
        let qualified_col = format!("_calma_ds.{quoted_col}");
        let expr_sql = match chart.time_grain {
            Some(grain) => compile_time_grain(dialect, &qualified_col, grain),
            None => quoted_col.clone(),
        };
        select_items.push(format!("{expr_sql} AS {quoted_col}"));
        group_by_items.push(expr_sql.clone());
        time_order_expr.insert(time_col, expr_sql);
    }

    for dim in &chart.dimension_columns {
        let quoted_dim = quote_ident(dialect, dim)?;
        select_items.push(quoted_dim.clone());
        group_by_items.push(quoted_dim);
    }

    for metric_id in &chart.metric_ids {
        let metric = metric_map.get(metric_id.as_str()).ok_or_else(|| {
            BiError::NotFound(format!(
                "metric '{metric_id}' required by chart '{}' was not provided",
                chart.name
            ))
        })?;
        let alias_key = metric.name.to_ascii_lowercase();
        if !seen_metric_aliases.insert(alias_key) {
            return Err(BiError::Validation(format!(
                "duplicate metric alias '{}' in chart '{}'",
                metric.name, chart.name
            )));
        }
        let quoted_alias = quote_ident(dialect, &metric.name)?;
        let compiled_expr = compile_metric_expression(dialect, metric_id, metric)?;
        select_items.push(format!("{compiled_expr} AS {quoted_alias}"));
        metric_alias_by_id.insert(metric_id.as_str(), quoted_alias);
    }

    // 4. Bind dashboard/runtime filters via typed placeholders only.
    let filter_defs_by_id: HashSet<&str> =
        dashboard_filters.iter().map(|f| f.id.as_str()).collect();
    let mut runtime_map: HashMap<&str, &Value> = HashMap::new();
    for rf in runtime_filters {
        if !filter_defs_by_id.contains(rf.filter_id.as_str()) {
            return Err(BiError::Validation(format!(
                "unknown dashboard filter '{}'",
                rf.filter_id
            )));
        }
        runtime_map.insert(rf.filter_id.as_str(), &rf.value);
    }

    let dataset_tables = referenced_table_names(trimmed_dataset_sql, dialect);
    let mut where_clauses: Vec<String> = Vec::new();
    let mut params: Vec<QueryParam> = Vec::new();

    for def in dashboard_filters {
        let Some(effective_val) = runtime_map
            .get(def.id.as_str())
            .copied()
            .or(def.default_value.as_ref())
        else {
            continue;
        };
        if effective_val.is_null() {
            continue;
        }

        let col_sql = quote_ident(dialect, &def.column)?;
        let col_kind = resolve_column_kind(&def.column, &dataset_tables, known_tables);

        match def.operator {
            FilterOperator::Eq | FilterOperator::Gte | FilterOperator::Lte => {
                if effective_val.is_array() || effective_val.is_object() {
                    return Err(BiError::Validation(format!(
                        "filter '{}' expects a scalar value for operator {:?}",
                        def.id, def.operator
                    )));
                }
                let coerced = coerce_filter_value(&def.id, effective_val, col_kind)?;
                let placeholder = push_param(dialect, &mut params, coerced);
                let op = match def.operator {
                    FilterOperator::Eq => "=",
                    FilterOperator::Gte => ">=",
                    FilterOperator::Lte => "<=",
                    _ => unreachable!(),
                };
                where_clauses.push(format!("{col_sql} {op} {placeholder}"));
            }
            FilterOperator::In => {
                let arr = effective_val.as_array().ok_or_else(|| {
                    BiError::Validation(format!(
                        "filter '{}' expects an array value for operator 'in'",
                        def.id
                    ))
                })?;
                if arr.is_empty() {
                    continue;
                }
                let mut placeholders = Vec::with_capacity(arr.len());
                for item in arr {
                    let coerced = coerce_filter_value(&def.id, item, col_kind)?;
                    placeholders.push(push_param(dialect, &mut params, coerced));
                }
                where_clauses.push(format!("{col_sql} IN ({})", placeholders.join(", ")));
            }
            FilterOperator::Between => {
                let arr = effective_val.as_array().ok_or_else(|| {
                    BiError::Validation(format!(
                        "filter '{}' expects a 2-element array for operator 'between'",
                        def.id
                    ))
                })?;
                if arr.len() != 2 {
                    return Err(BiError::Validation(format!(
                        "filter '{}' expects exactly 2 values for operator 'between'",
                        def.id
                    )));
                }
                if arr[0].is_null() && arr[1].is_null() {
                    continue;
                }
                if arr[0].is_null() || arr[1].is_null() {
                    return Err(BiError::Validation(format!(
                        "filter '{}' requires both start and end values for operator 'between'",
                        def.id
                    )));
                }
                let lo = coerce_filter_value(&def.id, &arr[0], col_kind)?;
                let hi = coerce_filter_value(&def.id, &arr[1], col_kind)?;
                let lo_ph = push_param(dialect, &mut params, lo);
                let hi_ph = push_param(dialect, &mut params, hi);
                where_clauses.push(format!("{col_sql} BETWEEN {lo_ph} AND {hi_ph}"));
            }
        }
    }

    // 5. Assemble composed query.
    let mut sql = format!(
        "SELECT {} FROM ({}) AS _calma_ds",
        select_items.join(", "),
        trimmed_dataset_sql
    );

    if !where_clauses.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&where_clauses.join(" AND "));
    }

    if !chart.metric_ids.is_empty() && !group_by_items.is_empty() {
        sql.push_str(" GROUP BY ");
        sql.push_str(&group_by_items.join(", "));
    }

    if let Some(sort_specs) = chart.sort.as_deref() {
        if !sort_specs.is_empty() {
            let mut order_items = Vec::with_capacity(sort_specs.len());
            for spec in sort_specs {
                let col_sql = match metric_alias_by_id.get(spec.column.as_str()) {
                    Some(alias) => alias.clone(),
                    None => match time_order_expr.get(spec.column.as_str()) {
                        Some(expr) => expr.clone(),
                        None => quote_ident(dialect, &spec.column)?,
                    },
                };
                let dir = match spec.direction {
                    SortDirection::Asc => "ASC",
                    SortDirection::Desc => "DESC",
                };
                order_items.push(format!("{col_sql} {dir}"));
            }
            sql.push_str(" ORDER BY ");
            sql.push_str(&order_items.join(", "));
        }
    }

    let clamped_cap = max_rows_cap.clamp(1, 50_000);
    let limit = chart
        .limit
        .map(|l| l.clamp(1, clamped_cap))
        .unwrap_or(clamped_cap);
    sql.push_str(&format!(" LIMIT {limit}"));

    // 6. Final defense-in-depth AST check on the complete composed SQL (`FR-10a.5`).
    guard(&sql, dialect, known_tables, guard_is_admin).map_err(map_guard_error)?;

    Ok(CompiledChartQuery { sql, params })
}

#[cfg(test)]
mod tests {
    use calma_connector::{ConnectorEngine, DiscoveredColumn, EngineContext, LocalFileEngine};
    use calma_core::{ApiError, ErrorCode, QueryCaps, SecretString};
    use calma_store::ConnectorRecord;
    use serde_json::json;
    use std::fs::File;
    use std::io::Write;

    use super::*;
    use crate::models::ChartType;

    fn col(name: &str, data_type: &str) -> DiscoveredColumn {
        DiscoveredColumn {
            name: name.to_string(),
            data_type: data_type.to_string(),
            nullable: true,
            is_primary_key: false,
        }
    }

    fn table(name: &str, columns: Vec<DiscoveredColumn>) -> DiscoveredTable {
        DiscoveredTable {
            id: format!("tbl-{name}"),
            connector_id: "conn-1".to_string(),
            schema_name: "public".to_string(),
            name: name.to_string(),
            table_type: "table".to_string(),
            file_path: None,
            is_queryable: true,
            row_count: Some(100),
            columns,
            updated_at: "2026-12-22T00:00:00Z".to_string(),
        }
    }

    fn sample_dataset(sql: &str) -> DatasetDef {
        DatasetDef {
            name: "Orders".to_string(),
            description: None,
            connector_id: "conn-1".to_string(),
            sql: sql.to_string(),
            contract: None,
        }
    }

    fn sample_metric(name: &str, expr: &str, filter_sql: Option<&str>) -> MetricDef {
        MetricDef {
            name: name.to_string(),
            description: None,
            dataset_id: "ds-1".to_string(),
            expression: expr.to_string(),
            default_time_grain: None,
            filter_sql: filter_sql.map(ToString::to_string),
        }
    }

    fn sample_chart() -> ChartDef {
        ChartDef {
            name: "Monthly Revenue".to_string(),
            description: None,
            dataset_id: "ds-1".to_string(),
            chart_type: ChartType::Bar,
            metric_ids: vec!["m-rev".to_string()],
            dimension_columns: vec!["region".to_string()],
            time_column: Some("created_at".to_string()),
            time_grain: Some(TimeGrain::Month),
            limit: Some(500),
            sort: Some(vec![crate::models::SortSpec {
                column: "m-rev".to_string(),
                direction: SortDirection::Desc,
            }]),
            echarts_options: None,
        }
    }

    #[test]
    fn compiles_postgres_cte_time_grain_metric_filter_and_typed_params() {
        let tables = vec![table(
            "orders",
            vec![
                col("order_id", "uuid"),
                col("region", "character varying"),
                col("amount", "numeric"),
                col("order_date", "date"),
                col("created_at", "timestamp with time zone"),
                col("status", "text"),
            ],
        )];
        let dataset = sample_dataset(
            "WITH base AS (SELECT order_id, region, amount, order_date, created_at, status FROM orders) \
             SELECT * FROM base;",
        );
        let metric = sample_metric(
            "revenue",
            "SUM(amount) / NULLIF(COUNT(*), 0)",
            Some("status = 'paid'"),
        );
        let chart = sample_chart();
        let filters = vec![
            DashboardFilterDef {
                id: "region".into(),
                column: "region".into(),
                operator: FilterOperator::Eq,
                default_value: None,
            },
            DashboardFilterDef {
                id: "countries".into(),
                column: "region".into(),
                operator: FilterOperator::In,
                default_value: None,
            },
            DashboardFilterDef {
                id: "min_date".into(),
                column: "order_date".into(),
                operator: FilterOperator::Gte,
                default_value: None,
            },
            DashboardFilterDef {
                id: "created_range".into(),
                column: "created_at".into(),
                operator: FilterOperator::Between,
                default_value: None,
            },
            DashboardFilterDef {
                id: "order_id".into(),
                column: "order_id".into(),
                operator: FilterOperator::Eq,
                default_value: None,
            },
        ];
        let runtime = vec![
            RuntimeFilterInput {
                filter_id: "region".into(),
                value: json!("APAC' OR 1=1 --"),
            },
            RuntimeFilterInput {
                filter_id: "countries".into(),
                value: json!(["SG", "ID"]),
            },
            RuntimeFilterInput {
                filter_id: "min_date".into(),
                value: json!("2026-12-01"),
            },
            RuntimeFilterInput {
                filter_id: "created_range".into(),
                value: json!(["2026-12-01T00:00:00Z", "2026-12-31T23:59:59Z"]),
            },
            RuntimeFilterInput {
                filter_id: "order_id".into(),
                value: json!("550e8400-e29b-41d4-a716-446655440000"),
            },
        ];

        let compiled = compile_chart_query(
            SqlDialect::Postgres,
            &dataset,
            &[("m-rev", &metric)],
            &chart,
            &filters,
            &runtime,
            &tables,
            100,
            true,
            false,
        )
        .expect("compile postgres");

        assert!(compiled
            .sql
            .contains("DATE_TRUNC('month', _calma_ds.\"created_at\") AS \"created_at\""));
        assert!(compiled
            .sql
            .contains("SUM(amount) FILTER (WHERE status = 'paid')"));
        assert!(compiled
            .sql
            .contains("COUNT(*) FILTER (WHERE status = 'paid')"));
        assert!(compiled.sql.contains("FROM (WITH base AS"));
        assert!(compiled.sql.contains("\"region\" = $1"));
        assert!(compiled.sql.contains("\"region\" IN ($2, $3)"));
        assert!(compiled.sql.contains("\"order_date\" >= $4"));
        assert!(compiled.sql.contains("\"created_at\" BETWEEN $5 AND $6"));
        assert!(compiled.sql.contains("\"order_id\" = $7"));
        assert!(compiled.sql.contains("ORDER BY \"revenue\" DESC"));
        assert!(compiled.sql.contains("LIMIT 100")); // clamped by max_rows_cap=100
        assert!(!compiled.sql.contains("APAC' OR 1=1"));

        assert_eq!(compiled.params.len(), 7);
        assert_eq!(
            compiled.params[0],
            QueryParam::Text("APAC' OR 1=1 --".into())
        );
        assert_eq!(
            compiled.params[3],
            QueryParam::Date(NaiveDate::from_ymd_opt(2026, 12, 1).unwrap())
        );
        assert!(matches!(compiled.params[4], QueryParam::Timestamptz(_)));
        assert!(matches!(compiled.params[5], QueryParam::Timestamptz(_)));
        assert_eq!(
            compiled.params[6],
            QueryParam::Uuid(Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").unwrap())
        );
    }

    #[test]
    fn rejects_malformed_typed_filter_values_with_validation_error() {
        let tables = vec![table(
            "orders",
            vec![col("order_date", "date"), col("order_id", "uuid")],
        )];
        let dataset = sample_dataset("SELECT order_date, order_id FROM orders");
        let metric = sample_metric("cnt", "COUNT(*)", None);
        let chart = ChartDef {
            name: "Count".into(),
            description: None,
            dataset_id: "ds-1".into(),
            chart_type: ChartType::Kpi,
            metric_ids: vec!["m-cnt".into()],
            dimension_columns: vec![],
            time_column: None,
            time_grain: None,
            limit: None,
            sort: None,
            echarts_options: None,
        };
        let filters = vec![DashboardFilterDef {
            id: "d".into(),
            column: "order_date".into(),
            operator: FilterOperator::Gte,
            default_value: None,
        }];

        let err = compile_chart_query(
            SqlDialect::Postgres,
            &dataset,
            &[("m-cnt", &metric)],
            &chart,
            &filters,
            &[RuntimeFilterInput {
                filter_id: "d".into(),
                value: json!("not-a-date"),
            }],
            &tables,
            1_000,
            true,
            false,
        )
        .expect_err("malformed date must fail");

        let api_err: ApiError = err.into();
        assert_eq!(api_err.status, 400);
        assert_eq!(api_err.code, ErrorCode::ValidationError);
    }

    #[test]
    fn compiles_clickhouse_dialect_and_checks_param_placeholders_with_sqlguard() {
        let tables = vec![table(
            "events",
            vec![
                col("region", "String"),
                col("amount", "Float64"),
                col("created_at", "DateTime"),
                col("event_date", "Date"),
                col("event_id", "UUID"),
                col("active", "Bool"),
            ],
        )];
        let dataset = sample_dataset("SELECT * FROM events");
        let metric = sample_metric("revenue", "SUM(amount)", Some("active = true"));
        let chart = sample_chart();
        let filters = vec![
            DashboardFilterDef {
                id: "region".into(),
                column: "region".into(),
                operator: FilterOperator::Eq,
                default_value: None,
            },
            DashboardFilterDef {
                id: "day".into(),
                column: "event_date".into(),
                operator: FilterOperator::Lte,
                default_value: None,
            },
            DashboardFilterDef {
                id: "id".into(),
                column: "event_id".into(),
                operator: FilterOperator::Eq,
                default_value: None,
            },
            DashboardFilterDef {
                id: "active".into(),
                column: "active".into(),
                operator: FilterOperator::Eq,
                default_value: None,
            },
        ];
        let runtime = vec![
            RuntimeFilterInput {
                filter_id: "region".into(),
                value: json!("APAC"),
            },
            RuntimeFilterInput {
                filter_id: "day".into(),
                value: json!("2026-12-20"),
            },
            RuntimeFilterInput {
                filter_id: "id".into(),
                value: json!("550e8400-e29b-41d4-a716-446655440000"),
            },
            RuntimeFilterInput {
                filter_id: "active".into(),
                value: json!(true),
            },
        ];

        let compiled = compile_chart_query(
            SqlDialect::ClickHouse,
            &dataset,
            &[("m-rev", &metric)],
            &chart,
            &filters,
            &runtime,
            &tables,
            1_000,
            true,
            false,
        )
        .expect("compile clickhouse");

        assert!(compiled
            .sql
            .contains("toStartOfMonth(_calma_ds.`created_at`) AS `created_at`"));
        assert!(compiled.sql.contains("sumIf(amount, active = true)"));
        assert!(compiled.sql.contains("`region` = {calma_p0:String}"));
        assert!(compiled.sql.contains("`event_date` <= {calma_p1:Date}"));
        assert!(compiled.sql.contains("`event_id` = {calma_p2:UUID}"));
        assert!(compiled.sql.contains("`active` = {calma_p3:Bool}"));
        assert!(compiled.sql.contains("ORDER BY `revenue` DESC"));

        // Verify COUNT(*), COUNT(DISTINCT), and existing sumIf combinators.
        let count_star = compile_metric_expression(
            SqlDialect::ClickHouse,
            "m-cnt",
            &sample_metric("orders", "COUNT(*)", Some("active = true")),
        )
        .expect("clickhouse count(*)");
        assert_eq!(count_star, "countIf(active = true)");

        let count_distinct = compile_metric_expression(
            SqlDialect::ClickHouse,
            "m-uniq",
            &sample_metric("users", "COUNT(DISTINCT event_id)", Some("active = true")),
        )
        .expect("clickhouse count distinct");
        assert_eq!(count_distinct, "uniqExactIf(event_id, active = true)");

        let merged_if = compile_metric_expression(
            SqlDialect::ClickHouse,
            "m-sum-if",
            &sample_metric(
                "paid",
                "sumIf(amount, status = 'paid')",
                Some("active = true"),
            ),
        )
        .expect("clickhouse merge sumIf");
        assert_eq!(
            merged_if,
            "sumIf(amount, (status = 'paid') AND (active = true))"
        );
    }

    /// Regression (found by the real ClickHouse 24.8 container test, CI run
    /// 50987053670): the SELECT list aliases the grain expression with the
    /// *source column name* — `toStartOfDay(order_date) AS order_date`. Because
    /// the alias collides with the column, ClickHouse resolves the bare name to
    /// the underlying column (default `prefer_column_name_to_alias=1`), so
    /// `ORDER BY order_date` no longer matches the GROUP BY key and the query
    /// fails with `Column _calma_ds.order_date is not under aggregate function
    /// and not in GROUP BY keys` (code 215, `NOT_AN_AGGREGATE`).
    /// ORDER BY must therefore use the grain expression itself.
    #[test]
    fn order_by_time_column_uses_the_grain_expression_not_the_aliased_column() {
        let tables = vec![table(
            "raw_orders",
            vec![
                col("region", "String"),
                col("amount", "Float64"),
                col("order_date", "DateTime"),
            ],
        )];
        let dataset = sample_dataset("SELECT region, amount, order_date FROM raw_orders FINAL");
        let metric = sample_metric("GMV", "SUM(amount)", None);
        let chart = ChartDef {
            name: "Sales GMV by Day and Region".into(),
            description: None,
            dataset_id: "ds-1".into(),
            chart_type: ChartType::Bar,
            metric_ids: vec!["m-rev".into()],
            dimension_columns: vec!["region".into()],
            time_column: Some("order_date".into()),
            time_grain: Some(TimeGrain::Day),
            limit: None,
            sort: Some(vec![
                crate::models::SortSpec {
                    column: "order_date".into(),
                    direction: SortDirection::Asc,
                },
                crate::models::SortSpec {
                    column: "region".into(),
                    direction: SortDirection::Asc,
                },
            ]),
            echarts_options: None,
        };

        let clickhouse = compile_chart_query(
            SqlDialect::ClickHouse,
            &dataset,
            &[("m-rev", &metric)],
            &chart,
            &[],
            &[],
            &tables,
            1_000,
            true,
            false,
        )
        .expect("compile clickhouse");

        assert!(clickhouse
            .sql
            .contains("toStartOfDay(_calma_ds.`order_date`) AS `order_date`"));
        assert!(clickhouse
            .sql
            .contains("GROUP BY toStartOfDay(_calma_ds.`order_date`), `region`"));
        assert!(clickhouse
            .sql
            .contains("ORDER BY toStartOfDay(_calma_ds.`order_date`) ASC, `region` ASC"));
        assert!(
            !clickhouse.sql.contains("ORDER BY `order_date`"),
            "ORDER BY must not reference the raw time column: {}",
            clickhouse.sql
        );

        // Postgres resolves a bare name to the output alias, but the grain
        // expression is the group key there too, so the same shape is emitted.
        let postgres = compile_chart_query(
            SqlDialect::Postgres,
            &dataset,
            &[("m-rev", &metric)],
            &chart,
            &[],
            &[],
            &tables,
            1_000,
            true,
            false,
        )
        .expect("compile postgres");

        assert!(postgres
            .sql
            .contains("DATE_TRUNC('day', _calma_ds.\"order_date\") AS \"order_date\""));
        assert!(postgres
            .sql
            .contains("ORDER BY DATE_TRUNC('day', _calma_ds.\"order_date\") ASC, \"region\" ASC"));
    }

    #[test]
    fn probes_sqlparser_063_clickhouse_param_types_and_final_modifier() {
        let tables = vec![table("raw_orders", vec![col("id", "Int64")])];

        for placeholder in [
            "{calma_p0:String}",
            "{calma_p0:Int64}",
            "{calma_p0:Float64}",
            "{calma_p0:Bool}",
            "{calma_p0:Date}",
            "{calma_p0:DateTime}",
            "{calma_p0:DateTime64(6)}",
            "{calma_p0:UUID}",
        ] {
            let sql = format!("SELECT id FROM raw_orders WHERE id = {placeholder}");
            let res = guard(&sql, SqlDialect::ClickHouse, &tables, true);
            assert!(
                res.is_ok(),
                "sqlguard rejected ClickHouse placeholder '{placeholder}': {res:?}"
            );
        }

        // Document verified sqlparser 0.63.0 ClickHouseDialect behavior:
        // - Unaliased `FROM raw_orders FINAL` passes (parsed as implicit alias).
        // - Aliased `FROM raw_orders AS o FINAL` is rejected by sqlparser 0.63.0.
        assert!(guard(
            "SELECT id FROM raw_orders FINAL",
            SqlDialect::ClickHouse,
            &tables,
            true,
        )
        .is_ok());
        assert!(guard(
            "SELECT o.id FROM raw_orders AS o FINAL",
            SqlDialect::ClickHouse,
            &tables,
            true,
        )
        .is_err());

        // `sqlparser 0.63.0` ClickHouseDialect also leaves `supports_filter_during_aggregation()`
        // as `false`, which is why the compiler emits native ClickHouse `-If` combinators.
        assert!(guard(
            "SELECT SUM(id) FILTER (WHERE id > 0) FROM raw_orders",
            SqlDialect::ClickHouse,
            &tables,
            true,
        )
        .is_err());
    }

    #[tokio::test]
    async fn compiles_and_executes_local_file_with_injection_attempt_bound_safely() {
        let dir = tempfile::tempdir().expect("tempdir");
        let csv_path = dir.path().join("orders.csv");
        {
            let mut f = File::create(&csv_path).expect("create csv");
            writeln!(f, "region,amount,order_date").unwrap();
            writeln!(f, "APAC,100,2026-12-01").unwrap();
            writeln!(f, "APAC,200,2026-12-05").unwrap();
            writeln!(f, "EMEA,500,2026-12-10").unwrap();
        }
        let table = calma_connector::materialize_uploaded_file(
            &csv_path,
            calma_connector::UploadFormat::Csv,
            &dir.path().join("parquet"),
            "conn-local",
            "tbl-1",
            "orders",
        )
        .await
        .expect("materialize");

        let dataset = sample_dataset("SELECT region, amount, order_date FROM orders");
        let metric = sample_metric("revenue", "SUM(amount)", Some("amount >= 100"));
        let chart = ChartDef {
            name: "Revenue by Region".into(),
            description: None,
            dataset_id: "ds-1".into(),
            chart_type: ChartType::Bar,
            metric_ids: vec!["m-rev".into()],
            dimension_columns: vec!["region".into()],
            time_column: None,
            time_grain: None,
            limit: Some(10),
            sort: None,
            echarts_options: None,
        };
        let filters = vec![DashboardFilterDef {
            id: "region".into(),
            column: "region".into(),
            operator: FilterOperator::Eq,
            default_value: None,
        }];

        let tables = vec![table];
        let connector = ConnectorRecord {
            id: "conn-local".into(),
            name: "Local".into(),
            connector_type: "local_file".into(),
            host: None,
            port: None,
            database_name: None,
            schema_name: None,
            username: None,
            password_ciphertext: None,
            password_nonce: None,
            key_id: None,
            tls: false,
            status: "connected".into(),
            last_error: None,
            last_tested_at: None,
            created_by: "u-1".into(),
            created_at: "2026-12-22T00:00:00Z".into(),
            updated_at: "2026-12-22T00:00:00Z".into(),
        };
        let ctx = EngineContext::new(&connector, SecretString::new(String::new()), None)
            .with_tables(&tables);
        let engine = LocalFileEngine::new();
        let caps = QueryCaps::new(10_000, 100, 1_048_576);

        // Normal runtime filter returns exact aggregated row.
        let ok = compile_chart_query(
            SqlDialect::LocalFile,
            &dataset,
            &[("m-rev", &metric)],
            &chart,
            &filters,
            &[RuntimeFilterInput {
                filter_id: "region".into(),
                value: json!("APAC"),
            }],
            &tables,
            100,
            true,
            false,
        )
        .expect("compile valid");
        let outcome = engine
            .execute_parameterized(&ctx, &ok.sql, &ok.params, &caps)
            .await
            .expect("execute valid");
        assert_eq!(outcome.row_count, 1);
        assert_eq!(outcome.rows[0], vec![json!("APAC"), json!(300)]);

        // SQL injection string stays bound and yields 0 forged rows.
        let inj = compile_chart_query(
            SqlDialect::LocalFile,
            &dataset,
            &[("m-rev", &metric)],
            &chart,
            &filters,
            &[RuntimeFilterInput {
                filter_id: "region".into(),
                value: json!("APAC' OR 1=1 --"),
            }],
            &tables,
            100,
            true,
            false,
        )
        .expect("compile injection");
        let forged = engine
            .execute_parameterized(&ctx, &inj.sql, &inj.params, &caps)
            .await
            .expect("execute injection");
        assert_eq!(forged.row_count, 0);
    }

    #[test]
    fn validate_asset_sql_at_commit_and_compiler_block_injection_and_denied_functions() {
        let bad_metric = AssetPayload::Metric(sample_metric(
            "evil",
            "SUM(x)) ; DROP TABLE orders --",
            None,
        ));
        let err = validate_asset_sql_at_commit(&bad_metric, SqlDialect::Postgres, &[], true)
            .expect_err("metric injection must fail");
        let api_err: ApiError = err.into();
        assert_eq!(api_err.status, 400);
        assert_eq!(api_err.code, ErrorCode::QueryNotReadOnly);

        let bad_pg_ds = AssetPayload::Dataset(sample_dataset("SELECT pg_read_file('/etc/passwd')"));
        let err = validate_asset_sql_at_commit(&bad_pg_ds, SqlDialect::Postgres, &[], true)
            .expect_err("pg_read_file must fail");
        assert_eq!(ApiError::from(err).code, ErrorCode::QueryNotReadOnly);

        let bad_ch_ds = AssetPayload::Dataset(sample_dataset(
            "SELECT * FROM url('http://169.254.169.254/latest/meta-data', 'TSV', 'x String')",
        ));
        let err = validate_asset_sql_at_commit(&bad_ch_ds, SqlDialect::ClickHouse, &[], true)
            .expect_err("ClickHouse url() must fail");
        assert_eq!(ApiError::from(err).code, ErrorCode::QueryNotReadOnly);

        // Chart compiler also rejects bad metric expression.
        let ds = sample_dataset("SELECT x FROM orders");
        let metric = sample_metric("evil", "SUM(x)) ; DROP TABLE orders --", None);
        let chart = ChartDef {
            name: "Bad".into(),
            description: None,
            dataset_id: "ds-1".into(),
            chart_type: ChartType::Kpi,
            metric_ids: vec!["m-evil".into()],
            dimension_columns: vec![],
            time_column: None,
            time_grain: None,
            limit: None,
            sort: None,
            echarts_options: None,
        };
        let err = compile_chart_query(
            SqlDialect::Postgres,
            &ds,
            &[("m-evil", &metric)],
            &chart,
            &[],
            &[],
            &[],
            100,
            false,
            true,
        )
        .expect_err("compile must reject metric injection");
        assert_eq!(ApiError::from(err).code, ErrorCode::QueryNotReadOnly);
    }

    #[test]
    fn classifies_and_coerces_parameterized_postgres_timestamps_with_and_without_tz() {
        assert_eq!(
            classify_column_type("timestamp(6) with time zone"),
            ColumnKind::Timestamptz
        );
        assert_eq!(
            classify_column_type("timestamp(3) with time zone"),
            ColumnKind::Timestamptz
        );
        assert_eq!(
            classify_column_type("timestamp(3) without time zone"),
            ColumnKind::Timestamp
        );

        let ts_tz_6 = coerce_filter_value(
            "ts6",
            &json!("2026-12-01T12:34:56Z"),
            Some(classify_column_type("timestamp(6) with time zone")),
        )
        .expect("timestamp(6) with time zone coerces to Timestamptz");
        assert!(matches!(ts_tz_6, QueryParam::Timestamptz(_)));

        let ts_tz_3_date = coerce_filter_value(
            "ts3",
            &json!("2026-12-01"),
            Some(classify_column_type("timestamp(3) with time zone")),
        )
        .expect("date coerces to midnight UTC Timestamptz");
        assert_eq!(
            ts_tz_3_date,
            QueryParam::Timestamptz(
                NaiveDate::from_ymd_opt(2026, 12, 1)
                    .unwrap()
                    .and_time(NaiveTime::MIN)
                    .and_utc()
            )
        );

        let ts_naive_3 = coerce_filter_value(
            "ts_naive",
            &json!("2026-12-01"),
            Some(classify_column_type("timestamp(3) without time zone")),
        )
        .expect("timestamp(3) without time zone coerces to Timestamp");
        assert_eq!(
            ts_naive_3,
            QueryParam::Timestamp(
                NaiveDate::from_ymd_opt(2026, 12, 1)
                    .unwrap()
                    .and_time(NaiveTime::MIN)
            )
        );
    }

    #[test]
    fn resolve_column_kind_does_not_widen_to_unrelated_tables_when_dataset_misses() {
        let unrelated_users = table("users", vec![col("tenant_id", "uuid")]);
        let dataset_tables = HashSet::from(["orders".to_string()]);

        assert_eq!(
            resolve_column_kind(
                "tenant_id",
                &dataset_tables,
                std::slice::from_ref(&unrelated_users)
            ),
            None
        );

        // End-to-end compile keeps tenant_id="acme" as QueryParam::Text instead of failing UUID coercion.
        let ds = sample_dataset("SELECT tenant_id, amount FROM orders");
        let metric = sample_metric("total", "SUM(amount)", None);
        let chart = ChartDef {
            name: "Total".into(),
            description: None,
            dataset_id: "ds-1".into(),
            chart_type: ChartType::Kpi,
            metric_ids: vec!["m-total".into()],
            dimension_columns: vec![],
            time_column: None,
            time_grain: None,
            limit: None,
            sort: None,
            echarts_options: None,
        };
        let filters = vec![DashboardFilterDef {
            id: "tenant".into(),
            column: "tenant_id".into(),
            operator: FilterOperator::Eq,
            default_value: None,
        }];
        let compiled = compile_chart_query(
            SqlDialect::Postgres,
            &ds,
            &[("m-total", &metric)],
            &chart,
            &filters,
            &[RuntimeFilterInput {
                filter_id: "tenant".into(),
                value: json!("acme"),
            }],
            &[unrelated_users],
            100,
            false,
            true,
        )
        .expect("must not coerce tenant_id from unrelated users table");
        assert_eq!(compiled.params, vec![QueryParam::Text("acme".into())]);
    }
    #[test]
    fn clickhouse_quote_ident_rejects_backslash() {
        let err = quote_ident(SqlDialect::ClickHouse, "a\\").expect_err("backslash rejected");
        assert!(matches!(err, BiError::Validation(_)));
        assert_eq!(
            quote_ident(SqlDialect::ClickHouse, "a`b").unwrap(),
            "`a``b`"
        );
        assert_eq!(quote_ident(SqlDialect::Postgres, "a\\").unwrap(), "\"a\\\"");
    }

    #[test]
    fn chart_echarts_options_reject_html() {
        let mut chart = sample_chart();
        chart.echarts_options = Some(
            json!({"color": ["#5470c6"], "legend": {"top": 0}, "tooltip": {"formatter": "{b}: {c}"}})
                .as_object()
                .cloned()
                .unwrap(),
        );
        validate_chart_echarts_options(&chart).expect("plain options allowed");

        for bad in [
            json!({"tooltip": {"formatter": "<img src=x onerror=alert(1)>"}}),
            json!({"series": [{"label": {"formatter": "a>b"}}]}),
            json!({"<k>": 1}),
        ] {
            chart.echarts_options = Some(bad.as_object().cloned().unwrap());
            let err = validate_chart_echarts_options(&chart).expect_err("html rejected");
            assert!(matches!(err, BiError::Validation(_)));
            let err = validate_asset_sql_at_commit(
                &AssetPayload::Chart(chart.clone()),
                SqlDialect::Postgres,
                &[],
                true,
            )
            .expect_err("commit-time validation rejects html");
            assert!(matches!(err, BiError::Validation(_)));
        }
    }
}
