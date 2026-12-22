//! Calma store crate: SQLite WAL metadata store with async repository traits,
//! embedded migrations and online backup (`VACUUM INTO`).

pub mod models;
pub mod sqlite;
pub mod traits;

pub use models::{
    compute_tree_content_hash, AssetBlobRecord, AssetChangeHistoryRow, AssetChangeSummary,
    AssetKind, AuditEvent, ChangeAction, ConnectorRecord, CursorType, DiscoveredColumn,
    DiscoveredTable, MaterializedAssetRow, NewWorkspaceCommit, PreparedAssetChange,
    PublishedDashboardSummary, SchemaPolicy, Session, SyncMode, SyncPipeline, SyncRun,
    SyncRunCompletion, SyncRunStatus, TreeEntry, User, UserRole, WorkspaceCommitRecord,
};
pub use sqlite::SqliteStore;
pub use traits::{
    AuditRepo, ConnectorRepo, DashboardReadRepo, SessionRepo, SyncRepo, UserRepo, WorkspaceRepo,
};
