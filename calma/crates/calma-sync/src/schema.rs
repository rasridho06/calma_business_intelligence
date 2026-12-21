//! Identifier validation, dialect quoting, ClickHouse DDL builders, and
//! schema drift evaluation (`FR-11`, `FR-13`).

use std::collections::{HashMap, HashSet};

use calma_store::SchemaPolicy;
use serde::{Deserialize, Serialize};

use crate::error::SyncError;
use crate::types::MappedColumn;

/// Reserved ClickHouse version column storing monotonic `sync_runs.run_seq`.
pub const SYSTEM_VERSION_COL: &str = "_calma_version";
/// Reserved ClickHouse soft-delete marker column (written as `0` in Spec 01).
pub const SYSTEM_IS_DELETED_COL: &str = "_calma_is_deleted";

/// Persisted snapshot of a mapped column used to detect schema drift across runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnSnapshot {
    pub name: String,
    pub pg_type: String,
    pub clickhouse_type: String,
    pub nullable: bool,
    pub has_default: bool,
    #[serde(default)]
    pub is_unconstrained_numeric: bool,
}

impl From<&MappedColumn> for ColumnSnapshot {
    fn from(col: &MappedColumn) -> Self {
        Self {
            name: col.name.clone(),
            pg_type: col.pg_type.clone(),
            clickhouse_type: col.clickhouse_type.clone(),
            nullable: col.nullable,
            has_default: col.has_default,
            is_unconstrained_numeric: col.is_unconstrained_numeric,
        }
    }
}

/// A newly added source column observed during schema drift evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddedColumn {
    pub name: String,
    pub pg_type: String,
    pub clickhouse_type: String,
    pub nullable: bool,
    pub has_default: bool,
}

/// A column type change or precision narrowing observed between snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypeChange {
    pub column: String,
    pub from_pg_type: String,
    pub to_pg_type: String,
    pub from_clickhouse_type: String,
    pub to_clickhouse_type: String,
}

/// Structured report of schema changes between the previous snapshot and the
/// current source table definition (`FR-13`, `AC-9`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriftReport {
    pub added_columns: Vec<AddedColumn>,
    pub removed_columns: Vec<String>,
    pub type_changes: Vec<TypeChange>,
    pub precision_narrowings: Vec<TypeChange>,
}

impl DriftReport {
    pub fn is_empty(&self) -> bool {
        self.added_columns.is_empty()
            && self.removed_columns.is_empty()
            && self.type_changes.is_empty()
            && self.precision_narrowings.is_empty()
    }

    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if !self.removed_columns.is_empty() {
            parts.push(format!(
                "removed columns: [{}]",
                self.removed_columns.join(", ")
            ));
        }
        if !self.type_changes.is_empty() {
            let items: Vec<String> = self
                .type_changes
                .iter()
                .map(|c| {
                    format!(
                        "{}: {} -> {} ({} -> {})",
                        c.column,
                        c.from_pg_type,
                        c.to_pg_type,
                        c.from_clickhouse_type,
                        c.to_clickhouse_type
                    )
                })
                .collect();
            parts.push(format!("type changes: [{}]", items.join(", ")));
        }
        if !self.precision_narrowings.is_empty() {
            let items: Vec<String> = self
                .precision_narrowings
                .iter()
                .map(|c| {
                    format!(
                        "{}: {} -> {} ({} -> {})",
                        c.column,
                        c.from_pg_type,
                        c.to_pg_type,
                        c.from_clickhouse_type,
                        c.to_clickhouse_type
                    )
                })
                .collect();
            parts.push(format!("precision narrowings: [{}]", items.join(", ")));
        }
        if !self.added_columns.is_empty() {
            let items: Vec<String> = self
                .added_columns
                .iter()
                .map(|c| {
                    let nullability = if c.nullable {
                        "nullable"
                    } else if c.has_default {
                        "NOT NULL with default"
                    } else {
                        "NOT NULL without default"
                    };
                    format!("{} ({}, {})", c.name, c.pg_type, nullability)
                })
                .collect();
            parts.push(format!("added columns: [{}]", items.join(", ")));
        }
        if parts.is_empty() {
            "no schema drift".to_string()
        } else {
            parts.join("; ")
        }
    }
}

/// Outcome of `evaluate_schema_drift`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriftDecision {
    NoChange,
    AddColumns(Vec<MappedColumn>),
    Pause(DriftReport),
}

/// Validate a SQL identifier against `[A-Za-z_][A-Za-z0-9_]*` with max length 128.
pub fn validate_identifier<'a>(name: &'a str, label: &str) -> Result<&'a str, SyncError> {
    if name.is_empty() {
        return Err(SyncError::Validation(format!(
            "{label} identifier must not be empty"
        )));
    }
    if name.len() > 128 {
        return Err(SyncError::Validation(format!(
            "{label} identifier '{name}' exceeds maximum length of 128 characters"
        )));
    }
    let mut bytes = name.bytes();
    let first = bytes.next().unwrap_or_default();
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return Err(SyncError::Validation(format!(
            "{label} identifier '{name}' must start with an ASCII letter or underscore"
        )));
    }
    if !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(SyncError::Validation(format!(
            "{label} identifier '{name}' contains invalid characters (allowed: A-Z, a-z, 0-9, _)"
        )));
    }
    Ok(name)
}

/// Validate and quote a PostgreSQL identifier using double quotes.
pub fn quote_pg_ident(name: &str) -> Result<String, SyncError> {
    let valid = validate_identifier(name, "identifier")?;
    Ok(format!("\"{valid}\""))
}

/// Validate and quote a ClickHouse identifier using backticks.
pub fn quote_ch_ident(name: &str) -> Result<String, SyncError> {
    let valid = validate_identifier(name, "identifier")?;
    Ok(format!("`{valid}`"))
}

fn ensure_not_reserved_system_col(name: &str) -> Result<(), SyncError> {
    if name == SYSTEM_VERSION_COL || name == SYSTEM_IS_DELETED_COL {
        return Err(SyncError::Validation(format!(
            "column '{name}' conflicts with reserved Calma system column"
        )));
    }
    Ok(())
}

/// Build the `CREATE TABLE` DDL for a Calma-managed `ReplacingMergeTree` target.
///
/// Rejects empty `primary_key`, missing/excluded PK columns, and nullable PK columns.
pub fn build_create_table_ddl(
    db: &str,
    table: &str,
    cols: &[MappedColumn],
    primary_key: &[String],
) -> Result<String, SyncError> {
    let valid_db = validate_identifier(db, "target database")?;
    let valid_table = validate_identifier(table, "target table")?;

    if primary_key.is_empty() {
        return Err(SyncError::Validation(
            "primaryKey must contain at least one column".to_string(),
        ));
    }

    let mut col_map: HashMap<&str, &MappedColumn> = HashMap::with_capacity(cols.len());
    let mut col_defs = Vec::with_capacity(cols.len() + 2);
    for col in cols {
        let valid_col = validate_identifier(&col.name, "column")?;
        ensure_not_reserved_system_col(valid_col)?;
        if col_map.insert(valid_col, col).is_some() {
            return Err(SyncError::Validation(format!(
                "duplicate column '{valid_col}' in target table definition"
            )));
        }
        col_defs.push(format!("    `{valid_col}` {}", col.clickhouse_type));
    }
    col_defs.push(format!("    `{SYSTEM_VERSION_COL}` UInt64"));
    col_defs.push(format!("    `{SYSTEM_IS_DELETED_COL}` UInt8 DEFAULT 0"));

    let mut seen_pk = HashSet::with_capacity(primary_key.len());
    let mut order_by = Vec::with_capacity(primary_key.len());
    for pk in primary_key {
        let valid_pk = validate_identifier(pk, "primary key column")?;
        if !seen_pk.insert(valid_pk) {
            return Err(SyncError::Validation(format!(
                "duplicate primary key column '{valid_pk}'"
            )));
        }
        let col = col_map.get(valid_pk).ok_or_else(|| {
            SyncError::Validation(format!(
                "primary key column '{valid_pk}' not found in mapped columns (missing or excluded)"
            ))
        })?;
        if col.nullable || col.clickhouse_type.starts_with("Nullable(") {
            return Err(SyncError::Validation(format!(
                "primary key column '{valid_pk}' must be NOT NULL for ReplacingMergeTree"
            )));
        }
        order_by.push(format!("`{valid_pk}`"));
    }

    Ok(format!(
        "CREATE TABLE `{valid_db}`.`{valid_table}` (\n{}\n)\nENGINE = ReplacingMergeTree({SYSTEM_VERSION_COL}, {SYSTEM_IS_DELETED_COL})\nORDER BY ({})",
        col_defs.join(",\n"),
        order_by.join(", ")
    ))
}

/// Build `ALTER TABLE ... ADD COLUMN IF NOT EXISTS ...` statements for auto-added columns.
pub fn build_add_column_ddls(
    db: &str,
    table: &str,
    added: &[MappedColumn],
) -> Result<Vec<String>, SyncError> {
    let valid_db = validate_identifier(db, "target database")?;
    let valid_table = validate_identifier(table, "target table")?;

    let mut stmts = Vec::with_capacity(added.len());
    for col in added {
        let valid_col = validate_identifier(&col.name, "column")?;
        ensure_not_reserved_system_col(valid_col)?;
        stmts.push(format!(
            "ALTER TABLE `{valid_db}`.`{valid_table}` ADD COLUMN IF NOT EXISTS `{valid_col}` {}",
            col.clickhouse_type
        ));
    }
    Ok(stmts)
}

fn parse_decimal_ch_type(ch_type: &str) -> Option<(i32, i32)> {
    let inner = ch_type
        .strip_prefix("Nullable(")
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(ch_type);
    let args = inner.strip_prefix("Decimal(")?.strip_suffix(')')?;
    let (p_str, s_str) = args.split_once(',')?;
    let p: i32 = p_str.trim().parse().ok()?;
    let s: i32 = s_str.trim().parse().ok()?;
    if p >= 1 && s >= 0 {
        Some((p, s))
    } else {
        None
    }
}

/// Compare the current mapped columns against an optional previous snapshot
/// according to `policy` (`FR-13`).
pub fn evaluate_schema_drift(
    previous: Option<&[ColumnSnapshot]>,
    current: &[MappedColumn],
    policy: SchemaPolicy,
) -> DriftDecision {
    let Some(prev_cols) = previous else {
        return DriftDecision::NoChange;
    };

    let prev_map: HashMap<&str, &ColumnSnapshot> =
        prev_cols.iter().map(|c| (c.name.as_str(), c)).collect();
    let curr_names: HashSet<&str> = current.iter().map(|c| c.name.as_str()).collect();

    let mut report = DriftReport::default();
    let mut added_mapped = Vec::new();

    for prev in prev_cols {
        if !curr_names.contains(prev.name.as_str()) {
            report.removed_columns.push(prev.name.clone());
        }
    }

    for curr in current {
        match prev_map.get(curr.name.as_str()) {
            None => {
                report.added_columns.push(AddedColumn {
                    name: curr.name.clone(),
                    pg_type: curr.pg_type.clone(),
                    clickhouse_type: curr.clickhouse_type.clone(),
                    nullable: curr.nullable,
                    has_default: curr.has_default,
                });
                added_mapped.push(curr.clone());
            }
            Some(prev) => {
                if prev.clickhouse_type != curr.clickhouse_type {
                    let change = TypeChange {
                        column: curr.name.clone(),
                        from_pg_type: prev.pg_type.clone(),
                        to_pg_type: curr.pg_type.clone(),
                        from_clickhouse_type: prev.clickhouse_type.clone(),
                        to_clickhouse_type: curr.clickhouse_type.clone(),
                    };
                    let is_narrowing = match (
                        parse_decimal_ch_type(&prev.clickhouse_type),
                        parse_decimal_ch_type(&curr.clickhouse_type),
                    ) {
                        (Some((p1, s1)), Some((p2, s2))) if prev.nullable == curr.nullable => {
                            p2 < p1 || s2 < s1 || (p2 - s2) < (p1 - s1)
                        }
                        _ => false,
                    };
                    if is_narrowing {
                        report.precision_narrowings.push(change);
                    } else {
                        report.type_changes.push(change);
                    }
                }
            }
        }
    }

    if report.is_empty() {
        return DriftDecision::NoChange;
    }

    match policy {
        SchemaPolicy::PauseAndWarn => DriftDecision::Pause(report),
        SchemaPolicy::AutoAddNullable => {
            let has_breaking = !report.removed_columns.is_empty()
                || !report.type_changes.is_empty()
                || !report.precision_narrowings.is_empty()
                || report
                    .added_columns
                    .iter()
                    .any(|c| !c.nullable && !c.has_default);
            if has_breaking {
                DriftDecision::Pause(report)
            } else {
                DriftDecision::AddColumns(added_mapped)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow::datatypes::DataType;

    fn mapped(
        name: &str,
        pg_type: &str,
        arrow_type: DataType,
        clickhouse_type: &str,
        nullable: bool,
        has_default: bool,
    ) -> MappedColumn {
        MappedColumn {
            name: name.to_string(),
            pg_type: pg_type.to_string(),
            arrow_type,
            clickhouse_type: clickhouse_type.to_string(),
            nullable,
            has_default,
            is_unconstrained_numeric: false,
        }
    }

    #[test]
    fn validate_identifier_accepts_safe_names_and_rejects_injection() {
        assert_eq!(
            validate_identifier("orders_2026", "table").expect("valid"),
            "orders_2026"
        );
        assert_eq!(
            validate_identifier("_internal", "column").expect("valid"),
            "_internal"
        );
        assert_eq!(
            validate_identifier(&"a".repeat(128), "column").expect("128 chars ok"),
            "a".repeat(128)
        );
        assert_eq!(quote_pg_ident("orders").expect("valid"), "\"orders\"");
        assert_eq!(quote_ch_ident("orders").expect("valid"), "`orders`");

        let too_long = "a".repeat(129);
        for bad in [
            "",
            "orders; DROP TABLE x",
            "orders\"x",
            "orders'x",
            "my table",
            "orders`x",
            "public.orders",
            "1leading_digit",
            too_long.as_str(),
        ] {
            let err = validate_identifier(bad, "table").expect_err("must reject bad ident");
            assert!(
                matches!(err, SyncError::Validation(_)),
                "got {err:?} for {bad:?}"
            );
            assert!(quote_pg_ident(bad).is_err());
            assert!(quote_ch_ident(bad).is_err());
        }
    }

    #[test]
    fn build_create_table_ddl_emits_replacing_merge_tree_and_system_cols() {
        let cols = vec![
            mapped("id", "bigint", DataType::Int64, "Int64", false, false),
            mapped(
                "note",
                "text",
                DataType::Utf8,
                "Nullable(String)",
                true,
                false,
            ),
        ];

        let ddl = build_create_table_ddl("analytics", "raw_orders", &cols, &["id".into()])
            .expect("ddl should build");

        assert!(
            ddl.contains("CREATE TABLE `analytics`.`raw_orders`"),
            "{ddl}"
        );
        assert!(ddl.contains("`id` Int64"), "{ddl}");
        assert!(ddl.contains("`note` Nullable(String)"), "{ddl}");
        assert!(ddl.contains("`_calma_version` UInt64"), "{ddl}");
        assert!(ddl.contains("`_calma_is_deleted` UInt8 DEFAULT 0"), "{ddl}");
        assert!(
            ddl.contains("ENGINE = ReplacingMergeTree(_calma_version, _calma_is_deleted)"),
            "{ddl}"
        );
        assert!(ddl.contains("ORDER BY (`id`)"), "{ddl}");

        let add_ddls = build_add_column_ddls(
            "analytics",
            "raw_orders",
            &[mapped(
                "region",
                "text",
                DataType::Utf8,
                "Nullable(String)",
                true,
                false,
            )],
        )
        .expect("add ddls should build");
        assert_eq!(add_ddls.len(), 1);
        assert!(
            add_ddls[0].contains("ALTER TABLE `analytics`.`raw_orders` ADD COLUMN IF NOT EXISTS `region` Nullable(String)"),
            "{}",
            add_ddls[0]
        );
    }

    #[test]
    fn build_create_table_ddl_rejects_invalid_primary_keys_and_system_cols() {
        let cols = vec![
            mapped("id", "bigint", DataType::Int64, "Int64", false, false),
            mapped(
                "maybe_id",
                "bigint",
                DataType::Int64,
                "Nullable(Int64)",
                true,
                false,
            ),
        ];

        assert!(matches!(
            build_create_table_ddl("analytics", "t", &cols, &[]),
            Err(SyncError::Validation(_))
        ));
        assert!(matches!(
            build_create_table_ddl("analytics", "t", &cols, &["excluded_pk".into()]),
            Err(SyncError::Validation(_))
        ));
        assert!(matches!(
            build_create_table_ddl("analytics", "t", &cols, &["maybe_id".into()]),
            Err(SyncError::Validation(_))
        ));

        let with_reserved = vec![
            mapped("id", "bigint", DataType::Int64, "Int64", false, false),
            mapped(
                "_calma_version",
                "bigint",
                DataType::Int64,
                "Int64",
                false,
                false,
            ),
        ];
        assert!(matches!(
            build_create_table_ddl("analytics", "t", &with_reserved, &["id".into()]),
            Err(SyncError::Validation(_))
        ));
    }

    #[test]
    fn evaluate_schema_drift_enforces_auto_add_nullable_and_pause_and_warn() {
        let base = vec![
            mapped("id", "bigint", DataType::Int64, "Int64", false, false),
            mapped("qty", "integer", DataType::Int32, "Int32", false, false),
            mapped(
                "price",
                "numeric(12,2)",
                DataType::Decimal128(12, 2),
                "Decimal(12, 2)",
                false,
                false,
            ),
        ];
        let snap: Vec<ColumnSnapshot> = base.iter().map(ColumnSnapshot::from).collect();

        // First run (no snapshot) -> NoChange.
        assert_eq!(
            evaluate_schema_drift(None, &base, SchemaPolicy::PauseAndWarn),
            DriftDecision::NoChange
        );
        // Unchanged schema -> NoChange.
        assert_eq!(
            evaluate_schema_drift(Some(&snap), &base, SchemaPolicy::AutoAddNullable),
            DriftDecision::NoChange
        );

        // Added nullable column and added NOT NULL with default.
        let mut with_safe_adds = base.clone();
        let added_nullable = mapped(
            "note",
            "text",
            DataType::Utf8,
            "Nullable(String)",
            true,
            false,
        );
        let added_default = mapped("status", "text", DataType::Utf8, "String", false, true);
        with_safe_adds.push(added_nullable.clone());
        with_safe_adds.push(added_default.clone());

        assert_eq!(
            evaluate_schema_drift(Some(&snap), &with_safe_adds, SchemaPolicy::AutoAddNullable),
            DriftDecision::AddColumns(vec![added_nullable, added_default])
        );

        // pause_and_warn halts even on newly added nullable column.
        match evaluate_schema_drift(Some(&snap), &with_safe_adds, SchemaPolicy::PauseAndWarn) {
            DriftDecision::Pause(report) => assert_eq!(report.added_columns.len(), 2),
            other => panic!("expected Pause, got {other:?}"),
        }

        // auto_add_nullable halts on NOT NULL without default.
        let mut with_req_add = base.clone();
        with_req_add.push(mapped(
            "tenant",
            "text",
            DataType::Utf8,
            "String",
            false,
            false,
        ));
        match evaluate_schema_drift(Some(&snap), &with_req_add, SchemaPolicy::AutoAddNullable) {
            DriftDecision::Pause(report) => {
                assert_eq!(report.added_columns.len(), 1);
                assert_eq!(report.added_columns[0].name, "tenant");
                assert!(report.summary().contains("tenant"));
            }
            other => panic!("expected Pause, got {other:?}"),
        }

        // Dropped column.
        let dropped = vec![base[0].clone(), base[2].clone()];
        match evaluate_schema_drift(Some(&snap), &dropped, SchemaPolicy::AutoAddNullable) {
            DriftDecision::Pause(report) => {
                assert_eq!(report.removed_columns, vec!["qty"]);
                assert!(report.summary().contains("qty"));
            }
            other => panic!("expected Pause, got {other:?}"),
        }

        // Incompatible type family change (INT4 -> TEXT).
        let mut type_changed = base.clone();
        type_changed[1] = mapped("qty", "text", DataType::Utf8, "String", false, false);
        match evaluate_schema_drift(Some(&snap), &type_changed, SchemaPolicy::AutoAddNullable) {
            DriftDecision::Pause(report) => {
                assert_eq!(report.type_changes.len(), 1);
                assert_eq!(report.type_changes[0].column, "qty");
                assert!(report.summary().contains("qty"));
            }
            other => panic!("expected Pause, got {other:?}"),
        }

        // Precision narrowing (NUMERIC(12,2) -> NUMERIC(8,2)).
        let mut narrowed = base.clone();
        narrowed[2] = mapped(
            "price",
            "numeric(8,2)",
            DataType::Decimal128(8, 2),
            "Decimal(8, 2)",
            false,
            false,
        );
        match evaluate_schema_drift(Some(&snap), &narrowed, SchemaPolicy::AutoAddNullable) {
            DriftDecision::Pause(report) => {
                assert_eq!(report.precision_narrowings.len(), 1);
                assert_eq!(report.precision_narrowings[0].column, "price");
                assert!(report.summary().contains("price"));
            }
            other => panic!("expected Pause, got {other:?}"),
        }
    }
}
