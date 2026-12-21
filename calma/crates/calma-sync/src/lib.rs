//! Calma native Arrow streaming sync engine (`PostgreSQL -> ClickHouse`).
//!
//! Milestone M3 foundation: type mapping, identifier guards, DDL builders,
//! schema drift evaluation, and ClickHouse ArrowStream writer (`FR-11`,
//! `FR-12`, `FR-13`, `EC-14`).

pub mod clickhouse_writer;
pub mod error;
pub mod executor;
pub mod pg_reader;
pub mod schema;
pub mod types;
pub mod worker;

pub use clickhouse_writer::{
    build_insert_query, encode_arrow_stream, staging_table_name, ClickHouseWriter,
};
pub use error::{SyncError, UnsupportedColumn};
pub use executor::SyncExecutor;
pub use pg_reader::{
    bind_cursor_params, build_full_snapshot_sql, build_incremental_window_sql,
    build_null_cursor_count_sql, introspect_pg_table, CursorParam, IncrementalWindowQuery,
    PgBatchBuilder, PgValue,
};
pub use schema::{
    build_add_column_ddls, build_create_table_ddl, evaluate_schema_drift, quote_ch_ident,
    quote_pg_ident, validate_identifier, AddedColumn, ColumnSnapshot, DriftDecision, DriftReport,
    TypeChange, SYSTEM_IS_DELETED_COL, SYSTEM_VERSION_COL,
};
pub use types::{map_pg_columns, MappedColumn, PgSourceColumn};
pub use worker::{SyncWorker, WorkerConfig};
