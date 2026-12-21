//! Calma store crate: SQLite WAL metadata store with async repository traits,
//! embedded migrations and online backup (`VACUUM INTO`).

pub mod models;
pub mod sqlite;
pub mod traits;

pub use models::{
    AuditEvent, ConnectorRecord, CursorType, DiscoveredColumn, DiscoveredTable,
    PublishedDashboardSummary, SchemaPolicy, Session, SyncMode, SyncPipeline, SyncRun,
    SyncRunCompletion, SyncRunStatus, User, UserRole,
};
pub use sqlite::SqliteStore;
pub use traits::{AuditRepo, ConnectorRepo, DashboardReadRepo, SessionRepo, SyncRepo, UserRepo};
