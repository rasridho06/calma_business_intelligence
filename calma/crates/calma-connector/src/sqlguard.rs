//! Fail-closed SQL AST guard (`FR-10`, `FR-10a`, `AC-7`, `AC-13`).
//!
//! Pure logic with zero I/O:
//! 1. Parses using the connector's own `sqlparser` dialect and fails closed on
//!    any parse error (`FR-10a.1`).
//! 2. Rejects multi-statement strings, every non-read-only statement kind,
//!    `EXPLAIN ANALYZE` (both keyword and PostgreSQL `(ANALYZE)` options),
//!    data-modifying CTEs (`WITH x AS (DELETE ...) SELECT ...`), `SELECT INTO`,
//!    and row-locking clauses (`FOR UPDATE`).
//! 3. Blocks side-effecting scalar and table-valued functions per dialect
//!    (`FR-10a.2`).
//! 4. Resolves every table reference across CTEs, subqueries, joins, and
//!    schema-qualified names against `data_source_tables` and enforces
//!    `is_queryable` (failing closed on unknown tables for non-admins,
//!    `FR-10`, `FR-10a.4`).
//! 5. Exposes [`guard_expression`] so composed SQL fragments (metric
//!    expressions, filters) go through the exact same guard (`FR-10a.5`).

use std::collections::HashSet;
use std::ops::ControlFlow;

use sqlparser::ast::{
    visit_expressions, Expr, Function, ObjectName, Query, SetExpr, Statement, TableFactor,
    TableWithJoins,
};
use sqlparser::dialect::{ClickHouseDialect, Dialect, GenericDialect, PostgreSqlDialect};
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, Tokenizer};

use crate::engine::DiscoveredTable;
use crate::error::EngineError;

/// SQL dialect of a Calma connector (`FR-10a.1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqlDialect {
    Postgres,
    ClickHouse,
    LocalFile,
}

impl SqlDialect {
    /// Resolve the SQL dialect from a `connectors.type` string.
    pub fn from_connector_type(connector_type: &str) -> Result<Self, GuardError> {
        match connector_type.trim().to_ascii_lowercase().as_str() {
            "postgres" => Ok(SqlDialect::Postgres),
            "clickhouse" => Ok(SqlDialect::ClickHouse),
            "local_file" => Ok(SqlDialect::LocalFile),
            other => Err(GuardError::NotReadOnly(format!(
                "unsupported connector dialect '{other}'"
            ))),
        }
    }

    fn label(self) -> &'static str {
        match self {
            SqlDialect::Postgres => "PostgreSQL",
            SqlDialect::ClickHouse => "ClickHouse",
            SqlDialect::LocalFile => "DataFusion",
        }
    }

    fn parser_dialect(self) -> Box<dyn Dialect> {
        match self {
            SqlDialect::Postgres => Box::new(PostgreSqlDialect {}),
            SqlDialect::ClickHouse => Box::new(ClickHouseDialect {}),
            SqlDialect::LocalFile => Box::new(GenericDialect {}),
        }
    }
}

/// The result of a passing SQL guard check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardPlan {
    /// IDs of resolved `data_source_tables` rows referenced by the query.
    pub referenced_table_ids: Vec<String>,
    /// Every table that the query names, as `(schema, table)`, also one that
    /// `known_tables` does not contain (`Spec 02 FR-10`).
    pub referenced_tables: Vec<(Option<String>, String)>,
}

/// Why the SQL guard rejected a statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardError {
    /// Parse failure, multi-statement, non-read-only statement, `EXPLAIN ANALYZE`,
    /// or denied function (`400 QUERY_NOT_READ_ONLY`).
    NotReadOnly(String),
    /// References a table that is unknown (for non-admins) or has
    /// `is_queryable = false` (`403 FORBIDDEN`).
    TableNotQueryable(String),
}

impl GuardError {
    /// Convert into the crate's [`EngineError`] for uniform HTTP mapping.
    pub fn into_engine_error(self) -> EngineError {
        match self {
            GuardError::NotReadOnly(msg) => EngineError::NotReadOnly(msg),
            GuardError::TableNotQueryable(msg) => EngineError::TableNotQueryable(msg),
        }
    }
}

/// PostgreSQL side-effecting / file-reading functions (`FR-10a.2`, `AC-13`).
const PG_DENIED_FUNCTIONS: &[&str] = &[
    "pg_read_file",
    "pg_read_binary_file",
    "pg_ls_dir",
    "pg_ls_logdir",
    "pg_ls_waldir",
    "pg_ls_tmpdir",
    "pg_ls_archive_statusdir",
    "pg_stat_file",
    "lo_import",
    "lo_export",
    "pg_terminate_backend",
    "pg_cancel_backend",
    "pg_reload_conf",
    "pg_rotate_logfile",
    "set_config",
    "nextval",
    "setval",
    "dblink",
];

/// ClickHouse SSRF / filesystem / external-system table functions (`FR-10a.2`, `AC-13`).
const CH_DENIED_FUNCTIONS: &[&str] = &[
    "url",
    "s3",
    "s3cluster",
    "hdfs",
    "hdfscluster",
    "file",
    "remote",
    "remotesecure",
    "cluster",
    "clusterallreplicas",
    "mysql",
    "postgresql",
    "jdbc",
    "odbc",
    "executable",
    "input",
    "azureblobstorage",
    "gcs",
    "iceberg",
    "deltalake",
    "hudi",
    "mongodb",
    "redis",
    "sqlite",
];

/// DataFusion file-scanning table functions that could escape registered tables.
const DF_DENIED_FUNCTIONS: &[&str] = &[
    "read_csv",
    "read_parquet",
    "read_json",
    "parquet_scan",
    "csv_scan",
];

/// Validate a SQL statement against all M2 read-only and table-access rules
/// (`FR-10`, `FR-10a`, `AC-7`, `AC-13`).
pub fn guard(
    sql: &str,
    dialect: SqlDialect,
    known_tables: &[DiscoveredTable],
    is_admin: bool,
) -> Result<GuardPlan, GuardError> {
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return Err(GuardError::NotReadOnly(
            "SQL statement must not be empty".to_string(),
        ));
    }

    let parser_dialect = dialect.parser_dialect();
    if dialect == SqlDialect::ClickHouse {
        reject_clickhouse_backslash_identifiers(parser_dialect.as_ref(), trimmed)?;
    }
    let statements = Parser::parse_sql(parser_dialect.as_ref(), trimmed).map_err(|err| {
        GuardError::NotReadOnly(format!(
            "SQL could not be parsed in {} dialect: {err}",
            dialect.label()
        ))
    })?;

    if statements.len() != 1 {
        return Err(GuardError::NotReadOnly(
            "only a single read-only SQL statement is allowed".to_string(),
        ));
    }

    let stmt = &statements[0];

    // Step 1: allow only `Query` and plain `Explain` (never `EXPLAIN ANALYZE` or
    // `EXPLAIN` over a mutating statement).
    let root_query = extract_read_only_query(stmt)?;

    // Step 2: visit EVERY expression in the parsed statement to catch any denied
    // scalar or aggregate function regardless of AST nesting.
    let expr_check = visit_expressions(stmt, |expr| {
        if let Expr::Function(func) = expr {
            if let Err(err) = check_function_allowed(dialect, func) {
                return ControlFlow::Break(err);
            }
        }
        ControlFlow::Continue(())
    });
    if let ControlFlow::Break(err) = expr_check {
        return Err(err);
    }

    // Step 3: walk the query structure to block data-modifying CTEs, `SELECT INTO`,
    // locking clauses, denied table-valued functions, and resolve every table ref.
    let mut state = WalkState {
        dialect,
        known_tables,
        is_admin,
        referenced_table_ids: Vec::new(),
        referenced_tables: Vec::new(),
    };
    let empty_ctes = HashSet::new();
    walk_query(root_query, &empty_ctes, &mut state)?;

    Ok(GuardPlan {
        referenced_table_ids: state.referenced_table_ids,
        referenced_tables: state.referenced_tables,
    })
}

/// ClickHouse's lexer treats `\` as an escape inside backtick- and
/// double-quoted identifiers, but sqlparser treats it as a plain character, so
/// the two can disagree on where an identifier ends. Every identifier token
/// (quoted or not, in any position) containing `\` is rejected fail-closed.
fn reject_clickhouse_backslash_identifiers(
    parser_dialect: &dyn Dialect,
    sql: &str,
) -> Result<(), GuardError> {
    let tokens = Tokenizer::new(parser_dialect, sql)
        .tokenize()
        .map_err(|err| {
            GuardError::NotReadOnly(format!(
                "SQL could not be tokenized in ClickHouse dialect: {err}"
            ))
        })?;
    for token in tokens {
        if let Token::Word(word) = token {
            if word.value.contains('\\') {
                return Err(GuardError::NotReadOnly(
                    "ClickHouse identifiers must not contain a backslash: ClickHouse treats it \
                     as an escape inside quoted identifiers, so the query cannot be proven safe"
                        .to_string(),
                ));
            }
        }
    }
    Ok(())
}

/// Guard a composed SQL expression such as a Metric `expression` or `filterSql`
/// (`FR-10a.5`, `AC-13`).
///
/// Wraps the expression in `SELECT (<expr>) AS _calma_expr` and runs the same
/// fail-closed parser, statement check, and per-dialect function denylist.
pub fn guard_expression(expr_sql: &str, dialect: SqlDialect) -> Result<(), GuardError> {
    let trimmed = expr_sql.trim();
    if trimmed.is_empty() {
        return Err(GuardError::NotReadOnly(
            "SQL expression must not be empty".to_string(),
        ));
    }
    let wrapped = format!("SELECT ({trimmed}) AS _calma_expr");
    // Expression validation checks syntax, single-statement, read-only, and
    // function denylist without requiring table bindings (`is_admin = true`).
    guard(&wrapped, dialect, &[], true).map(|_| ())
}

/// Extract the underlying [`Query`] from a read-only [`Statement`], rejecting
/// everything else (`FR-10`, `AC-7`).
fn extract_read_only_query(stmt: &Statement) -> Result<&Query, GuardError> {
    match stmt {
        Statement::Query(query) => Ok(query),
        Statement::Explain {
            analyze,
            options,
            statement,
            ..
        } => {
            if *analyze {
                return Err(GuardError::NotReadOnly(
                    "EXPLAIN ANALYZE is not allowed because it executes the statement".to_string(),
                ));
            }
            if let Some(opts) = options {
                for opt in opts {
                    if opt.name.value.eq_ignore_ascii_case("analyze") {
                        return Err(GuardError::NotReadOnly(
                            "EXPLAIN (ANALYZE) is not allowed because it executes the statement"
                                .to_string(),
                        ));
                    }
                }
            }
            match statement.as_ref() {
                Statement::Query(inner) => Ok(inner),
                _ => Err(GuardError::NotReadOnly(
                    "EXPLAIN is only allowed on read-only SELECT queries".to_string(),
                )),
            }
        }
        _ => Err(GuardError::NotReadOnly(
            "only read-only SELECT, WITH ... SELECT, and plain EXPLAIN statements are allowed"
                .to_string(),
        )),
    }
}

struct WalkState<'a> {
    dialect: SqlDialect,
    known_tables: &'a [DiscoveredTable],
    is_admin: bool,
    referenced_table_ids: Vec<String>,
    referenced_tables: Vec<(Option<String>, String)>,
}

fn walk_query(
    query: &Query,
    outer_ctes: &HashSet<String>,
    state: &mut WalkState<'_>,
) -> Result<(), GuardError> {
    if !query.locks.is_empty() {
        return Err(GuardError::NotReadOnly(
            "row-locking clauses (FOR UPDATE / FOR SHARE) are not allowed".to_string(),
        ));
    }

    let mut visible_ctes = outer_ctes.clone();
    if let Some(with) = &query.with {
        for cte in &with.cte_tables {
            let cte_name = cte.alias.name.value.to_ascii_lowercase();
            if with.recursive {
                visible_ctes.insert(cte_name.clone());
            }
            walk_query(&cte.query, &visible_ctes, state)?;
            visible_ctes.insert(cte_name);
        }
    }

    walk_set_expr(&query.body, &visible_ctes, state)?;

    // Also inspect any subqueries inside SELECT projections, WHERE, HAVING, ORDER BY, or LIMIT.
    let sq_check = visit_expressions(query, |expr| {
        if let Expr::Subquery(sq)
        | Expr::Exists { subquery: sq, .. }
        | Expr::InSubquery { subquery: sq, .. } = expr
        {
            if let Err(err) = walk_query(sq, &visible_ctes, state) {
                return ControlFlow::Break(err);
            }
        }
        ControlFlow::Continue(())
    });
    if let ControlFlow::Break(err) = sq_check {
        return Err(err);
    }

    Ok(())
}

fn walk_set_expr(
    set_expr: &SetExpr,
    ctes: &HashSet<String>,
    state: &mut WalkState<'_>,
) -> Result<(), GuardError> {
    match set_expr {
        SetExpr::Select(select) => {
            if select.into.is_some() {
                return Err(GuardError::NotReadOnly(
                    "SELECT INTO is not allowed in read-only mode".to_string(),
                ));
            }
            for twj in &select.from {
                walk_table_with_joins(twj, ctes, state)?;
            }
            Ok(())
        }
        SetExpr::Query(inner) => walk_query(inner, ctes, state),
        SetExpr::SetOperation { left, right, .. } => {
            walk_set_expr(left, ctes, state)?;
            walk_set_expr(right, ctes, state)
        }
        SetExpr::Values(_) => Ok(()),
        SetExpr::Table(table) => {
            let Some(name) = table.table_name.as_deref() else {
                return Err(GuardError::NotReadOnly(
                    "unresolvable TABLE statement".to_string(),
                ));
            };
            resolve_table_parts(table.schema_name.as_deref(), name, ctes, state)
        }
        SetExpr::Insert(_) | SetExpr::Update(_) | SetExpr::Delete(_) | SetExpr::Merge(_) => {
            Err(GuardError::NotReadOnly(
                "data-modifying statements inside CTEs or queries are not allowed".to_string(),
            ))
        }
    }
}

fn walk_table_with_joins(
    twj: &TableWithJoins,
    ctes: &HashSet<String>,
    state: &mut WalkState<'_>,
) -> Result<(), GuardError> {
    walk_table_factor(&twj.relation, ctes, state)?;
    for join in &twj.joins {
        walk_table_factor(&join.relation, ctes, state)?;
    }
    Ok(())
}

fn walk_table_factor(
    factor: &TableFactor,
    ctes: &HashSet<String>,
    state: &mut WalkState<'_>,
) -> Result<(), GuardError> {
    match factor {
        TableFactor::Table { name, args, .. } => {
            if args.is_some() {
                // Table-valued function (e.g. ClickHouse `url(...)`, `s3(...)`, PG `pg_ls_dir(...)`).
                check_object_name_not_denied_function(state.dialect, name)?;
                return Ok(());
            }
            resolve_object_name(name, ctes, state)
        }
        TableFactor::Derived { subquery, .. } => walk_query(subquery, ctes, state),
        TableFactor::TableFunction { expr, .. } => {
            if let Expr::Function(func) = expr {
                check_function_allowed(state.dialect, func)?;
            }
            Ok(())
        }
        TableFactor::NestedJoin {
            table_with_joins, ..
        } => walk_table_with_joins(table_with_joins, ctes, state),
        TableFactor::Pivot { table, .. }
        | TableFactor::Unpivot { table, .. }
        | TableFactor::MatchRecognize { table, .. } => walk_table_factor(table, ctes, state),
        TableFactor::UNNEST { .. }
        | TableFactor::JsonTable { .. }
        | TableFactor::OpenJsonTable { .. } => Ok(()),
        TableFactor::Function { name, .. } => {
            check_object_name_not_denied_function(state.dialect, name)
        }
        _ => Err(GuardError::NotReadOnly(
            "unsupported table source in read-only query".to_string(),
        )),
    }
}

fn extract_ident_parts(name: &ObjectName) -> Vec<String> {
    name.0
        .iter()
        .filter_map(|part| part.as_ident().map(|id| id.value.clone()))
        .collect()
}

fn check_function_allowed(dialect: SqlDialect, func: &Function) -> Result<(), GuardError> {
    check_object_name_not_denied_function(dialect, &func.name)
}

fn check_object_name_not_denied_function(
    dialect: SqlDialect,
    name: &ObjectName,
) -> Result<(), GuardError> {
    let parts = extract_ident_parts(name);
    let Some(last) = parts.last() else {
        return Ok(());
    };
    let lower = last.to_ascii_lowercase();

    let denied = match dialect {
        SqlDialect::Postgres => {
            PG_DENIED_FUNCTIONS.contains(&lower.as_str()) || lower.starts_with("dblink")
        }
        SqlDialect::ClickHouse => CH_DENIED_FUNCTIONS.contains(&lower.as_str()),
        SqlDialect::LocalFile => DF_DENIED_FUNCTIONS.contains(&lower.as_str()),
    };

    if denied {
        return Err(GuardError::NotReadOnly(format!(
            "function '{}' is blocked by the {} read-only security policy",
            name,
            dialect.label()
        )));
    }
    Ok(())
}

fn resolve_object_name(
    name: &ObjectName,
    ctes: &HashSet<String>,
    state: &mut WalkState<'_>,
) -> Result<(), GuardError> {
    let parts = extract_ident_parts(name);
    match parts.as_slice() {
        [table] => resolve_table_parts(None, table, ctes, state),
        [schema, table] => resolve_table_parts(Some(schema), table, ctes, state),
        [_, schema, table] => resolve_table_parts(Some(schema), table, ctes, state),
        _ => {
            if state.is_admin {
                Ok(())
            } else {
                Err(GuardError::TableNotQueryable(format!(
                    "table reference '{name}' could not be resolved"
                )))
            }
        }
    }
}

fn resolve_table_parts(
    schema_opt: Option<&str>,
    table_name: &str,
    ctes: &HashSet<String>,
    state: &mut WalkState<'_>,
) -> Result<(), GuardError> {
    let table_lower = table_name.to_ascii_lowercase();
    if schema_opt.is_none() && ctes.contains(&table_lower) {
        return Ok(());
    }
    let reference = (schema_opt.map(str::to_string), table_name.to_string());
    if !state.referenced_tables.contains(&reference) {
        state.referenced_tables.push(reference);
    }

    // The name can fit several tables: another schema, or another case. The
    // database picks one by rules the guard does not know (`search_path`), so
    // every one of them must be queryable.
    let known_tables = state.known_tables;
    let matched: Vec<&DiscoveredTable> = known_tables
        .iter()
        .filter(|t| {
            t.name.eq_ignore_ascii_case(table_name)
                && schema_opt.is_none_or(|s| t.schema_name.eq_ignore_ascii_case(s))
        })
        .collect();

    let display = match schema_opt {
        Some(s) => format!("{s}.{table_name}"),
        None => table_name.to_string(),
    };

    if !state.is_admin {
        if matched.is_empty() {
            return Err(GuardError::TableNotQueryable(format!(
                "table '{display}' is not in the connector's discovered table list"
            )));
        }
        if matched.iter().any(|t| !t.is_queryable) {
            let hint = if schema_opt.is_none() && matched.iter().any(|t| t.is_queryable) {
                "; another schema has a table with this name, so write the schema too"
            } else {
                ""
            };
            return Err(GuardError::TableNotQueryable(format!(
                "table '{display}' is marked as not queryable{hint}"
            )));
        }
    }
    for table in matched {
        if !state.referenced_table_ids.contains(&table.id) {
            state.referenced_table_ids.push(table.id.clone());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(id: &str, schema: &str, name: &str, queryable: bool) -> DiscoveredTable {
        DiscoveredTable {
            id: id.to_string(),
            connector_id: "conn-1".to_string(),
            schema_name: schema.to_string(),
            name: name.to_string(),
            table_type: "table".to_string(),
            file_path: None,
            is_queryable: queryable,
            row_count: Some(10),
            columns: Vec::new(),
            updated_at: "2026-12-21T00:00:00Z".to_string(),
        }
    }

    /// The database decides which twin an unqualified or differently cased name
    /// means, so one blocked twin blocks the name.
    #[test]
    fn a_name_shared_with_a_blocked_table_needs_its_schema() {
        let tables = vec![
            table("t1", "archive", "orders", true),
            table("t2", "public", "orders", false),
            table("t3", "sales", "Items", true),
            table("t4", "sales", "items", false),
        ];
        let run = |sql: &str, is_admin| guard(sql, SqlDialect::Postgres, &tables, is_admin);

        for sql in ["SELECT * FROM orders", "SELECT * FROM sales.items"] {
            assert!(
                matches!(run(sql, false), Err(GuardError::TableNotQueryable(_))),
                "{sql}"
            );
            run(sql, true).expect("an admin may read both");
        }
        run("SELECT * FROM archive.orders", false).expect("the schema names one table");
        assert!(run("SELECT * FROM public.orders", false).is_err());
    }

    #[test]
    fn allows_select_cte_subquery_and_plain_explain() {
        let tables = vec![
            table("t1", "public", "orders", true),
            table("t2", "public", "customers", true),
        ];

        let plan = guard(
            "SELECT count(*) AS cnt FROM orders",
            SqlDialect::Postgres,
            &tables,
            false,
        )
        .expect("simple select");
        assert_eq!(plan.referenced_table_ids, vec!["t1"]);

        let cte_plan = guard(
            "WITH recent AS (SELECT id, customer_id FROM public.orders) \
             SELECT r.id, c.id FROM recent r JOIN customers c ON r.customer_id = c.id",
            SqlDialect::Postgres,
            &tables,
            false,
        )
        .expect("cte + join");
        assert_eq!(cte_plan.referenced_table_ids, vec!["t1", "t2"]);

        guard(
            "EXPLAIN SELECT * FROM orders",
            SqlDialect::Postgres,
            &tables,
            false,
        )
        .expect("plain explain");
    }

    #[test]
    fn rejects_ddl_dml_multistatement_and_explain_analyze() {
        let tables = vec![table("t1", "public", "orders", true)];
        let cases = [
            "DROP TABLE orders",
            "DELETE FROM orders",
            "INSERT INTO orders VALUES (1)",
            "UPDATE orders SET amount = 0",
            "TRUNCATE TABLE orders",
            "CREATE TABLE evil (id INT)",
            "SELECT 1; DELETE FROM orders",
            "EXPLAIN ANALYZE DELETE FROM orders",
            "EXPLAIN (ANALYZE true) SELECT * FROM orders",
            "EXPLAIN DELETE FROM orders",
            "WITH d AS (DELETE FROM orders RETURNING *) SELECT * FROM d",
            "SELECT * INTO evil_copy FROM orders",
            "SELECT * FROM orders FOR UPDATE",
        ];

        for sql in cases {
            let err = guard(sql, SqlDialect::Postgres, &tables, true)
                .expect_err(&format!("must reject: {sql}"));
            assert!(
                matches!(err, GuardError::NotReadOnly(_)),
                "expected NotReadOnly for '{sql}', got {err:?}"
            );
        }
    }

    #[test]
    fn rejects_side_effecting_functions_per_dialect() {
        let pg_tables = vec![table("t1", "public", "orders", true)];
        for sql in [
            "SELECT pg_read_file('/etc/passwd')",
            "SELECT pg_catalog.pg_read_file('/etc/passwd')",
            "SELECT * FROM pg_ls_dir('.')",
            "SELECT dblink_connect('host=evil')",
            "SELECT set_config('search_path', 'evil', false)",
            "SELECT nextval('orders_id_seq')",
        ] {
            let err = guard(sql, SqlDialect::Postgres, &pg_tables, true)
                .expect_err(&format!("must reject PG func: {sql}"));
            assert!(matches!(err, GuardError::NotReadOnly(_)), "{err:?}");
        }

        let ch_tables = vec![table("t1", "analytics", "events", true)];
        for sql in [
            "SELECT * FROM url('http://169.254.169.254/latest/meta-data', 'TSV', 'x String')",
            "SELECT * FROM s3('https://bucket/key')",
            "SELECT * FROM remote('10.0.0.1', 'system', 'tables')",
            "SELECT * FROM file('/etc/passwd', 'TSV')",
        ] {
            let err = guard(sql, SqlDialect::ClickHouse, &ch_tables, true)
                .expect_err(&format!("must reject CH func: {sql}"));
            assert!(matches!(err, GuardError::NotReadOnly(_)), "{err:?}");
        }
    }

    #[test]
    fn fails_closed_on_unparsable_sql_and_blocks_metric_expression_injection() {
        let err = guard("SELEC ??? FROM !!!", SqlDialect::Postgres, &[], true)
            .expect_err("unparsable SQL must fail closed");
        assert!(matches!(err, GuardError::NotReadOnly(_)));

        let expr_err = guard_expression("SUM(x)) ; DROP TABLE orders --", SqlDialect::Postgres)
            .expect_err("metric expression injection must fail closed");
        assert!(matches!(expr_err, GuardError::NotReadOnly(_)));

        guard_expression("SUM(amount) / NULLIF(COUNT(*), 0)", SqlDialect::Postgres)
            .expect("valid metric expression");
    }

    #[test]
    fn enforces_table_queryability_and_unknown_table_fail_closed_for_non_admins() {
        let tables = vec![
            table("t1", "public", "orders", false),
            table("t2", "public", "products", true),
        ];

        // Non-admin querying non-queryable table -> 403.
        let err = guard("SELECT * FROM orders", SqlDialect::Postgres, &tables, false)
            .expect_err("non-queryable table blocked for editor");
        assert!(matches!(err, GuardError::TableNotQueryable(_)));

        // Non-admin querying unknown table -> 403 (fail closed).
        let unknown_err = guard(
            "SELECT * FROM secret_table",
            SqlDialect::Postgres,
            &tables,
            false,
        )
        .expect_err("unknown table blocked for editor");
        assert!(matches!(unknown_err, GuardError::TableNotQueryable(_)));

        // Admin may query both.
        guard("SELECT * FROM orders", SqlDialect::Postgres, &tables, true)
            .expect("admin allowed on non-queryable table");
        guard(
            "SELECT * FROM secret_table",
            SqlDialect::Postgres,
            &tables,
            true,
        )
        .expect("admin allowed on unknown table");
    }
    /// Lexer-parity cases where sqlparser and ClickHouse disagree (or agree)
    /// on how a quoted identifier ends.
    #[test]
    fn clickhouse_backslash_in_quoted_identifier_fails_closed() {
        let ch = SqlDialect::ClickHouse;
        // Backslash inside backticks: ClickHouse would read past the closing quote.
        assert!(guard("SELECT 1 AS `a\\`", ch, &[], true).is_err());
        assert!(guard("SELECT 1 AS `a\\`b`", ch, &[], true).is_err());
        // Backslash inside double quotes, in the SELECT list and table position.
        assert!(guard("SELECT 1 AS \"a\\\"", ch, &[], true).is_err());
        assert!(guard("SELECT * FROM `t\\`", ch, &[], true).is_err());
        assert!(guard("SELECT `c\\` FROM t", ch, &[], true).is_err());
        // Composed expressions go through the same guard.
        assert!(guard_expression("sum(`x\\`)", ch).is_err());
        // Doubled quotes are an escape in both lexers and stay allowed.
        guard("SELECT 1 AS `a``b`", ch, &[], true).expect("doubled backtick");
        guard("SELECT 1 AS \"a\"\"b\"", ch, &[], true).expect("doubled double quote");
        // Backslash in a string literal is consistently an escape in both lexers.
        guard("SELECT 'a\\'b' AS x", ch, &[], true).expect("escaped string literal");
        // Postgres does not treat `\` as an escape inside `"`.
        guard("SELECT 1 AS \"a\\\"", SqlDialect::Postgres, &[], true)
            .expect("postgres keeps backslash literal");
    }
}
