//! Calma store crate: SQLite WAL metadata store with async repository traits,
//! embedded migrations and online backup (`VACUUM INTO`).

pub mod models;
pub mod sqlite;
pub mod traits;

pub use models::{
    AuditEvent, ConnectorRecord, DiscoveredColumn, DiscoveredTable, PublishedDashboardSummary,
    Session, User, UserRole,
};
pub use sqlite::SqliteStore;
pub use traits::{AuditRepo, ConnectorRepo, DashboardReadRepo, SessionRepo, UserRepo};
