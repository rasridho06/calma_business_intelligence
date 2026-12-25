//! Candidate-tree reference integrity (`EC-7`) and ClickHouse `ReplacingMergeTree` warnings (`FR-11`).

use std::collections::{BTreeSet, HashMap, HashSet};

use calma_store::{AssetKind, SyncPipeline};
use serde_json::{json, Value};
use sqlparser::ast::{Expr, SelectItem, SetExpr, Statement};
use sqlparser::dialect::{ClickHouseDialect, Dialect, GenericDialect, PostgreSqlDialect};
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, Tokenizer};

use crate::error::BiError;
use crate::models::{AssetPayload, DatasetDef};

fn extract_explicit_select_columns(sql: &str) -> Option<HashSet<String>> {
    let dialects: [&dyn Dialect; 3] = [
        &GenericDialect {},
        &PostgreSqlDialect {},
        &ClickHouseDialect {},
    ];
    let stmts = dialects
        .iter()
        .find_map(|d| Parser::parse_sql(*d, sql).ok())?;
    if stmts.len() != 1 {
        return None;
    }
    let Statement::Query(query) = &stmts[0] else {
        return None;
    };
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    if select.projection.is_empty() {
        return None;
    }

    let mut cols = HashSet::new();
    for item in &select.projection {
        match item {
            SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(_, _) => return None,
            SelectItem::ExprWithAlias { alias, .. } => {
                cols.insert(alias.value.to_ascii_lowercase());
            }
            SelectItem::ExprWithAliases { aliases, .. } => {
                for alias in aliases {
                    cols.insert(alias.value.to_ascii_lowercase());
                }
            }
            SelectItem::UnnamedExpr(Expr::Identifier(ident)) => {
                cols.insert(ident.value.to_ascii_lowercase());
            }
            SelectItem::UnnamedExpr(Expr::CompoundIdentifier(parts)) => {
                let last = parts.last()?;
                cols.insert(last.value.to_ascii_lowercase());
            }
            SelectItem::UnnamedExpr(_) => return None,
        }
    }
    Some(cols)
}

/// Validates all cross-asset references across a candidate workspace tree (`EC-7`).
///
/// Checks:
/// - Dataset -> Connector exists in `existing_connector_ids`
/// - Metric -> Dataset exists
/// - Chart -> Dataset exists, every `metricIds` entry exists and shares `chart.dataset_id`,
///   and static explicit `SELECT` projection aliases cover `dimensionColumns` / `timeColumn`
/// - Dashboard -> every `layout[].chartId` exists
///
/// Returns `BiError::Conflict` with `details.blockingDependents` when references break.
pub fn validate_workspace_integrity(
    assets: &HashMap<(AssetKind, String), AssetPayload>,
    existing_connector_ids: &HashSet<String>,
) -> Result<(), BiError> {
    let mut keys: Vec<&(AssetKind, String)> = assets.keys().collect();
    keys.sort_by(|a, b| (a.0.as_str(), a.1.as_str()).cmp(&(b.0.as_str(), b.1.as_str())));

    let mut dataset_cols_cache: HashMap<&str, Option<HashSet<String>>> = HashMap::new();
    let mut issues: Vec<Value> = Vec::new();
    let mut blocking: BTreeSet<String> = BTreeSet::new();

    let mut push_issue = |asset_type: AssetKind,
                          asset_id: &str,
                          missing_type: &str,
                          missing_id: &str,
                          reason: String| {
        blocking.insert(format!("{}:{asset_id}", asset_type.as_str()));
        issues.push(json!({
            "assetType": asset_type.as_str(),
            "assetId": asset_id,
            "missingType": missing_type,
            "missingId": missing_id,
            "reason": reason,
        }));
    };

    for (asset_type, asset_id) in keys {
        let Some(payload) = assets.get(&(*asset_type, asset_id.clone())) else {
            continue;
        };
        match payload {
            AssetPayload::Dataset(ds) => {
                if !existing_connector_ids.contains(&ds.connector_id) {
                    push_issue(
                        AssetKind::Dataset,
                        asset_id,
                        "connector",
                        &ds.connector_id,
                        format!("connector '{}' does not exist", ds.connector_id),
                    );
                }
            }
            AssetPayload::Metric(m) => {
                if !matches!(
                    assets.get(&(AssetKind::Dataset, m.dataset_id.clone())),
                    Some(AssetPayload::Dataset(_))
                ) {
                    push_issue(
                        AssetKind::Metric,
                        asset_id,
                        "dataset",
                        &m.dataset_id,
                        format!("dataset '{}' does not exist", m.dataset_id),
                    );
                }
            }
            AssetPayload::Chart(c) => {
                let ds_opt = match assets.get(&(AssetKind::Dataset, c.dataset_id.clone())) {
                    Some(AssetPayload::Dataset(ds)) => Some(ds),
                    _ => None,
                };
                if ds_opt.is_none() {
                    push_issue(
                        AssetKind::Chart,
                        asset_id,
                        "dataset",
                        &c.dataset_id,
                        format!("dataset '{}' does not exist", c.dataset_id),
                    );
                }

                let mut metric_names = HashSet::new();
                for mid in &c.metric_ids {
                    metric_names.insert(mid.to_ascii_lowercase());
                    match assets.get(&(AssetKind::Metric, mid.clone())) {
                        Some(AssetPayload::Metric(m)) => {
                            metric_names.insert(m.name.to_ascii_lowercase());
                            if m.dataset_id != c.dataset_id {
                                push_issue(
                                    AssetKind::Chart,
                                    asset_id,
                                    "metric",
                                    mid,
                                    format!(
                                        "metric '{mid}' belongs to dataset '{}', not '{}'",
                                        m.dataset_id, c.dataset_id
                                    ),
                                );
                            }
                        }
                        _ => {
                            push_issue(
                                AssetKind::Chart,
                                asset_id,
                                "metric",
                                mid,
                                format!("metric '{mid}' does not exist"),
                            );
                        }
                    }
                }

                if let Some(ds) = ds_opt {
                    let cols_opt = dataset_cols_cache
                        .entry(c.dataset_id.as_str())
                        .or_insert_with(|| extract_explicit_select_columns(&ds.sql));
                    if let Some(cols) = cols_opt {
                        let ds_id = c.dataset_id.as_str();
                        for (label, col) in c
                            .dimension_columns
                            .iter()
                            .map(|col| ("column", col.as_str()))
                            .chain(c.time_column.as_deref().map(|tc| ("time column", tc)))
                        {
                            if !cols.contains(&col.to_ascii_lowercase()) {
                                push_issue(
                                    AssetKind::Chart,
                                    asset_id,
                                    "column",
                                    col,
                                    format!("{label} '{col}' is missing from dataset '{ds_id}' SELECT projection"),
                                );
                            }
                        }
                        for s in c.sort.iter().flatten() {
                            let lower = s.column.to_ascii_lowercase();
                            if !cols.contains(&lower) && !metric_names.contains(&lower) {
                                push_issue(
                                    AssetKind::Chart,
                                    asset_id,
                                    "column",
                                    &s.column,
                                    format!(
                                        "sort column '{}' is missing from dataset '{ds_id}' SELECT projection and metrics",
                                        s.column
                                    ),
                                );
                            }
                        }
                    }
                }
            }
            AssetPayload::Dashboard(d) => {
                for item in &d.layout {
                    if !matches!(
                        assets.get(&(AssetKind::Chart, item.chart_id.clone())),
                        Some(AssetPayload::Chart(_))
                    ) {
                        push_issue(
                            AssetKind::Dashboard,
                            asset_id,
                            "chart",
                            &item.chart_id,
                            format!("chart '{}' does not exist", item.chart_id),
                        );
                    }
                }
            }
        }
    }

    if issues.is_empty() {
        return Ok(());
    }

    let blocking_dependents: Vec<String> = blocking.into_iter().collect();
    Err(BiError::Conflict {
        message: format!(
            "workspace integrity check failed for: {}",
            blocking_dependents.join(", ")
        ),
        details: json!({
            "blockingDependents": blocking_dependents,
            "issues": issues,
        }),
    })
}

const CLAUSE_KEYWORDS: &[&str] = &[
    "WHERE",
    "GROUP",
    "ORDER",
    "LIMIT",
    "HAVING",
    "JOIN",
    "LEFT",
    "RIGHT",
    "INNER",
    "OUTER",
    "FULL",
    "CROSS",
    "SEMI",
    "ANTI",
    "ANY",
    "ALL",
    "ASOF",
    "GLOBAL",
    "PREWHERE",
    "SETTINGS",
    "UNION",
    "EXCEPT",
    "INTERSECT",
    "ON",
    "USING",
    "FORMAT",
    "INTO",
    "ARRAY",
    "WINDOW",
    "QUALIFY",
    "SAMPLE",
];

fn is_clause_keyword(word: &str) -> bool {
    let upper = word.to_ascii_uppercase();
    CLAUSE_KEYWORDS.contains(&upper.as_str())
}

fn is_unquoted_keyword(token: &Token, kw: &str) -> bool {
    matches!(
        token,
        Token::Word(w) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(kw)
    )
}

fn table_has_final(tokens: &[Token], mut idx: usize) -> bool {
    if idx >= tokens.len() {
        return false;
    }
    if is_unquoted_keyword(&tokens[idx], "FINAL") {
        return true;
    }
    if is_unquoted_keyword(&tokens[idx], "AS") {
        idx += 1;
        if matches!(tokens.get(idx), Some(Token::Word(_))) {
            idx += 1;
            return tokens
                .get(idx)
                .is_some_and(|t| is_unquoted_keyword(t, "FINAL"));
        }
        return false;
    }
    if let Token::Word(w) = &tokens[idx] {
        if w.quote_style.is_some() || !is_clause_keyword(&w.value) {
            return tokens
                .get(idx + 1)
                .is_some_and(|t| is_unquoted_keyword(t, "FINAL"));
        }
    }
    false
}

/// Returns warnings when a dataset queries a Calma-managed ClickHouse `ReplacingMergeTree`
/// target table without `FINAL` or an `argMax` aggregation pattern (`FR-11`).
pub fn detect_replacing_merge_tree_warnings(
    dataset: &DatasetDef,
    pipelines: &[SyncPipeline],
) -> Vec<String> {
    let relevant: Vec<&SyncPipeline> = pipelines
        .iter()
        .filter(|p| p.target_connector_id == dataset.connector_id)
        .collect();
    if relevant.is_empty() {
        return Vec::new();
    }

    let Ok(raw_tokens) = Tokenizer::new(&ClickHouseDialect {}, &dataset.sql).tokenize() else {
        return Vec::new();
    };
    let tokens: Vec<Token> = raw_tokens
        .into_iter()
        .filter(|t| !matches!(t, Token::Whitespace(_)))
        .collect();

    let has_argmax = tokens.windows(2).any(|w| {
        matches!(&w[0], Token::Word(word) if word.value.eq_ignore_ascii_case("argmax"))
            && matches!(w[1], Token::LParen)
    });

    let mut warnings = Vec::new();
    for pipeline in relevant {
        let mut found_unprotected = false;
        let mut i = 0;
        while i < tokens.len() {
            if is_unquoted_keyword(&tokens[i], "FROM") || is_unquoted_keyword(&tokens[i], "JOIN") {
                let mut pos = i + 1;
                if let Some(Token::Word(first)) = tokens.get(pos) {
                    let matched_end = if matches!(tokens.get(pos + 1), Some(Token::Period)) {
                        match tokens.get(pos + 2) {
                            Some(Token::Word(second))
                                if first.value.eq_ignore_ascii_case(&pipeline.target_database)
                                    && second
                                        .value
                                        .eq_ignore_ascii_case(&pipeline.target_table) =>
                            {
                                Some(pos + 3)
                            }
                            _ => None,
                        }
                    } else if first.value.eq_ignore_ascii_case(&pipeline.target_table) {
                        Some(pos + 1)
                    } else {
                        None
                    };

                    if let Some(after_table) = matched_end {
                        if !table_has_final(&tokens, after_table) {
                            found_unprotected = true;
                        }
                        pos = after_table;
                    }
                }
                i = pos;
                continue;
            }
            i += 1;
        }

        if found_unprotected && !has_argmax {
            warnings.push(format!(
                "Dataset queries Calma-managed ReplacingMergeTree table '{}.{}' (pipeline '{}') without FINAL or argMax; unmerged duplicate rows may appear.",
                pipeline.target_database, pipeline.target_table, pipeline.name
            ));
        }
    }

    warnings
}

#[cfg(test)]
mod tests {
    use calma_store::{SchemaPolicy, SyncMode};

    use super::*;
    use crate::models::{ChartDef, ChartType, DashboardDef, DashboardLayoutItem, MetricDef};

    fn sample_dataset(connector_id: &str, sql: &str) -> AssetPayload {
        AssetPayload::Dataset(DatasetDef {
            name: "Orders".into(),
            description: None,
            connector_id: connector_id.into(),
            sql: sql.into(),
            contract: None,
        })
    }

    fn sample_metric(dataset_id: &str) -> AssetPayload {
        AssetPayload::Metric(MetricDef {
            name: "GMV".into(),
            description: None,
            dataset_id: dataset_id.into(),
            expression: "SUM(amount)".into(),
            default_time_grain: None,
            filter_sql: None,
        })
    }

    fn sample_chart(dataset_id: &str, metric_ids: Vec<&str>, dims: Vec<&str>) -> AssetPayload {
        AssetPayload::Chart(ChartDef {
            name: "Revenue".into(),
            description: None,
            dataset_id: dataset_id.into(),
            chart_type: ChartType::Bar,
            metric_ids: metric_ids.into_iter().map(String::from).collect(),
            dimension_columns: dims.into_iter().map(String::from).collect(),
            time_column: None,
            time_grain: None,
            limit: None,
            sort: None,
            echarts_options: None,
        })
    }

    fn sample_dashboard(chart_ids: Vec<&str>) -> AssetPayload {
        AssetPayload::Dashboard(DashboardDef {
            title: "Sales".into(),
            description: None,
            layout: chart_ids
                .into_iter()
                .enumerate()
                .map(|(idx, id)| DashboardLayoutItem {
                    chart_id: id.into(),
                    x: (idx * 6) as i32,
                    y: 0,
                    w: 6,
                    h: 4,
                })
                .collect(),
            filters: vec![],
        })
    }

    #[test]
    fn integrity_valid_workspace_passes() {
        let mut assets = HashMap::new();
        assets.insert(
            (AssetKind::Dataset, "orders".into()),
            sample_dataset("pg-1", "SELECT id, region, amount FROM raw_orders"),
        );
        assets.insert((AssetKind::Metric, "gmv".into()), sample_metric("orders"));
        assets.insert(
            (AssetKind::Chart, "rev".into()),
            sample_chart("orders", vec!["gmv"], vec!["region"]),
        );
        assets.insert(
            (AssetKind::Dashboard, "sales".into()),
            sample_dashboard(vec!["rev"]),
        );
        let connectors: HashSet<String> = ["pg-1".to_string()].into_iter().collect();
        validate_workspace_integrity(&assets, &connectors).expect("valid workspace");
    }

    #[test]
    fn integrity_catches_broken_dataset_metric_chart_and_connector_refs() {
        // Delete dataset while metric & chart still reference it.
        let mut assets = HashMap::new();
        assets.insert((AssetKind::Metric, "gmv".into()), sample_metric("orders"));
        assets.insert(
            (AssetKind::Chart, "rev".into()),
            sample_chart("orders", vec!["gmv"], vec!["region"]),
        );
        let err = validate_workspace_integrity(&assets, &HashSet::new()).expect_err("broken refs");
        match err {
            BiError::Conflict { details, .. } => {
                let deps = details["blockingDependents"]
                    .as_array()
                    .expect("blockingDependents");
                let dep_strs: Vec<&str> = deps.iter().filter_map(|v| v.as_str()).collect();
                assert!(dep_strs.contains(&"metric:gmv"));
                assert!(dep_strs.contains(&"chart:rev"));
            }
            other => panic!("expected Conflict, got {other:?}"),
        }

        // Metric dataset_id mismatch on chart.
        let mut mismatch = HashMap::new();
        mismatch.insert(
            (AssetKind::Dataset, "orders".into()),
            sample_dataset("pg-1", "SELECT region, amount FROM orders"),
        );
        mismatch.insert(
            (AssetKind::Dataset, "users".into()),
            sample_dataset("pg-1", "SELECT region, amount FROM users"),
        );
        mismatch.insert(
            (AssetKind::Metric, "user_cnt".into()),
            sample_metric("users"),
        );
        mismatch.insert(
            (AssetKind::Chart, "rev".into()),
            sample_chart("orders", vec!["user_cnt"], vec!["region"]),
        );
        let connectors: HashSet<String> = ["pg-1".to_string()].into_iter().collect();
        let err = validate_workspace_integrity(&mismatch, &connectors).expect_err("mismatch");
        assert!(matches!(err, BiError::Conflict { .. }));

        // Dashboard referencing missing chart.
        let mut broken_dash = HashMap::new();
        broken_dash.insert(
            (AssetKind::Dashboard, "sales".into()),
            sample_dashboard(vec!["deleted_chart"]),
        );
        let err =
            validate_workspace_integrity(&broken_dash, &connectors).expect_err("missing chart");
        match err {
            BiError::Conflict { details, .. } => {
                let deps: Vec<&str> = details["blockingDependents"]
                    .as_array()
                    .expect("deps")
                    .iter()
                    .filter_map(|v| v.as_str())
                    .collect();
                assert_eq!(deps, vec!["dashboard:sales"]);
            }
            other => panic!("expected Conflict, got {other:?}"),
        }

        // Broken dataset -> connector reference.
        let mut broken_conn = HashMap::new();
        broken_conn.insert(
            (AssetKind::Dataset, "orders".into()),
            sample_dataset("missing-pg", "SELECT 1 AS a"),
        );
        let err =
            validate_workspace_integrity(&broken_conn, &connectors).expect_err("missing conn");
        assert!(matches!(err, BiError::Conflict { .. }));

        // Explicit SELECT missing chart dimension column (e.g. after dataset rollback).
        let mut missing_col = HashMap::new();
        missing_col.insert(
            (AssetKind::Dataset, "orders".into()),
            sample_dataset("pg-1", "SELECT id, amount FROM orders"),
        );
        missing_col.insert((AssetKind::Metric, "gmv".into()), sample_metric("orders"));
        missing_col.insert(
            (AssetKind::Chart, "rev".into()),
            sample_chart("orders", vec!["gmv"], vec!["region"]),
        );
        let err = validate_workspace_integrity(&missing_col, &connectors).expect_err("missing col");
        assert!(matches!(err, BiError::Conflict { .. }));
    }

    fn sample_pipeline() -> SyncPipeline {
        SyncPipeline {
            id: "pipe-1".into(),
            name: "orders_sync".into(),
            source_connector_id: "pg-1".into(),
            source_schema: "public".into(),
            source_table: "orders".into(),
            target_connector_id: "ch-1".into(),
            target_database: "analytics".into(),
            target_table: "raw_orders".into(),
            primary_key: vec!["id".into()],
            mode: SyncMode::Incremental,
            cursor_column: Some("updated_at".into()),
            cursor_type: None,
            last_cursor_value: None,
            schema_policy: SchemaPolicy::PauseAndWarn,
            target_schema_snapshot_json: None,
            batch_size: 1000,
            cursor_lookback_seconds: 0,
            cursor_safety_lag_seconds: 0,
            exclude_columns: vec![],
            description: String::new(),
            owner_id: "u-1".into(),
            created_by: "u-1".into(),
            created_at: "2026-12-22T00:00:00Z".into(),
            updated_at: "2026-12-22T00:00:00Z".into(),
        }
    }

    #[test]
    fn replacing_merge_tree_warning_fires_without_final_or_argmax_and_clears_with_them() {
        let pipelines = vec![sample_pipeline()];

        let bare = DatasetDef {
            name: "Orders".into(),
            description: None,
            connector_id: "ch-1".into(),
            sql: "SELECT id, amount FROM raw_orders".into(),
            contract: None,
        };
        assert_eq!(
            detect_replacing_merge_tree_warnings(&bare, &pipelines).len(),
            1
        );

        let with_final = DatasetDef {
            sql: "SELECT id, amount FROM raw_orders FINAL".into(),
            ..bare.clone()
        };
        assert!(detect_replacing_merge_tree_warnings(&with_final, &pipelines).is_empty());

        let with_alias_and_final = DatasetDef {
            sql: "SELECT o.id, o.amount FROM analytics.raw_orders AS o FINAL".into(),
            ..bare.clone()
        };
        assert!(detect_replacing_merge_tree_warnings(&with_alias_and_final, &pipelines).is_empty());

        let with_argmax = DatasetDef {
            sql: "SELECT id, argMax(amount, _calma_version) AS amount FROM raw_orders GROUP BY id"
                .into(),
            ..bare.clone()
        };
        assert!(detect_replacing_merge_tree_warnings(&with_argmax, &pipelines).is_empty());

        let comment_final = DatasetDef {
            sql: "SELECT id, amount FROM raw_orders -- FINAL".into(),
            ..bare.clone()
        };
        assert_eq!(
            detect_replacing_merge_tree_warnings(&comment_final, &pipelines).len(),
            1
        );

        let other_connector = DatasetDef {
            connector_id: "pg-1".into(),
            ..bare
        };
        assert!(detect_replacing_merge_tree_warnings(&other_connector, &pipelines).is_empty());
    }
}
