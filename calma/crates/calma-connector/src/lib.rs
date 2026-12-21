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

pub mod error;
pub mod redact;

pub use error::{EngineError, EngineResult};
pub use redact::sanitize_error;
