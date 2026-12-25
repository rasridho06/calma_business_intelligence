//! Calma store crate: SQLite WAL metadata store with async repository traits,
//! embedded migrations and online backup (`VACUUM INTO`).

mod activity;
mod history;
pub mod models;
mod schedule;
pub mod sqlite;
pub mod traits;

pub use models::{
    compute_tree_content_hash, ActivityUser, AssetBlobRecord, AssetChangeHistoryRow,
    AssetChangeSummary, AssetKind, AuditEvent, ChangeAction, ChangeFilter, ChangeRow,
    ConnectorRecord, ContractCheckRunRecord, ContractTargetType, ContractViolationRecord,
    CursorType, DbtCommand, DbtManifestSnapshot, DbtNodeColumnRecord, DbtNodeRecord,
    DbtProjectRecord, DbtProjectSummary, DbtResourceType, DbtRunCompletion, DbtRunNodeResultRecord,
    DbtRunRecord, DbtRunStatus, DbtSourceMode, DiscoveredColumn, DiscoveredTable, FireFilter,
    FireRow, FireRunRow, MaterializedAssetRow, NewDbtRun, NewWorkspaceCommit, PreparedAssetChange,
    PublishedDashboardSummary, RunFilter, RunKind, RunRow, RunSchedule, Schedule,
    ScheduleDbtTarget, ScheduleTargets, SchemaPolicy, Session, SyncErrorClass, SyncMode,
    SyncPipeline, SyncRun, SyncRunCompletion, SyncRunStatus, TreeEntry, User, UserRole,
    WorkspaceCommitRecord,
};
pub use sqlite::SqliteStore;
pub use traits::{
    ActivityRepo, AuditRepo, ConnectorRepo, ContractRepo, DashboardReadRepo, DbtRepo, ScheduleRepo,
    SessionRepo, SyncRepo, UserRepo, WorkspaceRepo,
};
