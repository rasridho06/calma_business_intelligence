//! Calma store crate: SQLite WAL metadata store with async repository traits,
//! embedded migrations and online backup (`VACUUM INTO`).

mod activity;
mod alerts;
mod history;
pub mod models;
mod query_console;
mod schedule;
pub mod sqlite;
pub mod traits;

pub use alerts::MAX_ALERT_ATTEMPTS;
pub use models::{
    compute_tree_content_hash, ActivityUser, AlertDelivery, AlertDestination, AlertResult,
    AssetBlobRecord, AssetChangeHistoryRow, AssetChangeSummary, AssetKind, AuditEvent,
    ChangeAction, ChangeFilter, ChangeRow, ConnectorRecord, ContractCheckRunRecord,
    ContractTargetType, ContractViolationRecord, CursorType, DbtCommand, DbtManifestSnapshot,
    DbtNodeColumnRecord, DbtNodeRecord, DbtProjectRecord, DbtProjectSummary, DbtResourceType,
    DbtRunCompletion, DbtRunNodeResultRecord, DbtRunRecord, DbtRunStatus, DbtSourceMode,
    DiscoveredColumn, DiscoveredTable, DueAlert, FireFilter, FireRow, FireRunRow,
    MaterializedAssetRow, NewDbtRun, NewWorkspaceCommit, PreparedAssetChange,
    PublishedDashboardSummary, QueryHistoryEntry, QueryHistoryFilter, RunFilter, RunKind, RunRow,
    RunSchedule, SavedQuery, SavedQueryUpdate, Schedule, ScheduleDbtTarget, ScheduleTargets,
    SchemaPolicy, Session, SyncErrorClass, SyncMode, SyncPipeline, SyncRun, SyncRunCompletion,
    SyncRunStatus, TreeEntry, User, UserRole, WorkspaceCommitRecord,
};
pub use sqlite::SqliteStore;
pub use traits::{
    ActivityRepo, AlertRepo, AuditRepo, ConnectorRepo, ContractRepo, DashboardReadRepo, DbtRepo,
    QueryConsoleRepo, ScheduleRepo, SessionRepo, SyncRepo, UserRepo, WorkspaceRepo,
};
