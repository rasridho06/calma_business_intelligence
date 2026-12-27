//! Calma connector crate: the **data plane** of Calma (Calma Spec 01,
//! Milestone M2).
//!
//! The crate owns every driver that talks to a user system:
//!
//! * `postgres` — PostgreSQL over `sqlx`,
//! * `clickhouse` — ClickHouse over HTTP(S) with the `ArrowStream` format,
//! * `local_file` — CSV/Parquet files through Apache DataFusion,
//!
//! and the pure `sqlguard` module that decides whether a SQL statement is
//! allowed to run at all (`FR-9`, `FR-10`, `FR-10a`).
//!
//! The crate knows nothing about HTTP: `calma-api` maps the errors of this
//! crate onto the single Calma error envelope.

pub mod allowlist;
pub mod arrow_util;
pub mod catalog;
pub mod clickhouse;
pub mod engine;
pub mod error;
pub mod local_file;
pub mod postgres;
pub mod redact;
pub mod registry;
pub mod secret;
pub mod sqlguard;

pub use allowlist::{ensure_host_allowed, every_address_allowed};
pub use catalog::{merge_discovered_tables, refresh_catalog};
pub use clickhouse::ClickHouseEngine;
pub use engine::{
    ConnectorEngine, DiscoveredColumn, DiscoveredTable, EngineContext, QueryOutcome, QueryParam,
};
pub use error::{EngineError, EngineResult};
pub use local_file::{
    detect_upload_format, materialize_uploaded_file, validate_table_name, IngestError,
    LocalFileEngine, UploadFormat,
};
pub use postgres::PostgresEngine;
pub use redact::{sanitize_error, sanitize_error_with_secret};
pub use registry::{EngineFactory, EngineRegistry};
pub use secret::decrypt_secret;
pub use sqlguard::{guard, guard_expression, GuardError, GuardPlan, SqlDialect};
