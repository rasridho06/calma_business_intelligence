//! Calma native Arrow streaming sync engine (`PostgreSQL -> ClickHouse`).
//!
//! Milestone M3 foundation: type mapping, identifier guards, DDL builders,
//! and schema drift evaluation (`FR-11`, `FR-13`).

pub mod error;
pub mod schema;
pub mod types;

pub use error::{SyncError, UnsupportedColumn};
pub use schema::{
    build_add_column_ddls, build_create_table_ddl, evaluate_schema_drift, quote_ch_ident,
    quote_pg_ident, validate_identifier, AddedColumn, ColumnSnapshot, DriftDecision, DriftReport,
    TypeChange, SYSTEM_IS_DELETED_COL, SYSTEM_VERSION_COL,
};
pub use types::{map_pg_columns, MappedColumn, PgSourceColumn};
