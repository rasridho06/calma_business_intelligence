//! Calma Spec 03 M1 — firing, order, retries, and restarts, on real SQLite
//! files and with a test clock (`NFR-4`).

use std::sync::Arc;
use std::time::Instant;

use calma_core::{ApiError, ErrorCode};
use calma_scheduler::{format_time, Scheduler};
use calma_store::{
    ActivityRepo, DbtCommand, DbtRepo, DbtRunCompletion, DbtRunStatus, FireFilter, FireRow,
    Schedule, ScheduleDbtTarget, ScheduleRepo, ScheduleTargets, SqliteStore, SyncErrorClass,
    SyncRepo, SyncRunCompletion, SyncRunStatus,
};
use jiff::{SignedDuration, Timestamp};
use tempfile::TempDir;

const T0: &str = "2027-01-04T00:00:00Z";
const HOUR: i64 = 3600;

struct Env {
    dir: TempDir,
    store: Arc<SqliteStore>,
}

fn t0() -> Timestamp {
    T0.parse().unwrap()
}

fn after(seconds: i64) -> Timestamp {
    t0() + SignedDuration::from_secs(seconds)
}

impl Env {
    /// Two users, three pipelines `p1`–`p3`, and one `dbt` project `d1`.
    async fn new() -> Self {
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
    async fn other_process(&self) -> Arc<SqliteStore> {
        let db = self.dir.path().join("calma.db");
        Arc::new(SqliteStore::connect(&db).await.unwrap())
    }

    async fn tick(&self, now: Timestamp) {
        Scheduler::new(self.store.clone()).tick(now).await;
    }

    /// A schedule of `bob` that is due at `T0` for the first time.
    async fn schedule(&self, id: &str, cron: &str, syncs: &[&str], dbt: bool) -> Schedule {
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
            next_fire_at: Some(format_time(t0())),
            owner_id: "bob".into(),
            created_at: T0.into(),
            updated_at: T0.into(),
        };
        self.store.create_schedule(&schedule, "ann").await.unwrap();
        schedule
    }

    async fn next_fire_at(&self, id: &str) -> Option<String> {
        let schedule = self.store.get_schedule(id).await.unwrap().unwrap();
        schedule.next_fire_at
    }

    /// The fires of a schedule, oldest first.
    async fn fires(&self, id: &str) -> Vec<FireRow> {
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

    async fn statuses(&self, id: &str) -> Vec<String> {
        let fires = self.fires(id).await;
        fires.into_iter().map(|f| f.status).collect()
    }

    /// Ends the oldest queued sync as a worker would. `None` is a success.
    async fn end_sync(&self, now: Timestamp, error: Option<SyncErrorClass>) -> bool {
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
                error_summary: error.map(|_| "it failed".into()),
                error_class: error,
                target_schema_snapshot_json: None,
                finished_at: now,
            })
            .await
            .unwrap();
        true
    }

    /// Ends the oldest queued `dbt` run. `None` is a success.
    async fn end_dbt(&self, now: Timestamp, error: Option<&str>) -> bool {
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

fn attempts(fire: &FireRow, target: &str) -> usize {
    fire.runs.iter().filter(|r| r.target_id == target).count()
}

/// AC-3 without real databases: the order, the owner, and the saved settings.
#[tokio::test]
async fn dbt_starts_once_after_every_sync_succeeded() {
    let env = Env::new().await;
    env.schedule("s", "0 0 * * *", &["p1", "p2"], true).await;

    env.tick(after(-1)).await;
    assert!(env.fires("s").await.is_empty(), "not due yet");
    env.tick(after(1)).await;
    assert_eq!(env.fires("s").await[0].runs.len(), 2);
    assert_eq!(
        env.next_fire_at("s").await.as_deref(),
        Some("2027-01-05T00:00:00.000Z")
    );

    assert!(env.end_sync(after(10), None).await);
    env.tick(after(11)).await;
    assert_eq!(env.fires("s").await[0].runs.len(), 2, "one sync still runs");
    assert!(env.end_sync(after(20), None).await);
    for second in 21..25 {
        env.tick(after(second)).await;
    }
    let fire = env.fires("s").await.remove(0);
    assert_eq!((fire.status.as_str(), fire.runs.len()), ("open", 3));

    let runs = env.store.list_dbt_runs("d1", 10).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].command, DbtCommand::Build);
    assert_eq!(runs[0].select_expr.as_deref(), Some("tag:nightly"));
    assert_eq!(runs[0].triggered_by, "bob");

    assert!(env.end_dbt(after(30), None).await);
    env.tick(after(31)).await;
    let fire = env.fires("s").await.remove(0);
    assert_eq!(fire.status, "success");
    assert_eq!(fire.started_by.id, "bob");
    assert_eq!(fire.finished_at, Some(format_time(after(31))));
    assert_eq!(fire.scheduled_for, "2027-01-04T00:00:00.000Z");

    // A schedule without syncs starts dbt directly.
    env.schedule("only-dbt", "0 0 1 1 *", &[], true).await;
    env.tick(after(40)).await;
    assert_eq!(env.fires("only-dbt").await[0].runs[0].target_id, "d1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ac_04_two_schedulers_never_fire_twice() {
    let env = Env::new().await;
    env.schedule("s", "* * * * *", &["p1", "p2"], false).await;
    let other = env.other_process().await;

    for minute in 0..100 {
        let now = after(minute * 60);
        let [a, b] = [env.store.clone(), other.clone()]
            .map(|store| tokio::spawn(async move { Scheduler::new(store).tick(now).await }));
        a.await.unwrap();
        b.await.unwrap();
        while env.end_sync(now, None).await {}
    }
    env.tick(after(99 * 60)).await;

    let fires = env.fires("s").await;
    assert_eq!(fires.len(), 100);
    for fire in &fires {
        assert_eq!(fire.status, "success");
        assert_eq!((attempts(fire, "p1"), attempts(fire, "p2")), (1, 1));
    }
}

#[tokio::test]
async fn ac_05_a_new_scheduler_continues_an_open_fire() {
    // Stopped after 0, 1, or 2 steps of: fire recorded, first sync added.
    for stopped_after in ["fire", "one sync", "syncs"] {
        let env = Env::new().await;
        let schedule = env.schedule("s", "0 0 1 1 *", &["p1", "p2"], true).await;
        let now = format_time(t0());
        let fire = env
            .store
            .record_due_fire(
                &schedule,
                &now,
                false,
                Some("2028-01-01T00:00:00.000Z"),
                &now,
            )
            .await
            .unwrap()
            .unwrap();
        match stopped_after {
            "one sync" => {
                // Both syncs are added in one transaction, so this state only
                // exists when the second pipeline was busy.
                env.store.enqueue_sync_run("p2", "ann", &now).await.unwrap();
                env.store.advance_fire(&fire, &now).await.unwrap();
                assert_eq!(env.fires("s").await[0].runs.len(), 1);
            }
            "syncs" => {
                env.store.advance_fire(&fire, &now).await.unwrap();
                while env.end_sync(t0(), None).await {}
            }
            _ => {}
        }

        let restarted = Scheduler::new(env.other_process().await);
        for second in 1..6 {
            restarted.tick(after(second)).await;
            while env.end_sync(after(second), None).await {}
            while env.end_dbt(after(second), None).await {}
        }
        let fires = env.fires("s").await;
        assert_eq!(fires.len(), 1, "{stopped_after}");
        assert_eq!(fires[0].status, "success", "{stopped_after}");
        for target in ["p1", "p2", "d1"] {
            assert_eq!(attempts(&fires[0], target), 1, "{stopped_after}: {target}");
        }
    }
}

#[tokio::test]
async fn ac_06_downtime_overlap_and_pause() {
    let env = Env::new().await;
    env.schedule("s", "0 * * * *", &["p1"], false).await;

    // Down from 00:00 to 10:05: only 10:00 runs.
    env.tick(after(10 * HOUR + 300)).await;
    let fires = env.fires("s").await;
    assert_eq!(fires.len(), 1);
    assert_eq!(fires[0].scheduled_for, "2027-01-04T10:00:00.000Z");

    // The fire stays open for two hours.
    for hour in [11, 12] {
        env.tick(after(hour * HOUR + 1)).await;
    }
    let fires = env.fires("s").await;
    assert_eq!(
        env.statuses("s").await,
        ["open", "skipped_overlap", "skipped_overlap"]
    );
    assert!(fires[1].runs.is_empty() && fires[2].runs.is_empty());
    env.end_sync(after(12 * HOUR + 60), None).await;
    env.tick(after(12 * HOUR + 61)).await;

    // Paused for three hours, then resumed at 15:30.
    let mut schedule = env.store.get_schedule("s").await.unwrap().unwrap();
    schedule.paused = true;
    schedule.next_fire_at = None;
    env.store.update_schedule(&schedule, "bob").await.unwrap();
    for hour in 13..16 {
        env.tick(after(hour * HOUR + 1)).await;
    }
    assert_eq!(env.fires("s").await.len(), 3);

    // "Run now" while paused.
    let run_at = format_time(after(15 * HOUR + 60));
    let fire = env
        .store
        .start_manual_fire("s", "ann", &run_at)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (fire.trigger_kind.as_str(), fire.started_by.id.as_str()),
        ("manual", "ann")
    );
    assert_eq!(env.next_fire_at("s").await, None);
    let twice = env
        .store
        .start_manual_fire("s", "ann", &format_time(after(15 * HOUR + 61)))
        .await
        .unwrap_err();
    assert_eq!((twice.status, twice.code), (409, ErrorCode::Conflict));
    env.tick(after(15 * HOUR + 62)).await;
    env.end_sync(after(15 * HOUR + 63), None).await;
    env.tick(after(15 * HOUR + 64)).await;
    let runs = env.store.list_sync_runs("p1", 1).await.unwrap();
    assert_eq!(runs[0].triggered_by, "ann");

    schedule.paused = false;
    schedule.next_fire_at = Some(format_time(after(16 * HOUR)));
    env.store.update_schedule(&schedule, "bob").await.unwrap();
    env.tick(after(15 * HOUR + 1800)).await;
    assert_eq!(env.fires("s").await.len(), 4, "no catch-up after a pause");
    env.tick(after(16 * HOUR)).await;
    assert_eq!(env.fires("s").await.len(), 5);
}

#[tokio::test]
async fn ac_06_a_time_older_than_a_day_is_missed() {
    let env = Env::new().await;
    env.schedule("in-time", "0 0 4 1 *", &["p1"], false).await;
    // Exactly 24 hours late still runs.
    env.tick(after(24 * HOUR)).await;
    assert_eq!(env.statuses("in-time").await, ["open"]);

    let env = Env::new().await;
    env.schedule("late", "0 0 4 1 *", &["p1"], false).await;
    env.tick(after(48 * HOUR)).await;
    let fires = env.fires("late").await;
    assert_eq!(fires.len(), 1);
    assert_eq!(fires[0].status, "missed");
    assert!(fires[0].runs.is_empty());
    assert_eq!(fires[0].scheduled_for, "2027-01-04T00:00:00.000Z");
    assert_eq!(
        env.next_fire_at("late").await.as_deref(),
        Some("2028-01-04T00:00:00.000Z")
    );
}

/// Runs one fire to its end. The outcomes are used in order.
async fn play(
    syncs: &[Option<SyncErrorClass>],
    dbt: &[Option<&str>],
) -> (FireRow, Vec<Timestamp>, Vec<Timestamp>) {
    let env = Env::new().await;
    env.schedule("s", "0 0 1 1 *", &["p1"], true).await;
    let (mut syncs, mut dbt) = (syncs.iter(), dbt.iter());
    let (mut sync_at, mut dbt_at) = (Vec::new(), Vec::new());
    for step in 0..60 {
        let now = after(step * 10);
        env.tick(now).await;
        if let Some(outcome) = syncs.as_slice().first() {
            if env.end_sync(now, *outcome).await {
                syncs.next();
                sync_at.push(now);
            }
        }
        if let Some(outcome) = dbt.as_slice().first() {
            if env.end_dbt(now, *outcome).await {
                dbt.next();
                dbt_at.push(now);
            }
        }
    }
    assert!(syncs.as_slice().is_empty() && dbt.as_slice().is_empty());
    let fire = env.fires("s").await.remove(0);
    assert_ne!(fire.status, "open");
    (fire, sync_at, dbt_at)
}

#[tokio::test]
async fn ac_07_retry_rules() {
    use SyncErrorClass::{Authentication, SchemaDrift, Transient, WorkerLost};
    let seconds = |times: &[Timestamp]| -> Vec<i64> {
        times
            .iter()
            .map(|t| t.as_second() - t0().as_second())
            .collect()
    };

    let transient = [Some(Transient), Some(Transient), None];
    let (fire, sync_at, _) = play(&transient, &[None]).await;
    assert_eq!((attempts(&fire, "p1"), attempts(&fire, "d1")), (3, 1));
    assert_eq!(fire.status, "success");
    assert_eq!(seconds(&sync_at), [0, 60, 360]);

    let lost = [Some(WorkerLost), Some(WorkerLost)];
    let cases: [(&[Option<SyncErrorClass>], usize); 4] = [
        (&[Some(Authentication)], 1),
        (&[Some(SchemaDrift)], 1),
        (&lost, 2),
        (&[Some(Transient); 3], 3),
    ];
    for (outcomes, expected) in cases {
        let (fire, ..) = play(outcomes, &[]).await;
        assert_eq!(attempts(&fire, "p1"), expected, "{outcomes:?}");
        assert_eq!(attempts(&fire, "d1"), 0, "{outcomes:?}");
        assert_eq!(fire.status, "failed");
        assert_eq!(fire.error_code.as_deref(), Some("RUN_FAILED"));
    }

    let (fire, ..) = play(&[None], &[Some("dbt test exited with code 1")]).await;
    assert_eq!((attempts(&fire, "d1"), fire.status.as_str()), (1, "failed"));
    let (fire, _, dbt_at) = play(&[None], &[Some("SERVER_SHUTDOWN"), None]).await;
    assert_eq!(
        (attempts(&fire, "d1"), fire.status.as_str()),
        (2, "success")
    );
    assert_eq!(dbt_at[1].as_second() - dbt_at[0].as_second(), 60);
    // EC-11: a second restart is final.
    let twice = [Some("SERVER_SHUTDOWN"), Some("SERVER_SHUTDOWN")];
    let (fire, ..) = play(&[None], &twice).await;
    assert_eq!((attempts(&fire, "d1"), fire.status.as_str()), (2, "failed"));
}

/// FR-9: the other syncs still run when one fails.
#[tokio::test]
async fn a_failed_sync_does_not_stop_the_others() {
    let env = Env::new().await;
    env.schedule("s", "0 0 1 1 *", &["p1", "p2"], true).await;
    env.tick(t0()).await;
    env.end_sync(after(1), Some(SyncErrorClass::Upstream)).await;
    env.tick(after(2)).await;
    assert_eq!(env.statuses("s").await, ["open"]);
    env.end_sync(after(3), None).await;
    env.tick(after(4)).await;
    let fire = env.fires("s").await.remove(0);
    assert_eq!(fire.status, "failed");
    assert_eq!(attempts(&fire, "d1"), 0);
}

/// FR-11: a cancelled `dbt` run is not repeated, also when a restart ended it
/// before the worker saw the request.
#[tokio::test]
async fn cancelling_dbt_ends_the_fire_as_cancelled() {
    for ended_by in ["queue", "worker", "restart"] {
        let env = Env::new().await;
        env.schedule("s", "0 0 1 1 *", &[], true).await;
        env.tick(t0()).await;
        let run_id = env.fires("s").await[0].runs[0].id.clone();
        let now = format_time(after(1));
        if ended_by != "queue" {
            env.store
                .claim_next_dbt_run("w", &now)
                .await
                .unwrap()
                .unwrap();
        }
        env.store
            .request_cancel_dbt_run(&run_id, &now)
            .await
            .unwrap();
        if ended_by != "queue" {
            let summary = if ended_by == "restart" {
                "SERVER_SHUTDOWN"
            } else {
                "cancelled by user"
            };
            env.store
                .complete_dbt_run(&DbtRunCompletion {
                    run_id,
                    project_id: "d1".into(),
                    status: DbtRunStatus::Failed,
                    log_tail: String::new(),
                    error_summary: Some(summary.into()),
                    finished_at: now,
                    manifest_snapshot: None,
                    node_results: Vec::new(),
                })
                .await
                .unwrap();
        }
        env.tick(after(120)).await;
        let fire = env.fires("s").await.remove(0);
        assert_eq!(fire.status, "cancelled", "{ended_by}");
        assert_eq!(attempts(&fire, "d1"), 1, "{ended_by}");
    }
}

#[tokio::test]
async fn ac_08_a_busy_target_delays_the_run_for_at_most_a_day() {
    let env = Env::new().await;
    env.schedule("s", "0 0 4 1 *", &["p1"], false).await;
    let start = format_time(after(-60));
    env.store
        .enqueue_sync_run("p1", "ann", &start)
        .await
        .unwrap();
    env.tick(t0()).await;
    env.tick(after(HOUR)).await;
    let fire = env.fires("s").await.remove(0);
    assert_eq!((fire.status.as_str(), fire.runs.len()), ("open", 0));
    env.end_sync(after(HOUR), None).await;
    env.tick(after(HOUR + 1)).await;
    assert_eq!(env.fires("s").await[0].runs.len(), 1);

    let env = Env::new().await;
    env.schedule("s", "0 0 4 1 *", &["p1"], false).await;
    env.store
        .enqueue_sync_run("p1", "ann", &start)
        .await
        .unwrap();
    for hour in [0, 12, 24] {
        env.tick(after(hour * HOUR)).await;
        assert_eq!(env.statuses("s").await, ["open"]);
    }
    env.tick(after(24 * HOUR + 1)).await;
    let fire = env.fires("s").await.remove(0);
    assert_eq!(fire.status, "failed");
    assert_eq!(fire.error_code.as_deref(), Some("TARGET_BUSY"));
}

/// AC-8: an upload in another process and a scheduler that adds runs. The run
/// stores the hash of the files that are in place.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ac_08_a_run_never_sees_a_half_replaced_bundle() {
    let env = Env::new().await;
    env.schedule("s", "* * * * *", &[], true).await;
    let uploader = env.other_process().await;
    let files = env.dir.path().join("files");
    std::fs::write(&files, "b0").unwrap();

    let (mut refused, mut accepted) = (0, 0);
    for round in 0..100 {
        let now = after(round * 60);
        let hash = format!("b{}", round + 1);
        let upload = {
            let (store, files, hash) = (uploader.clone(), files.clone(), hash.clone());
            tokio::spawn(async move {
                // Every second upload starts later, so that both sides win.
                let late = round % 2 * round * 40;
                tokio::time::sleep(std::time::Duration::from_micros(late as u64)).await;
                let contents = hash.clone();
                let replace: Box<dyn FnOnce() -> Result<(), ApiError> + Send> =
                    Box::new(move || {
                        std::fs::write(&files, contents).unwrap();
                        Ok(())
                    });
                store
                    .record_dbt_bundle_upload(
                        "d1",
                        &hash,
                        "shop",
                        serde_json::json!({}),
                        "ann",
                        replace,
                    )
                    .await
            })
        };
        let scheduler = Scheduler::new(env.store.clone());
        let tick = tokio::spawn(async move { scheduler.tick(now).await });
        let upload = upload.await.unwrap();
        tick.await.unwrap();

        let in_place = std::fs::read_to_string(&files).unwrap();
        match upload {
            Ok(found) => {
                assert!(found);
                assert_eq!(in_place, hash);
                accepted += 1;
            }
            Err(err) => {
                assert_eq!((err.status, err.code), (409, ErrorCode::DbtAlreadyRunning));
                assert_ne!(in_place, hash);
                refused += 1;
            }
        }
        let definition: String = sqlx::query_scalar(
            "SELECT definition_json FROM dbt_runs ORDER BY run_seq DESC LIMIT 1",
        )
        .fetch_one(env.store.pool())
        .await
        .unwrap();
        let definition: serde_json::Value = serde_json::from_str(&definition).unwrap();
        assert_eq!(definition["settings"]["bundleHash"], in_place.as_str());
        assert!(env.end_dbt(now, None).await);
        env.tick(now).await;
    }
    println!("uploads: {accepted} before the run, {refused} refused");
    assert!(
        accepted > 0 && refused > 0,
        "the race must have both results"
    );
    assert_eq!(env.fires("s").await.len(), 100);
}

/// EC-1 and EC-2: the system clock moves back or was ahead for a while.
#[tokio::test]
async fn clock_changes_neither_repeat_nor_delay_a_fire() {
    let env = Env::new().await;
    env.schedule("s", "0 * * * *", &["p1"], false).await;
    env.tick(t0()).await;
    env.end_sync(t0(), None).await;
    env.tick(after(1)).await;

    // Back by 30 minutes: midnight comes again, but it already has a fire.
    env.tick(after(-1800)).await;
    assert_eq!(
        env.next_fire_at("s").await.as_deref(),
        Some("2027-01-04T00:00:00.000Z")
    );
    env.tick(after(5)).await;
    assert_eq!(env.fires("s").await.len(), 1);
    assert_eq!(
        env.next_fire_at("s").await.as_deref(),
        Some("2027-01-04T01:00:00.000Z")
    );

    // A year ahead and back again.
    env.tick(after(365 * 24 * HOUR)).await;
    env.end_sync(after(2), None).await;
    env.tick(after(10)).await;
    assert_eq!(
        env.next_fire_at("s").await.as_deref(),
        Some("2027-01-04T01:00:00.000Z")
    );
}

/// EC-5 and EC-6: an open fire keeps its targets and its schedule.
#[tokio::test]
async fn an_open_fire_keeps_its_targets() {
    let env = Env::new().await;
    let mut schedule = env.schedule("s", "0 0 4 1 *", &["p1"], true).await;
    env.tick(t0()).await;
    schedule.targets = ScheduleTargets {
        sync_pipeline_ids: vec!["p2".into()],
        dbt: None,
    };
    env.store.update_schedule(&schedule, "bob").await.unwrap();

    // Only the open fire still uses `p1` and `d1`.
    for err in [
        env.store.delete_schedule("s", "bob").await.unwrap_err(),
        env.store.delete_dbt_project("d1", "bob").await.unwrap_err(),
    ] {
        assert_eq!((err.status, err.code), (409, ErrorCode::Conflict));
    }
    env.end_sync(after(1), None).await;
    let err = env
        .store
        .delete_sync_pipeline("p1", "bob")
        .await
        .unwrap_err();
    assert_eq!(
        err.details,
        Some(serde_json::json!({ "scheduleIds": ["s"] }))
    );

    env.tick(after(2)).await;
    env.end_dbt(after(3), None).await;
    env.tick(after(4)).await;
    let fire = env.fires("s").await.remove(0);
    assert_eq!(fire.status, "success");
    assert_eq!((attempts(&fire, "p1"), attempts(&fire, "p2")), (1, 0));
    assert!(env.store.delete_sync_pipeline("p1", "bob").await.unwrap());
    assert!(env.store.delete_dbt_project("d1", "bob").await.unwrap());
    assert!(env.store.delete_schedule("s", "bob").await.unwrap());
}

/// EC-3: a locked database delays the scheduler but does not stop it.
#[tokio::test]
async fn a_locked_database_only_delays_a_fire() {
    let env = Env::new().await;
    env.schedule("s", "0 0 4 1 *", &["p1"], false).await;
    let other = env.other_process().await;
    let lock = other.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
    env.tick(t0()).await;
    assert!(env.fires("s").await.is_empty());
    drop(lock);
    env.tick(after(10)).await;
    assert_eq!(env.statuses("s").await, ["open"]);
}

/// AC-15 / NFR-2.
#[tokio::test]
#[ignore = "speed: cargo test --release -p calma-scheduler -- --ignored --nocapture"]
async fn ac_15_idle_cost() {
    let env = Env::new().await;
    for i in 0..200 {
        env.schedule(&format!("s{i}"), "0 6 * * *", &["p1", "p2", "p3"], true)
            .await;
    }
    sqlx::query("UPDATE schedules SET next_fire_at = '2027-01-04T06:00:00.000Z'")
        .execute(env.store.pool())
        .await
        .unwrap();
    let scheduler = Scheduler::new(env.store.clone());
    let mut times = Vec::new();
    for second in 0..100 {
        let start = Instant::now();
        scheduler.tick(after(second * 2)).await;
        times.push(start.elapsed());
    }
    times.sort();
    println!("idle loop: p50 {:?}, p95 {:?}", times[50], times[95]);
    assert!(times[95].as_millis() < 50);
    assert!(env.fires("s0").await.is_empty());
}
