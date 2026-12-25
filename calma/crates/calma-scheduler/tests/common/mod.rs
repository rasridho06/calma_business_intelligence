//! A store with processes to schedule, and a test clock (`NFR-4`).

// Not every test file uses every helper.
#![allow(dead_code)]

use std::sync::Arc;

use calma_scheduler::{format_time, Scheduler};
use calma_store::{
    ActivityRepo, DbtCommand, DbtRepo, DbtRunCompletion, DbtRunStatus, FireFilter, FireRow,
    Schedule, ScheduleDbtTarget, ScheduleRepo, ScheduleTargets, SqliteStore, SyncErrorClass,
    SyncRepo, SyncRunCompletion, SyncRunStatus,
};
use jiff::{SignedDuration, Timestamp};
use tempfile::TempDir;

pub const T0: &str = "2027-01-04T00:00:00Z";
pub const HOUR: i64 = 3600;

pub struct Env {
    pub dir: TempDir,
    pub store: Arc<SqliteStore>,
}

pub fn t0() -> Timestamp {
    T0.parse().unwrap()
}

pub fn after(seconds: i64) -> Timestamp {
    t0() + SignedDuration::from_secs(seconds)
}

impl Env {
    /// Two users, three pipelines `p1`–`p3`, and one `dbt` project `d1`.
    pub async fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let store = SqliteStore::connect(&dir.path().join("calma.db"))
            .await
            .unwrap();
        sqlx::raw_sql(
            "INSERT INTO users VALUES
                 ('ann', 'ann@example.com', 'Ann', 'h', 'admin', 0, 'T', 'T'),
                 ('bob', 'bob@example.com', 'Bob', 'h', 'editor', 0, 'T', 'T');
             INSERT INTO connectors (id, name, type, created_by, created_at, updated_at) VALUES
                 ('pg', 'shop db', 'postgres', 'ann', 'T', 'T'),
                 ('ch', 'warehouse', 'clickhouse', 'ann', 'T', 'T');
             INSERT INTO sync_pipelines
                 (id, name, source_connector_id, source_schema, source_table, target_connector_id,
                  target_database, target_table, primary_key_json, mode, schema_policy, created_by,
                  created_at, updated_at, owner_id)
                 SELECT p.value, p.value, 'pg', 'public', 'orders', 'ch', 'analytics', p.value,
                        '[\"id\"]', 'full_snapshot', 'pause_and_warn', 'ann', 'T', 'T', 'ann'
                 FROM json_each('[\"p1\", \"p2\", \"p3\"]') p;
             INSERT INTO dbt_projects
                 (id, name, source_mode, bundle_hash, target_connector_id, target_schema,
                  created_by, created_at, updated_at, owner_id)
                 VALUES ('d1', 'shop', 'managed_bundle', 'b0', 'ch', 'analytics', 'ann', 'T', 'T',
                         'ann');",
        )
        .execute(store.pool())
        .await
        .unwrap();
        Self {
            dir,
            store: Arc::new(store),
        }
    }

    /// A second process on the same database file.
    pub async fn other_process(&self) -> Arc<SqliteStore> {
        let db = self.dir.path().join("calma.db");
        Arc::new(SqliteStore::connect(&db).await.unwrap())
    }

    pub async fn tick(&self, now: Timestamp) {
        Scheduler::new(self.store.clone()).tick(now).await;
    }

    /// A schedule of `bob` that is due at `T0` for the first time.
    pub async fn schedule(&self, id: &str, cron: &str, syncs: &[&str], dbt: bool) -> Schedule {
        let schedule = Schedule {
            id: id.into(),
            name: id.into(),
            description: String::new(),
            cron: cron.into(),
            timezone: "UTC".into(),
            targets: ScheduleTargets {
                sync_pipeline_ids: syncs.iter().map(|s| s.to_string()).collect(),
                dbt: dbt.then(|| ScheduleDbtTarget {
                    project_id: "d1".into(),
                    command: DbtCommand::Build,
                    select: Some("tag:nightly".into()),
                    exclude: None,
                }),
            },
            paused: false,
            alerts_enabled: true,
            late_after_minutes: None,
            next_fire_at: Some(format_time(t0())),
            owner_id: "bob".into(),
            created_at: T0.into(),
            updated_at: T0.into(),
        };
        self.store.create_schedule(&schedule, "ann").await.unwrap();
        schedule
    }

    pub async fn next_fire_at(&self, id: &str) -> Option<String> {
        let schedule = self.store.get_schedule(id).await.unwrap().unwrap();
        schedule.next_fire_at
    }

    /// The fires of a schedule, oldest first.
    pub async fn fires(&self, id: &str) -> Vec<FireRow> {
        let mut fires = self
            .store
            .list_fires(&FireFilter {
                schedule_id: Some(id.into()),
                limit: 1000,
                ..FireFilter::default()
            })
            .await
            .unwrap();
        fires.reverse();
        fires
    }

    pub async fn statuses(&self, id: &str) -> Vec<String> {
        let fires = self.fires(id).await;
        fires.into_iter().map(|f| f.status).collect()
    }

    /// Ends the oldest queued sync as a worker would. `None` is a success.
    pub async fn end_sync(&self, now: Timestamp, error: Option<SyncErrorClass>) -> bool {
        let now = format_time(now);
        let Some(run) = self.store.claim_next_queued_run("w", &now).await.unwrap() else {
            return false;
        };
        if error == Some(SyncErrorClass::WorkerLost) {
            let reaped = self
                .store
                .reap_stale_runs("2099-01-01T00:00:00.000Z", &now)
                .await
                .unwrap();
            assert_eq!(reaped, [run.id]);
            return true;
        }
        self.store
            .complete_sync_run(&SyncRunCompletion {
                run_id: run.id,
                status: match error {
                    None => SyncRunStatus::Success,
                    Some(SyncErrorClass::SchemaDrift) => SyncRunStatus::PausedSchemaDrift,
                    Some(_) => SyncRunStatus::Failed,
                },
                rows_read: 0,
                rows_written: 0,
                bytes_written: 0,
                rows_skipped_null_cursor: 0,
                cursor_after: None,
                error_summary: error.map(|_| ROW_DATA.into()),
                error_class: error,
                target_schema_snapshot_json: None,
                finished_at: now,
            })
            .await
            .unwrap();
        true
    }

    /// Ends the oldest queued `dbt` run. `None` is a success.
    pub async fn end_dbt(&self, now: Timestamp, error: Option<&str>) -> bool {
        let now = format_time(now);
        let Some(run) = self.store.claim_next_dbt_run("w", &now).await.unwrap() else {
            return false;
        };
        self.store
            .complete_dbt_run(&DbtRunCompletion {
                run_id: run.id,
                project_id: run.project_id,
                status: if error.is_none() {
                    DbtRunStatus::Success
                } else {
                    DbtRunStatus::Failed
                },
                log_tail: String::new(),
                error_summary: error.map(str::to_string),
                finished_at: now,
                manifest_snapshot: None,
                node_results: Vec::new(),
            })
            .await
            .unwrap();
        true
    }
}

/// A database error that quotes a value and a statement (`NFR-3`).
pub const ROW_DATA: &str =
    "Cannot parse string 'jane@example.com' as Int64: while executing 'SELECT toInt64(email)'";

pub fn attempts(fire: &FireRow, target: &str) -> usize {
    fire.runs.iter().filter(|r| r.target_id == target).count()
}
