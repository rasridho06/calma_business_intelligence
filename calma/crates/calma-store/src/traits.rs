//! Async repository traits.
//!
//! The traits are storage-agnostic on purpose (`FR-2`): the M1 implementation
//! is SQLite/WAL, and a future PostgreSQL metadata store must be able to
//! satisfy the very same traits without touching the API or auth layers.

use async_trait::async_trait;
use calma_core::ApiError;

use crate::models::{
    AlertDelivery, AlertDestination, AlertResult, AssetBlobRecord, AssetChangeHistoryRow,
    AssetKind, AuditEvent, ChangeFilter, ChangeRow, ConnectorRecord, ContractCheckRunRecord,
    ContractTargetType, DbtNodeColumnRecord, DbtNodeRecord, DbtProjectRecord, DbtProjectSummary,
    DbtRunCompletion, DbtRunNodeResultRecord, DbtRunRecord, DiscoveredTable, DueAlert, FireFilter,
    FireRow, MaterializedAssetRow, NewDbtRun, NewWorkspaceCommit, PublishedDashboardSummary,
    QueryHistoryEntry, QueryHistoryFilter, RunFilter, RunRow, SavedQuery, SavedQueryUpdate,
    Schedule, Session, SyncPipeline, SyncRun, SyncRunCompletion, TreeEntry, User,
    WorkspaceCommitRecord,
};

/// CRUD access to the `users` table.
#[async_trait]
pub trait UserRepo {
    /// Inserts a new user. Fails with `ErrorCode::Conflict` when the id or the
    /// email is already taken.
    async fn create_user(&self, user: &User) -> Result<(), ApiError>;

    /// Looks a user up by primary key.
    async fn get_user_by_id(&self, id: &str) -> Result<Option<User>, ApiError>;

    /// Looks a user up by email. Callers must normalize the email
    /// (`trim().to_ascii_lowercase()`) before calling.
    async fn get_user_by_email(&self, email: &str) -> Result<Option<User>, ApiError>;

    /// Lists the users, ordered by creation time.
    ///
    /// `limit` caps the number of returned rows (`None` = no cap); `offset`
    /// skips the first rows. The HTTP layer always passes a cap, so the
    /// endpoint cannot be turned into an unbounded read.
    async fn list_users(&self, limit: Option<i64>, offset: i64) -> Result<Vec<User>, ApiError>;

    /// Updates an existing user row.
    async fn update_user(&self, user: &User) -> Result<(), ApiError>;

    /// Deletes a user; its sessions cascade away via the foreign key.
    /// Returns `false` when no such user exists.
    async fn delete_user(&self, id: &str) -> Result<bool, ApiError>;
}

/// Access to the `sessions` table.
#[async_trait]
pub trait SessionRepo {
    /// Inserts a new session row.
    async fn create_session(&self, session: &Session) -> Result<(), ApiError>;

    /// Looks a session up by its primary key (the SHA-256 hex of the token).
    async fn get_session(&self, id: &str) -> Result<Option<Session>, ApiError>;

    /// Deletes a single session. Returns `false` when no such session exists.
    async fn delete_session(&self, id: &str) -> Result<bool, ApiError>;

    /// Revokes every session of a user and returns the number of deleted rows.
    async fn revoke_user_sessions(&self, user_id: &str) -> Result<u64, ApiError>;
}

/// Append-only access to the `audit_events` table.
#[async_trait]
pub trait AuditRepo {
    /// Appends an audit event.
    async fn insert_audit_event(&self, event: &AuditEvent) -> Result<(), ApiError>;

    /// Lists the most recent audit events, newest first, capped at `limit`
    /// rows when `limit` is `Some`.
    async fn list_audit_events(&self, limit: Option<i64>) -> Result<Vec<AuditEvent>, ApiError>;
}

/// Read access to the change and run history (`Spec 01B FR-11`).
#[async_trait]
pub trait ActivityRepo {
    /// Lists changes of tracked objects, newest first, including deleted ones.
    async fn list_changes(&self, filter: &ChangeFilter) -> Result<Vec<ChangeRow>, ApiError>;

    /// Lists runs of all processes, newest first, including deleted ones.
    async fn list_runs(&self, filter: &RunFilter) -> Result<Vec<RunRow>, ApiError>;

    /// Lists fires of all schedules, newest first, including deleted ones.
    async fn list_fires(&self, filter: &FireFilter) -> Result<Vec<FireRow>, ApiError>;
}

/// CRUD access to the `connectors` table.
///
/// In this trait, `SyncRepo`, and `DbtRepo`, every method that changes a
/// tracked object also writes its audit event in the same transaction
/// (`Spec 01B FR-3`–`FR-5`). The actor of a creation is `created_by`. Deleted
/// objects stay in the database for the history, but no method returns them.
#[async_trait]
pub trait ConnectorRepo {
    /// Inserts a new connector.
    async fn create_connector(&self, connector: &ConnectorRecord) -> Result<(), ApiError>;

    /// Looks a connector up by primary key.
    async fn get_connector(&self, id: &str) -> Result<Option<ConnectorRecord>, ApiError>;

    /// Lists all connectors.
    async fn list_connectors(&self) -> Result<Vec<ConnectorRecord>, ApiError>;

    /// Updates the definition and secret of an existing connector.
    async fn update_connector(
        &self,
        connector: &ConnectorRecord,
        actor_id: &str,
    ) -> Result<(), ApiError>;

    /// Stores the outcome of a connection test. This is not a change of the
    /// connector, so it writes no audit event.
    async fn set_connector_status(
        &self,
        id: &str,
        last_error: Option<&str>,
        tested_at: &str,
    ) -> Result<(), ApiError>;

    /// Hides a connector and erases its secret and discovered tables
    /// (`Spec 01B FR-8`). Fails with `ErrorCode::Conflict` (`409`) while a
    /// pipeline, dataset, or `dbt` project uses it. Returns `false` when no
    /// such connector exists.
    async fn delete_connector(&self, id: &str, actor_id: &str) -> Result<bool, ApiError>;

    /// Registers an uploaded table and marks its connector as connected. A
    /// table with the same name is replaced and its file path returned.
    async fn register_uploaded_table(
        &self,
        table: &DiscoveredTable,
        actor_id: &str,
    ) -> Result<Option<String>, ApiError>;

    /// Replaces the discovered tables of a connector with the given set.
    ///
    /// The replacement happens in one transaction, so a failed discovery
    /// never leaves a half-updated table list behind (`FR-7`).
    async fn replace_discovered_tables(
        &self,
        connector_id: &str,
        tables: &[DiscoveredTable],
    ) -> Result<(), ApiError>;

    /// Lists the discovered tables of a connector, ordered by schema and name.
    async fn list_discovered_tables(
        &self,
        connector_id: &str,
    ) -> Result<Vec<DiscoveredTable>, ApiError>;

    /// Sets the `is_queryable` flag of a discovered table (`FR-10`).
    ///
    /// Returns `false` when the connector has no such table.
    async fn set_table_queryable(
        &self,
        connector_id: &str,
        table_id: &str,
        is_queryable: bool,
        actor_id: &str,
    ) -> Result<bool, ApiError>;
}

/// Read-only access to published dashboards (`FR-15`).
#[async_trait]
pub trait DashboardReadRepo {
    /// Lists dashboards that carry a non-null `published_commit_id`.
    async fn list_published_dashboards(&self) -> Result<Vec<PublishedDashboardSummary>, ApiError>;
}

/// Access to `sync_pipelines` and the `sync_runs` job queue (`FR-11`–`FR-13`,
/// `FR-19`, `EC-10`).
///
/// Timestamp parameters (`now`, `stale_before`) should be formatted uniformly
/// as RFC 3339 UTC with millisecond precision (`chrono::SecondsFormat::Millis`,
/// `use_z = true`, e.g. `YYYY-MM-DDTHH:MM:SS.sssZ`).
#[async_trait]
pub trait SyncRepo {
    /// Inserts a new sync pipeline. Fails with `ErrorCode::Conflict` on a
    /// duplicate id or name.
    async fn create_sync_pipeline(&self, pipeline: &SyncPipeline) -> Result<(), ApiError>;

    /// Looks a sync pipeline up by primary key.
    async fn get_sync_pipeline(&self, id: &str) -> Result<Option<SyncPipeline>, ApiError>;

    /// Lists all sync pipelines ordered by creation time and id.
    async fn list_sync_pipelines(&self) -> Result<Vec<SyncPipeline>, ApiError>;

    /// Returns the IDs of all pipelines referencing `connector_id` as either
    /// source or target connector (`FR-6`).
    async fn list_sync_pipelines_for_connector(
        &self,
        connector_id: &str,
    ) -> Result<Vec<String>, ApiError>;

    /// Updates an existing sync pipeline row inside a write transaction.
    /// Fails with `ErrorCode::SyncAlreadyRunning` (`409`) when an active
    /// (`queued` or `running`) run exists for the pipeline. Returns `false`
    /// when no such pipeline exists.
    async fn update_sync_pipeline(
        &self,
        pipeline: &SyncPipeline,
        actor_id: &str,
    ) -> Result<bool, ApiError>;

    /// Hides a sync pipeline inside a write transaction and keeps its runs
    /// (`Spec 01B FR-7`). Fails with `ErrorCode::SyncAlreadyRunning`
    /// (`409`) when an active (`queued` or `running`) run exists for the
    /// pipeline. Returns `false` when no such pipeline exists.
    async fn delete_sync_pipeline(&self, id: &str, actor_id: &str) -> Result<bool, ApiError>;

    /// Enqueues a new `queued` sync run, snapshotting the pipeline's current
    /// `last_cursor_value` into `cursor_before` and allocating the next
    /// monotonic `run_seq`. Fails with `ErrorCode::SyncAlreadyRunning` (`409`)
    /// when an active (`queued` or `running`) run already exists for the
    /// pipeline.
    async fn enqueue_sync_run(
        &self,
        pipeline_id: &str,
        triggered_by: &str,
        now: &str,
    ) -> Result<SyncRun, ApiError>;

    /// Atomically claims the oldest `queued` run for `worker_id`, setting
    /// `status = 'running'`, `started_at = now`, and `heartbeat_at = now`.
    async fn claim_next_queued_run(
        &self,
        worker_id: &str,
        now: &str,
    ) -> Result<Option<SyncRun>, ApiError>;

    /// Renews the lease heartbeat for a `running` run owned by `worker_id`.
    /// Returns `false` when the run is missing, no longer `running`, or owned
    /// by another worker.
    async fn heartbeat_sync_run(
        &self,
        run_id: &str,
        worker_id: &str,
        now: &str,
    ) -> Result<bool, ApiError>;

    /// Marks `running` runs whose `heartbeat_at` is `NULL` or older than
    /// `stale_before` as `failed` with `error_summary = 'WORKER_LOST'`,
    /// returning the reaped run IDs. Leaves `sync_pipelines.last_cursor_value`
    /// untouched.
    async fn reap_stale_runs(&self, stale_before: &str, now: &str)
        -> Result<Vec<String>, ApiError>;

    /// Records a terminal outcome for a non-terminal run. Advances
    /// `sync_pipelines.last_cursor_value` and `target_schema_snapshot_json`
    /// via `COALESCE` ONLY when `completion.status == SyncRunStatus::Success`.
    async fn complete_sync_run(&self, completion: &SyncRunCompletion) -> Result<(), ApiError>;

    /// Adds a column to the list of columns that a run added to its target
    /// table (`Spec 01B FR-10`).
    async fn record_added_column(
        &self,
        run_id: &str,
        name: &str,
        column_type: &str,
    ) -> Result<(), ApiError>;

    /// Looks a sync run up by primary key.
    async fn get_sync_run(&self, run_id: &str) -> Result<Option<SyncRun>, ApiError>;

    /// Lists recent sync runs for a pipeline, newest first (`run_seq DESC`).
    async fn list_sync_runs(&self, pipeline_id: &str, limit: i64)
        -> Result<Vec<SyncRun>, ApiError>;

    /// Returns `true` when the pipeline has a `queued` or `running` run.
    async fn has_active_sync_run(&self, pipeline_id: &str) -> Result<bool, ApiError>;
}

/// Content-addressed BI workspace VCS and HEAD materialization repository
/// (`FR-6`, `FR-14`, `FR-15`, `FR-17`, `FR-18`, `EC-3`, `EC-7`).
///
/// Timestamp parameters (`created_at`, `updated_at`) should be formatted
/// uniformly as RFC 3339 UTC with millisecond precision
/// (`chrono::SecondsFormat::Millis`, `use_z = true`, e.g.
/// `YYYY-MM-DDTHH:MM:SS.sssZ`).
#[async_trait]
pub trait WorkspaceRepo {
    /// Returns the current HEAD commit ID of `branch`, or `None` before the
    /// first commit.
    async fn get_branch_head(&self, branch: &str) -> Result<Option<String>, ApiError>;

    /// Atomically appends an immutable workspace commit inside `BEGIN IMMEDIATE`
    /// with per-asset optimistic concurrency (disjoint fast-forward vs
    /// `409 HEAD_MOVED`), set-based tree copy, `content_hash` calculation, and
    /// HEAD materialization updates.
    async fn append_workspace_commit(
        &self,
        req: &NewWorkspaceCommit,
    ) -> Result<WorkspaceCommitRecord, ApiError>;

    /// Fetches one commit and its asset change summaries by ID.
    async fn get_workspace_commit(
        &self,
        commit_id: &str,
    ) -> Result<Option<WorkspaceCommitRecord>, ApiError>;

    /// Lists commits on `branch` newest-first using deterministic monotonic
    /// `seq` cursor pagination.
    async fn list_workspace_commits(
        &self,
        branch: &str,
        limit: i64,
        cursor_commit_id: Option<&str>,
    ) -> Result<Vec<WorkspaceCommitRecord>, ApiError>;

    /// Lists all tree entries for `commit_id`, sorted by `(asset_type, asset_id)`.
    async fn list_commit_tree(&self, commit_id: &str) -> Result<Vec<TreeEntry>, ApiError>;

    /// Lists all tree entries together with their `canonical_json` blobs for
    /// `commit_id`, sorted by `(asset_type, asset_id)`.
    async fn get_commit_blobs(&self, commit_id: &str)
        -> Result<Vec<(TreeEntry, String)>, ApiError>;

    /// Batch-fetches `asset_blobs` rows for the given SHA-256 hashes.
    async fn get_blobs_by_hashes(
        &self,
        hashes: &[String],
    ) -> Result<Vec<AssetBlobRecord>, ApiError>;

    /// Lists an asset's change history newest-to-oldest (optionally bounded to
    /// commits at or before `up_to_commit_id` on the same branch).
    async fn list_asset_change_history(
        &self,
        asset_type: AssetKind,
        asset_id: &str,
        up_to_commit_id: Option<&str>,
    ) -> Result<Vec<AssetChangeHistoryRow>, ApiError>;

    /// Lists all materialized HEAD assets across `datasets`, `metrics`,
    /// `charts`, and `dashboards`.
    async fn list_head_assets(&self) -> Result<Vec<MaterializedAssetRow>, ApiError>;

    /// Fetches one materialized HEAD asset by type and ID.
    async fn get_head_asset(
        &self,
        asset_type: AssetKind,
        id: &str,
    ) -> Result<Option<MaterializedAssetRow>, ApiError>;

    /// Pins (or unpins when `commit_id` is `None`) a dashboard to a commit
    /// containing that dashboard (`FR-15`). Returns `None` when no such
    /// dashboard exists in HEAD.
    async fn set_dashboard_published_commit(
        &self,
        dashboard_id: &str,
        commit_id: Option<&str>,
        updated_at: &str,
    ) -> Result<Option<MaterializedAssetRow>, ApiError>;

    /// Lists published dashboards using their pinned `published_commit_id` blob
    /// (`title`, `canonical_json`, `blob_hash`) so HEAD drafts never leak to
    /// viewers (`FR-15`, `AC-10`).
    async fn list_published_dashboard_rows(&self) -> Result<Vec<MaterializedAssetRow>, ApiError>;

    /// Returns sorted distinct dataset IDs referencing `connector_id` in either
    /// HEAD `datasets` or any published dashboard's pinned commit tree (`FR-6`).
    async fn list_datasets_referencing_connector(
        &self,
        connector_id: &str,
    ) -> Result<Vec<String>, ApiError>;
}

/// Access to `dbt_projects`, `dbt_runs`, parsed `dbt_nodes`/`dbt_node_columns`,
/// and `dbt_run_node_results` (`Spec 02 FR-1`, `FR-5`, `FR-7`, `FR-8`, `FR-9`).
#[async_trait]
pub trait DbtRepo {
    async fn create_dbt_project(&self, project: &DbtProjectRecord) -> Result<(), ApiError>;
    async fn get_dbt_project(&self, id: &str) -> Result<Option<DbtProjectRecord>, ApiError>;
    async fn list_dbt_projects(&self) -> Result<Vec<DbtProjectRecord>, ApiError>;
    async fn list_dbt_project_summaries(&self) -> Result<Vec<DbtProjectSummary>, ApiError>;
    async fn update_dbt_project(
        &self,
        project: &DbtProjectRecord,
        actor_id: &str,
    ) -> Result<bool, ApiError>;

    /// Stores what an uploaded bundle contains. `details` is an object with
    /// further facts for the audit event. `replace_files` moves the unpacked
    /// files into place while no run can be added, so a run sees either the old
    /// or the new files (`Spec 03 FR-12`). Returns `false` when no such project
    /// exists.
    async fn record_dbt_bundle_upload(
        &self,
        project_id: &str,
        bundle_hash: &str,
        dbt_project_name: &str,
        details: serde_json::Value,
        actor_id: &str,
        replace_files: Box<dyn FnOnce() -> Result<(), ApiError> + Send>,
    ) -> Result<bool, ApiError>;

    /// Hides a project, removes its node catalog, and keeps its runs
    /// (`Spec 01B FR-7`).
    async fn delete_dbt_project(&self, id: &str, actor_id: &str) -> Result<bool, ApiError>;
    async fn list_dbt_projects_for_connector(
        &self,
        connector_id: &str,
    ) -> Result<Vec<String>, ApiError>;

    async fn count_dbt_nodes(&self, project_id: &str) -> Result<i64, ApiError>;

    async fn has_active_dbt_run(&self, project_id: &str) -> Result<bool, ApiError>;

    #[allow(clippy::too_many_arguments)]
    async fn record_artifact_import_snapshot(
        &self,
        project_id: &str,
        manifest_hash: &str,
        schema_version: &str,
        imported_at: &str,
        triggered_by: &str,
        nodes: &[DbtNodeRecord],
        columns: &[DbtNodeColumnRecord],
        run_results: &[DbtRunNodeResultRecord],
    ) -> Result<DbtRunRecord, ApiError>;

    async fn list_dbt_nodes(
        &self,
        project_id: &str,
    ) -> Result<
        Vec<(
            DbtNodeRecord,
            Vec<DbtNodeColumnRecord>,
            Option<DbtRunNodeResultRecord>,
        )>,
        ApiError,
    >;

    async fn get_dbt_node(
        &self,
        project_id: &str,
        unique_id: &str,
    ) -> Result<Option<(DbtNodeRecord, Vec<DbtNodeColumnRecord>)>, ApiError>;

    async fn list_dbt_runs(
        &self,
        project_id: &str,
        limit: i64,
    ) -> Result<Vec<DbtRunRecord>, ApiError>;

    async fn get_dbt_run(
        &self,
        run_id: &str,
    ) -> Result<Option<(DbtRunRecord, Vec<DbtRunNodeResultRecord>)>, ApiError>;

    async fn enqueue_dbt_run(&self, req: &NewDbtRun) -> Result<DbtRunRecord, ApiError>;

    async fn claim_next_dbt_run(
        &self,
        worker_id: &str,
        now: &str,
    ) -> Result<Option<DbtRunRecord>, ApiError>;

    async fn heartbeat_dbt_run(
        &self,
        run_id: &str,
        worker_id: &str,
        now: &str,
    ) -> Result<bool, ApiError>;

    async fn is_dbt_run_cancel_requested(&self, run_id: &str) -> Result<bool, ApiError>;

    async fn request_cancel_dbt_run(
        &self,
        run_id: &str,
        now: &str,
    ) -> Result<DbtRunRecord, ApiError>;

    async fn complete_dbt_run(&self, completion: &DbtRunCompletion) -> Result<(), ApiError>;

    async fn reap_stale_dbt_runs(
        &self,
        stale_before: &str,
        now: &str,
    ) -> Result<Vec<String>, ApiError>;
}

/// Access to `schedules` and `schedule_fires` (`Spec 03 M1`).
///
/// Every change of a schedule also writes its audit event, as for the other
/// tracked objects. All times are RFC 3339 UTC with milliseconds.
#[async_trait]
pub trait ScheduleRepo {
    /// Fails with `ErrorCode::Conflict` when a target does not exist.
    async fn create_schedule(&self, schedule: &Schedule, actor_id: &str) -> Result<(), ApiError>;

    async fn get_schedule(&self, id: &str) -> Result<Option<Schedule>, ApiError>;

    async fn list_schedules(&self) -> Result<Vec<Schedule>, ApiError>;

    /// Saves a schedule. The stored `next_fire_at` is kept unless the timing or
    /// `paused` changes (`FR-7`). Returns `false` when no such schedule exists.
    async fn update_schedule(&self, schedule: &Schedule, actor_id: &str) -> Result<bool, ApiError>;

    /// Hides a schedule and keeps its fires. Fails with `ErrorCode::Conflict`
    /// while a fire is open (`EC-6`).
    async fn delete_schedule(&self, id: &str, actor_id: &str) -> Result<bool, ApiError>;

    /// Starts a fire by hand (`FR-7`). Returns `None` when no such schedule
    /// exists and fails with `ErrorCode::Conflict` while a fire is open.
    async fn start_manual_fire(
        &self,
        id: &str,
        actor_id: &str,
        now: &str,
    ) -> Result<Option<FireRow>, ApiError>;

    /// Records the fire for `scheduled_for` and moves the schedule on to
    /// `next_fire_at` (`FR-5`, `FR-6`). `schedule` is the row the decision was
    /// based on: nothing happens when it changed since. `missed` records a time
    /// that is too old to run. Returns the fire if it is open.
    async fn record_due_fire(
        &self,
        schedule: &Schedule,
        scheduled_for: &str,
        missed: bool,
        next_fire_at: Option<&str>,
        now: &str,
    ) -> Result<Option<String>, ApiError>;

    /// Corrects a time that is too late after a clock change (`EC-2`), unless
    /// the schedule changed since it was read.
    async fn correct_next_fire(
        &self,
        schedule: &Schedule,
        next_fire_at: &str,
    ) -> Result<(), ApiError>;

    async fn list_open_fires(&self) -> Result<Vec<String>, ApiError>;

    /// Starts the runs of an open fire that are due and finishes the fire when
    /// nothing is left to do (`FR-9`–`FR-12`).
    async fn advance_fire(&self, fire_id: &str, now: &str) -> Result<(), ApiError>;

    /// The newest fire of every schedule that is not deleted.
    async fn latest_fires(&self) -> Result<Vec<FireRow>, ApiError>;
}

/// Access to `contract_check_runs` (`Spec 02 FR-13`).
#[async_trait]
pub trait ContractRepo {
    async fn insert_contract_check_run(&self, run: &ContractCheckRunRecord)
        -> Result<(), ApiError>;

    async fn list_contract_check_runs(
        &self,
        target_type: ContractTargetType,
        target_id: &str,
        limit: i64,
    ) -> Result<Vec<ContractCheckRunRecord>, ApiError>;

    /// The newest check of every target.
    async fn latest_contract_checks(&self) -> Result<Vec<ContractCheckRunRecord>, ApiError>;
}

/// Access to `alert_destinations` and `alert_deliveries` (`Spec 03 M2`).
///
/// Alerts themselves are created by `ScheduleRepo::advance_fire`.
#[async_trait]
pub trait AlertRepo {
    async fn list_alert_destinations(&self) -> Result<Vec<AlertDestination>, ApiError>;

    async fn get_alert_destination(&self, id: &str) -> Result<Option<AlertDestination>, ApiError>;

    /// Fails with `ErrorCode::Conflict` when there are already 10.
    async fn create_alert_destination(
        &self,
        destination: &AlertDestination,
        actor_id: &str,
    ) -> Result<(), ApiError>;

    /// Saves everything except the type. Returns `false` when it does not exist.
    async fn update_alert_destination(
        &self,
        destination: &AlertDestination,
        actor_id: &str,
    ) -> Result<bool, ApiError>;

    /// Also deletes its deliveries.
    async fn delete_alert_destination(&self, id: &str, actor_id: &str) -> Result<bool, ApiError>;

    /// Newest first.
    async fn list_alert_deliveries(&self, limit: i64) -> Result<Vec<AlertDelivery>, ApiError>;

    /// Starts one attempt of every due alert. No other process gets the same
    /// alert until the attempt had time to end.
    async fn claim_due_alerts(&self, now: &str) -> Result<Vec<DueAlert>, ApiError>;

    async fn finish_alert_attempt(
        &self,
        id: &str,
        attempt: i64,
        result: &AlertResult,
        now: &str,
    ) -> Result<(), ApiError>;

    /// Deletes deliveries that ended more than 90 days ago (`NFR-5`).
    async fn delete_old_alerts(&self, now: &str) -> Result<(), ApiError>;
}

/// Access to `query_history` and `saved_queries` (`Spec 04 QC-2`).
#[async_trait]
pub trait QueryConsoleRepo {
    /// Stores one query history row and applies retention for that user
    /// (90 days globally, at most 1,000 entries for `entry.user_id`).
    async fn record_query_history(&self, entry: &QueryHistoryEntry) -> Result<(), ApiError>;

    /// Lists query history newest first with keyset pagination.
    async fn list_query_history(
        &self,
        filter: &QueryHistoryFilter,
    ) -> Result<(Vec<QueryHistoryEntry>, Option<String>), ApiError>;

    /// Removes history older than 90 days relative to `now` and caps each user
    /// at the 1,000 newest entries (`OD-2`).
    async fn prune_query_history(&self, now: &str) -> Result<(), ApiError>;

    /// Lists all saved queries visible to writers (`OD-5`).
    async fn list_saved_queries(&self) -> Result<Vec<SavedQuery>, ApiError>;

    async fn get_saved_query(&self, id: &str) -> Result<Option<SavedQuery>, ApiError>;

    /// Creates a saved query and writes an audit event without the SQL text (`FR-19`).
    async fn create_saved_query(&self, query: &SavedQuery) -> Result<(), ApiError>;

    /// Updates a saved query if `update.version` matches and caller is owner or admin.
    /// Writes an audit event without the SQL text (`FR-18`, `FR-19`).
    async fn update_saved_query(
        &self,
        id: &str,
        update: &SavedQueryUpdate,
        actor_id: &str,
        is_admin: bool,
    ) -> Result<SavedQuery, ApiError>;

    /// Deletes a saved query if caller is owner or admin.
    /// Writes an audit event without the SQL text (`FR-19`).
    async fn delete_saved_query(
        &self,
        id: &str,
        actor_id: &str,
        is_admin: bool,
    ) -> Result<(), ApiError>;
}
