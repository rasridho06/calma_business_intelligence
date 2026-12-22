//! The connector engine: the trait every driver of the data plane implements.
//!
//! An engine knows **one** thing: how to talk to one kind of source system.
//! It never sees HTTP, it never sees a request body, and it never writes to
//! the metadata store — `calma-api` orchestrates that (`FR-6`, `FR-7`).

use async_trait::async_trait;
use calma_core::{HostAllowlist, QueryCaps, SecretString};
use calma_store::ConnectorRecord;
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use uuid::Uuid;

use crate::error::EngineResult;

/// A typed runtime query parameter bound safely at the engine wire/execution
/// layer (`FR-14`, `AC-10`).
#[derive(Debug, Clone, PartialEq)]
pub enum QueryParam {
    Text(String),
    Int64(i64),
    Float64(f64),
    Bool(bool),
    Date(NaiveDate),
    Timestamp(NaiveDateTime),
    Timestamptz(DateTime<Utc>),
    Uuid(Uuid),
}

/// The context of one engine call.
///
/// The secret is **decrypted** before the engine is called and lives only in
/// this struct; it is never written to a log, an error message or a response
/// (`NFR-1`).
pub struct EngineContext<'a> {
    /// The connector the call belongs to.
    pub connector: &'a ConnectorRecord,
    /// The decrypted password (empty when the connector has no secret).
    pub secret: SecretString,
    /// The host allowlist of the server (`None` in development without an
    /// allowlist).
    pub allowlist: Option<&'a HostAllowlist>,
    /// The tables registered for this connector in `data_source_tables`.
    ///
    /// Used by the `local_file` engine so only the connector's own registered
    /// Parquet files are exposed to DataFusion (`FR-10a.2`).
    pub tables: &'a [DiscoveredTable],
}

impl<'a> EngineContext<'a> {
    /// Build a context for a connector.
    pub fn new(
        connector: &'a ConnectorRecord,
        secret: SecretString,
        allowlist: Option<&'a HostAllowlist>,
    ) -> Self {
        Self {
            connector,
            secret,
            allowlist,
            tables: &[],
        }
    }

    /// Attach the connector's registered tables to this execution context.
    pub fn with_tables(mut self, tables: &'a [DiscoveredTable]) -> Self {
        self.tables = tables;
        self
    }
}

/// The outcome of a query.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QueryOutcome {
    /// The columns of the result: `(name, arrow type)`.
    pub columns: Vec<(String, String)>,
    /// The rows of the result.
    pub rows: Vec<Vec<serde_json::Value>>,
    /// The number of returned rows.
    pub row_count: usize,
    /// Whether the result was cut off by the row or byte cap.
    pub truncated: bool,
    /// The duration of the execution in milliseconds.
    pub elapsed_ms: u64,
}

/// A driver of the data plane.
#[async_trait]
pub trait ConnectorEngine: Send + Sync {
    /// The name of the connector type this engine serves.
    fn connector_type(&self) -> &'static str;

    /// Open a real connection, verify the credentials and discover the real
    /// schemas, tables and columns of the source system (`FR-7`).
    async fn discover(&self, ctx: &EngineContext<'_>) -> EngineResult<Vec<DiscoveredTable>>;

    /// Execute a read-only statement with typed bound parameters and return
    /// its rows (`FR-10a.3`, `FR-14`, `AC-10`).
    ///
    /// The statement was already checked by the SQL guard; the engine still
    /// enforces the read-only mode of the source system itself.
    async fn execute_parameterized(
        &self,
        ctx: &EngineContext<'_>,
        sql: &str,
        params: &[QueryParam],
        caps: &QueryCaps,
    ) -> EngineResult<QueryOutcome>;

    /// Execute a read-only statement without bound parameters and return its
    /// rows.
    ///
    /// Delegates to [`Self::execute_parameterized`] with an empty parameter
    /// slice so drivers never duplicate execution logic.
    async fn execute(
        &self,
        ctx: &EngineContext<'_>,
        sql: &str,
        caps: &QueryCaps,
    ) -> EngineResult<QueryOutcome> {
        self.execute_parameterized(ctx, sql, &[], caps).await
    }
}

/// The table of a source system, as the engine discovered it.
///
/// The type is the one of the metadata store, so the discovered tables can
/// be persisted without a conversion (`FR-7`).
pub type DiscoveredTable = calma_store::DiscoveredTable;

/// The column of a source system, as the engine discovered it.
pub type DiscoveredColumn = calma_store::DiscoveredColumn;
