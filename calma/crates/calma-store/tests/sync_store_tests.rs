//! Calma Spec 01 — Milestone M3 `SyncRepo` store integration tests.
//!
//! Covers `sync_pipelines` / `sync_runs` schema (`0002_m3_sync_engine.sql`),
//! single-active-run partial unique index (`EC-10`), atomic worker leasing and
//! `WORKER_LOST` stale reaping (`FR-19`, `AC-14`), cursor/snapshot preservation
//! semantics (`EC-6`, `AC-9`), and connector referential integrity (`FR-6`).

use calma_core::ErrorCode;
use calma_store::{
    ConnectorRecord, ConnectorRepo, CursorType, SchemaPolicy, SqliteStore, SyncMode, SyncPipeline,
    SyncRepo, SyncRunCompletion, SyncRunStatus, User, UserRepo, UserRole,
};
use tempfile::TempDir;

const T0: &str = "2026-12-21T00:00:00Z";
const T1: &str = "2026-12-21T00:01:00Z";
const T2: &str = "2026-12-21T00:02:00Z";
const T3: &str = "2026-12-21T00:03:00Z";
const T4: &str = "2026-12-21T00:04:00Z";

fn sample_user(id: &str) -> User {
    User {
        id: id.to_string(),
        email: format!("{id}@example.com"),
        name: "Sync Tester".to_string(),
        password_hash: "$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$hash".to_string(),
        role: UserRole::Admin,
        disabled: false,
        created_at: T0.to_string(),
        updated_at: T0.to_string(),
    }
}

fn sample_connector(id: &str, connector_type: &str, created_by: &str) -> ConnectorRecord {
    ConnectorRecord {
        id: id.to_string(),
        name: format!("connector-{id}"),
        connector_type: connector_type.to_string(),
        host: Some("127.0.0.1".to_string()),
        port: Some(if connector_type == "postgres" {
            5432
        } else {
            8123
        }),
        database_name: Some("analytics".to_string()),
        schema_name: Some("public".to_string()),
        username: Some("calma".to_string()),
        password_ciphertext: None,
        password_nonce: None,
        key_id: None,
        tls: false,
        status: "connected".to_string(),
        last_error: None,
        last_tested_at: Some(T0.to_string()),
        created_by: created_by.to_string(),
        created_at: T0.to_string(),
        updated_at: T0.to_string(),
    }
}

fn sample_pipeline(id: &str, name: &str, source: &str, target: &str) -> SyncPipeline {
    SyncPipeline {
        id: id.to_string(),
        name: name.to_string(),
        source_connector_id: source.to_string(),
        source_schema: "public".to_string(),
        source_table: "orders".to_string(),
        target_connector_id: target.to_string(),
        target_database: "analytics".to_string(),
        target_table: "orders_ch".to_string(),
        primary_key: vec!["id".to_string()],
        mode: SyncMode::Incremental,
        cursor_column: Some("updated_at".to_string()),
        cursor_type: Some(CursorType::Timestamp),
        last_cursor_value: None,
        schema_policy: SchemaPolicy::PauseAndWarn,
        target_schema_snapshot_json: None,
        batch_size: 10_000,
        cursor_lookback_seconds: 300,
        cursor_safety_lag_seconds: 0,
        exclude_columns: vec!["raw_blob".to_string()],
        description: String::new(),
        owner_id: "user-1".to_string(),
        created_by: "user-1".to_string(),
        created_at: T0.to_string(),
        updated_at: T0.to_string(),
    }
}

async fn setup_store(dir: &TempDir) -> SqliteStore {
    let store = SqliteStore::connect(&dir.path().join("calma.db"))
        .await
        .expect("store must open");
    store.create_user(&sample_user("user-1")).await.unwrap();
    store
        .create_connector(&sample_connector("conn-pg", "postgres", "user-1"))
        .await
        .unwrap();
    store
        .create_connector(&sample_connector("conn-ch", "clickhouse", "user-1"))
        .await
        .unwrap();
    store
        .create_connector(&sample_connector("conn-other", "postgres", "user-1"))
        .await
        .unwrap();
    store
}

#[tokio::test]
async fn pipeline_crud_duplicate_name_conflict_and_connector_refs() {
    let dir = TempDir::new().unwrap();
    let store = setup_store(&dir).await;

    let mut pipeline = sample_pipeline("pipe-1", "orders-sync", "conn-pg", "conn-ch");
    store
        .create_sync_pipeline(&pipeline)
        .await
        .expect("pipeline must be created");

    let fetched = store
        .get_sync_pipeline("pipe-1")
        .await
        .unwrap()
        .expect("pipeline must exist");
    assert_eq!(fetched, pipeline);
    assert!(store.get_sync_pipeline("missing").await.unwrap().is_none());

    let listed = store.list_sync_pipelines().await.unwrap();
    assert_eq!(listed, vec![pipeline.clone()]);

    // Duplicate pipeline name returns 409 Conflict.
    let dup = sample_pipeline("pipe-dup", "orders-sync", "conn-pg", "conn-ch");
    let err = store
        .create_sync_pipeline(&dup)
        .await
        .expect_err("duplicate name must fail");
    assert_eq!(err.status, 409);
    assert_eq!(err.code, ErrorCode::Conflict);

    // Connector lookup finds pipelines referencing either source or target.
    assert_eq!(
        store
            .list_sync_pipelines_for_connector("conn-pg")
            .await
            .unwrap(),
        vec!["pipe-1".to_string()]
    );
    assert_eq!(
        store
            .list_sync_pipelines_for_connector("conn-ch")
            .await
            .unwrap(),
        vec!["pipe-1".to_string()]
    );
    assert!(store
        .list_sync_pipelines_for_connector("conn-other")
        .await
        .unwrap()
        .is_empty());

    // A pipeline referencing the same connector as source and target appears once.
    let self_ref = sample_pipeline("pipe-2", "self-ref", "conn-other", "conn-other");
    store.create_sync_pipeline(&self_ref).await.unwrap();
    assert_eq!(
        store
            .list_sync_pipelines_for_connector("conn-other")
            .await
            .unwrap(),
        vec!["pipe-2".to_string()]
    );

    // Deleting a referenced connector is blocked by FK constraint.
    let fk_err = store
        .delete_connector("conn-pg", "user-1")
        .await
        .expect_err("referenced connector delete must fail");
    assert_eq!(fk_err.status, 409);
    assert_eq!(fk_err.code, ErrorCode::Conflict);

    // Update round-trips and returns false when missing.
    pipeline.batch_size = 5_000;
    pipeline.mode = SyncMode::FullSnapshot;
    pipeline.cursor_column = None;
    pipeline.cursor_type = None;
    pipeline.updated_at = T1.to_string();
    assert!(store
        .update_sync_pipeline(&pipeline, "user-1")
        .await
        .unwrap());
    assert_eq!(
        store
            .get_sync_pipeline("pipe-1")
            .await
            .unwrap()
            .unwrap()
            .batch_size,
        5_000
    );
    let mut missing = pipeline.clone();
    missing.id = "does-not-exist".to_string();
    assert!(!store
        .update_sync_pipeline(&missing, "user-1")
        .await
        .unwrap());

    // Deleting a pipeline keeps its finished runs for the history (Spec 01B FR-7).
    let run = store
        .enqueue_sync_run("pipe-1", "user-1", T1)
        .await
        .unwrap();
    store
        .complete_sync_run(&SyncRunCompletion {
            run_id: run.id.clone(),
            status: SyncRunStatus::Failed,
            rows_read: 0,
            rows_written: 0,
            bytes_written: 0,
            rows_skipped_null_cursor: 0,
            cursor_after: None,
            error_summary: Some("terminal".to_string()),
            error_class: None,
            target_schema_snapshot_json: None,
            finished_at: T2.to_string(),
        })
        .await
        .unwrap();
    assert!(store
        .delete_sync_pipeline("pipe-1", "user-1")
        .await
        .unwrap());
    assert!(!store
        .delete_sync_pipeline("pipe-1", "user-1")
        .await
        .unwrap());
    assert!(store.get_sync_pipeline("pipe-1").await.unwrap().is_none());
    assert!(store.get_sync_run(&run.id).await.unwrap().is_some());

    store.close().await;
}

#[tokio::test]
async fn enqueue_snapshots_cursor_allocates_run_seq_and_enforces_single_active_run() {
    let dir = TempDir::new().unwrap();
    let store = setup_store(&dir).await;

    let mut pipeline = sample_pipeline("pipe-1", "orders-sync", "conn-pg", "conn-ch");
    pipeline.last_cursor_value = Some(T0.to_string());
    store.create_sync_pipeline(&pipeline).await.unwrap();

    // Missing pipeline returns 404 NotFound.
    let missing_err = store
        .enqueue_sync_run("missing", "user-1", T1)
        .await
        .expect_err("missing pipeline must fail");
    assert_eq!(missing_err.status, 404);
    assert_eq!(missing_err.code, ErrorCode::NotFound);

    assert!(!store.has_active_sync_run("pipe-1").await.unwrap());

    // First enqueue allocates run_seq = 1 and snapshots last_cursor_value into cursor_before.
    let run1 = store
        .enqueue_sync_run("pipe-1", "user-1", T1)
        .await
        .unwrap();
    assert_eq!(run1.run_seq, 1);
    assert_eq!(run1.status, SyncRunStatus::Queued);
    assert_eq!(run1.cursor_before.as_deref(), Some(T0));
    assert_eq!(run1.cursor_after, None);
    assert_eq!(run1.started_at, None);
    assert_eq!(run1.heartbeat_at, None);
    assert!(store.has_active_sync_run("pipe-1").await.unwrap());

    // Second enqueue while queued fails with 409 SYNC_ALREADY_RUNNING.
    let err = store
        .enqueue_sync_run("pipe-1", "user-1", T1)
        .await
        .expect_err("second active run must be rejected");
    assert_eq!(err.status, 409);
    assert_eq!(err.code, ErrorCode::SyncAlreadyRunning);

    // Completing run 1 releases the active slot and advances cursor.
    store
        .complete_sync_run(&SyncRunCompletion {
            run_id: run1.id.clone(),
            status: SyncRunStatus::Success,
            rows_read: 10,
            rows_written: 10,
            bytes_written: 2048,
            rows_skipped_null_cursor: 0,
            cursor_after: Some(T1.to_string()),
            error_summary: None,
            error_class: None,
            target_schema_snapshot_json: None,
            finished_at: T2.to_string(),
        })
        .await
        .unwrap();
    assert!(!store.has_active_sync_run("pipe-1").await.unwrap());

    // Concurrent enqueue race yields exactly one Ok (run_seq = 2) and one SyncAlreadyRunning.
    let (res_a, res_b) = tokio::join!(
        store.enqueue_sync_run("pipe-1", "user-1", T2),
        store.enqueue_sync_run("pipe-1", "user-1", T2)
    );
    let (ok_run, err) = match (res_a, res_b) {
        (Ok(r), Err(e)) | (Err(e), Ok(r)) => (r, e),
        other => panic!("expected exactly one Ok and one Err, got {other:?}"),
    };
    assert_eq!(ok_run.run_seq, 2);
    assert_eq!(ok_run.cursor_before.as_deref(), Some(T1));
    assert_eq!(err.status, 409);
    assert_eq!(err.code, ErrorCode::SyncAlreadyRunning);

    // list_sync_runs orders newest first by run_seq and obeys limit.
    let runs = store.list_sync_runs("pipe-1", 10).await.unwrap();
    assert_eq!(
        runs.iter().map(|r| r.run_seq).collect::<Vec<_>>(),
        vec![2, 1]
    );
    let limited = store.list_sync_runs("pipe-1", 1).await.unwrap();
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].run_seq, 2);

    store.close().await;
}

#[tokio::test]
async fn concurrent_claim_next_queued_run_grants_exclusive_lease() {
    let dir = TempDir::new().unwrap();
    let store = setup_store(&dir).await;

    let pipeline = sample_pipeline("pipe-1", "orders-sync", "conn-pg", "conn-ch");
    store.create_sync_pipeline(&pipeline).await.unwrap();
    let queued = store
        .enqueue_sync_run("pipe-1", "user-1", T0)
        .await
        .unwrap();

    let (claim_a, claim_b) = tokio::join!(
        store.claim_next_queued_run("worker-a", T1),
        store.claim_next_queued_run("worker-b", T1)
    );
    let claimed = match (claim_a.unwrap(), claim_b.unwrap()) {
        (Some(run), None) | (None, Some(run)) => run,
        other => panic!("expected exactly one worker to claim the run, got {other:?}"),
    };
    assert_eq!(claimed.id, queued.id);
    assert_eq!(claimed.status, SyncRunStatus::Running);
    assert!(matches!(
        claimed.worker_id.as_deref(),
        Some("worker-a") | Some("worker-b")
    ));
    assert_eq!(claimed.started_at.as_deref(), Some(T1));
    assert_eq!(claimed.heartbeat_at.as_deref(), Some(T1));

    // No queued runs remain.
    assert!(store
        .claim_next_queued_run("worker-c", T2)
        .await
        .unwrap()
        .is_none());

    // Heartbeat succeeds only for the owning worker.
    let owner = claimed.worker_id.as_deref().unwrap();
    assert!(store
        .heartbeat_sync_run(&claimed.id, owner, T2)
        .await
        .unwrap());
    assert!(!store
        .heartbeat_sync_run(&claimed.id, "other-worker", T2)
        .await
        .unwrap());
    assert_eq!(
        store
            .get_sync_run(&claimed.id)
            .await
            .unwrap()
            .unwrap()
            .heartbeat_at
            .as_deref(),
        Some(T2)
    );

    store.close().await;
}

#[tokio::test]
async fn reap_stale_runs_marks_worker_lost_preserves_cursor_and_releases_active_slot() {
    let dir = TempDir::new().unwrap();
    let store = setup_store(&dir).await;

    let mut pipeline = sample_pipeline("pipe-1", "orders-sync", "conn-pg", "conn-ch");
    pipeline.last_cursor_value = Some(T0.to_string());
    store.create_sync_pipeline(&pipeline).await.unwrap();

    store
        .enqueue_sync_run("pipe-1", "user-1", T0)
        .await
        .unwrap();
    let run1 = store
        .claim_next_queued_run("worker-dead", T1)
        .await
        .unwrap()
        .expect("run must be claimed");

    // Cutoff earlier than heartbeat leaves the run untouched.
    assert!(store.reap_stale_runs(T0, T2).await.unwrap().is_empty());
    assert_eq!(
        store.get_sync_run(&run1.id).await.unwrap().unwrap().status,
        SyncRunStatus::Running
    );

    // Cutoff newer than heartbeat marks the run failed with WORKER_LOST.
    let reaped = store.reap_stale_runs(T2, T3).await.unwrap();
    assert_eq!(reaped, vec![run1.id.clone()]);

    let reaped_run = store.get_sync_run(&run1.id).await.unwrap().unwrap();
    assert_eq!(reaped_run.status, SyncRunStatus::Failed);
    assert_eq!(reaped_run.error_summary.as_deref(), Some("WORKER_LOST"));
    assert_eq!(reaped_run.finished_at.as_deref(), Some(T3));

    // Late heartbeat and late completion from the dead worker are rejected.
    assert!(!store
        .heartbeat_sync_run(&run1.id, "worker-dead", T3)
        .await
        .unwrap());
    let late_err = store
        .complete_sync_run(&SyncRunCompletion {
            run_id: run1.id.clone(),
            status: SyncRunStatus::Success,
            rows_read: 5,
            rows_written: 5,
            bytes_written: 100,
            rows_skipped_null_cursor: 0,
            cursor_after: Some(T4.to_string()),
            error_summary: None,
            error_class: None,
            target_schema_snapshot_json: Some("{\"stale\":true}".to_string()),
            finished_at: T4.to_string(),
        })
        .await
        .expect_err("completing a reaped run must fail");
    assert_eq!(late_err.status, 409);
    assert_eq!(late_err.code, ErrorCode::Conflict);

    // Cursor remains intact and error_summary stays WORKER_LOST.
    assert_eq!(
        store
            .get_sync_pipeline("pipe-1")
            .await
            .unwrap()
            .unwrap()
            .last_cursor_value
            .as_deref(),
        Some(T0)
    );
    assert_eq!(
        store
            .get_sync_run(&run1.id)
            .await
            .unwrap()
            .unwrap()
            .error_summary
            .as_deref(),
        Some("WORKER_LOST")
    );

    // Partial unique index slot is released so run_seq = 2 enqueues cleanly.
    let run2 = store
        .enqueue_sync_run("pipe-1", "user-1", T4)
        .await
        .unwrap();
    assert_eq!(run2.run_seq, 2);
    assert_eq!(run2.cursor_before.as_deref(), Some(T0));

    store.close().await;
}

#[tokio::test]
async fn reap_stale_runs_handles_mixed_rfc3339_precision_and_null_heartbeat() {
    let dir = TempDir::new().unwrap();
    let store = setup_store(&dir).await;

    let pipe_frac = sample_pipeline("pipe-frac", "frac-sync", "conn-pg", "conn-ch");
    let pipe_null = sample_pipeline("pipe-null", "null-sync", "conn-pg", "conn-ch");
    store.create_sync_pipeline(&pipe_frac).await.unwrap();
    store.create_sync_pipeline(&pipe_null).await.unwrap();

    // Healthy run whose heartbeat has `.500Z` must NOT be falsely reaped when
    // stale_before omits fractional seconds (`'.'` < `'Z'` in ASCII).
    store
        .enqueue_sync_run("pipe-frac", "user-1", T0)
        .await
        .unwrap();
    let run_frac = store
        .claim_next_queued_run("worker-frac", "2026-12-21T00:01:00.500Z")
        .await
        .unwrap()
        .unwrap();

    // Legacy/manual running row with NULL heartbeat_at MUST be reaped.
    store
        .enqueue_sync_run("pipe-null", "user-1", T0)
        .await
        .unwrap();
    let run_null = store
        .claim_next_queued_run("worker-null", T1)
        .await
        .unwrap()
        .unwrap();
    sqlx::query("UPDATE sync_runs SET heartbeat_at = NULL WHERE id = ?")
        .bind(&run_null.id)
        .execute(store.pool())
        .await
        .unwrap();

    let reaped = store
        .reap_stale_runs("2026-12-21T00:01:00Z", T2)
        .await
        .unwrap();
    assert_eq!(reaped, vec![run_null.id.clone()]);

    let frac_after = store.get_sync_run(&run_frac.id).await.unwrap().unwrap();
    assert_eq!(frac_after.status, SyncRunStatus::Running);
    assert_eq!(frac_after.error_summary, None);

    let null_after = store.get_sync_run(&run_null.id).await.unwrap().unwrap();
    assert_eq!(null_after.status, SyncRunStatus::Failed);
    assert_eq!(null_after.error_summary.as_deref(), Some("WORKER_LOST"));
    assert_eq!(null_after.finished_at.as_deref(), Some(T2));

    // Equal instant (`.000Z` vs `Z`) is not stale; 1ms earlier (`.999Z`) is stale.
    assert!(store
        .heartbeat_sync_run(&run_frac.id, "worker-frac", "2026-12-21T00:01:00.000Z")
        .await
        .unwrap());
    assert!(store
        .reap_stale_runs("2026-12-21T00:01:00Z", T2)
        .await
        .unwrap()
        .is_empty());

    assert!(store
        .heartbeat_sync_run(&run_frac.id, "worker-frac", "2026-12-21T00:00:59.999Z")
        .await
        .unwrap());
    let reaped_ms = store
        .reap_stale_runs("2026-12-21T00:01:00Z", T3)
        .await
        .unwrap();
    assert_eq!(reaped_ms, vec![run_frac.id.clone()]);

    store.close().await;
}

#[tokio::test]
async fn complete_sync_run_cursor_and_snapshot_semantics() {
    let dir = TempDir::new().unwrap();
    let store = setup_store(&dir).await;

    let pipeline = sample_pipeline("pipe-1", "orders-sync", "conn-pg", "conn-ch");
    store.create_sync_pipeline(&pipeline).await.unwrap();

    // Run 1: success with cursor_after and snapshot updates both pipeline fields.
    let run1 = store
        .enqueue_sync_run("pipe-1", "user-1", T0)
        .await
        .unwrap();
    let claimed1 = store
        .claim_next_queued_run("worker-1", T0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed1.id, run1.id);

    // Non-terminal completion status is rejected.
    let invalid_status = store
        .complete_sync_run(&SyncRunCompletion {
            run_id: run1.id.clone(),
            status: SyncRunStatus::Running,
            rows_read: 0,
            rows_written: 0,
            bytes_written: 0,
            rows_skipped_null_cursor: 0,
            cursor_after: None,
            error_summary: None,
            error_class: None,
            target_schema_snapshot_json: None,
            finished_at: T1.to_string(),
        })
        .await
        .expect_err("non-terminal status must be rejected");
    assert_eq!(invalid_status.status, 400);
    assert_eq!(invalid_status.code, ErrorCode::ValidationError);

    store
        .complete_sync_run(&SyncRunCompletion {
            run_id: run1.id.clone(),
            status: SyncRunStatus::Success,
            rows_read: 100,
            rows_written: 98,
            bytes_written: 4096,
            rows_skipped_null_cursor: 2,
            cursor_after: Some(T1.to_string()),
            error_summary: None,
            error_class: None,
            target_schema_snapshot_json: Some("{\"v\":1}".to_string()),
            finished_at: T1.to_string(),
        })
        .await
        .unwrap();

    let p = store.get_sync_pipeline("pipe-1").await.unwrap().unwrap();
    assert_eq!(p.last_cursor_value.as_deref(), Some(T1));
    assert_eq!(p.target_schema_snapshot_json.as_deref(), Some("{\"v\":1}"));

    let r1 = store.get_sync_run(&run1.id).await.unwrap().unwrap();
    assert_eq!(r1.status, SyncRunStatus::Success);
    assert_eq!(r1.rows_read, 100);
    assert_eq!(r1.rows_written, 98);
    assert_eq!(r1.bytes_written, 4096);
    assert_eq!(r1.rows_skipped_null_cursor, 2);
    assert_eq!(r1.cursor_after.as_deref(), Some(T1));
    assert_eq!(r1.finished_at.as_deref(), Some(T1));

    // Run 2 (EC-6): success with cursor_after = None and snapshot = None preserves both.
    let run2 = store
        .enqueue_sync_run("pipe-1", "user-1", T2)
        .await
        .unwrap();
    store.claim_next_queued_run("worker-1", T2).await.unwrap();
    store
        .complete_sync_run(&SyncRunCompletion {
            run_id: run2.id.clone(),
            status: SyncRunStatus::Success,
            rows_read: 0,
            rows_written: 0,
            bytes_written: 0,
            rows_skipped_null_cursor: 0,
            cursor_after: None,
            error_summary: None,
            error_class: None,
            target_schema_snapshot_json: None,
            finished_at: T2.to_string(),
        })
        .await
        .unwrap();
    let p = store.get_sync_pipeline("pipe-1").await.unwrap().unwrap();
    assert_eq!(p.last_cursor_value.as_deref(), Some(T1));
    assert_eq!(p.target_schema_snapshot_json.as_deref(), Some("{\"v\":1}"));

    // Run 3 (AC-9): paused_schema_drift preserves cursor and snapshot even if passed.
    let run3 = store
        .enqueue_sync_run("pipe-1", "user-1", T3)
        .await
        .unwrap();
    store.claim_next_queued_run("worker-1", T3).await.unwrap();
    store
        .complete_sync_run(&SyncRunCompletion {
            run_id: run3.id.clone(),
            status: SyncRunStatus::PausedSchemaDrift,
            rows_read: 0,
            rows_written: 0,
            bytes_written: 0,
            rows_skipped_null_cursor: 0,
            cursor_after: Some(T3.to_string()),
            error_summary: Some("{\"added\":[\"note\"]}".to_string()),
            error_class: None,
            target_schema_snapshot_json: Some("{\"v\":2}".to_string()),
            finished_at: T3.to_string(),
        })
        .await
        .unwrap();
    let p = store.get_sync_pipeline("pipe-1").await.unwrap().unwrap();
    assert_eq!(p.last_cursor_value.as_deref(), Some(T1));
    assert_eq!(p.target_schema_snapshot_json.as_deref(), Some("{\"v\":1}"));

    // Run 4: failed preserves cursor and snapshot even if passed.
    let run4 = store
        .enqueue_sync_run("pipe-1", "user-1", T4)
        .await
        .unwrap();
    store.claim_next_queued_run("worker-1", T4).await.unwrap();
    store
        .complete_sync_run(&SyncRunCompletion {
            run_id: run4.id.clone(),
            status: SyncRunStatus::Failed,
            rows_read: 5,
            rows_written: 0,
            bytes_written: 0,
            rows_skipped_null_cursor: 0,
            cursor_after: Some(T4.to_string()),
            error_summary: Some("upstream clickhouse timeout".to_string()),
            error_class: None,
            target_schema_snapshot_json: Some("{\"v\":3}".to_string()),
            finished_at: T4.to_string(),
        })
        .await
        .unwrap();
    let p = store.get_sync_pipeline("pipe-1").await.unwrap().unwrap();
    assert_eq!(p.last_cursor_value.as_deref(), Some(T1));
    assert_eq!(p.target_schema_snapshot_json.as_deref(), Some("{\"v\":1}"));

    store.close().await;
}

#[tokio::test]
async fn update_and_delete_reject_active_runs_atomically() {
    let dir = TempDir::new().unwrap();
    let store = setup_store(&dir).await;

    let mut pipeline = sample_pipeline("pipe-guard", "guarded-sync", "conn-pg", "conn-ch");
    store.create_sync_pipeline(&pipeline).await.unwrap();

    // Queued run blocks both update and delete with 409 SYNC_ALREADY_RUNNING.
    let run = store
        .enqueue_sync_run("pipe-guard", "user-1", T1)
        .await
        .unwrap();
    pipeline.name = "renamed-while-queued".to_string();
    let upd_err = store
        .update_sync_pipeline(&pipeline, "user-1")
        .await
        .expect_err("queued run must block update");
    assert_eq!(upd_err.status, 409);
    assert_eq!(upd_err.code, ErrorCode::SyncAlreadyRunning);
    let del_err = store
        .delete_sync_pipeline("pipe-guard", "user-1")
        .await
        .expect_err("queued run must block delete");
    assert_eq!(del_err.status, 409);
    assert_eq!(del_err.code, ErrorCode::SyncAlreadyRunning);
    assert_eq!(
        store
            .get_sync_pipeline("pipe-guard")
            .await
            .unwrap()
            .unwrap()
            .name,
        "guarded-sync"
    );

    // Running run also blocks both update and delete.
    store.claim_next_queued_run("worker-1", T2).await.unwrap();
    let upd_err = store
        .update_sync_pipeline(&pipeline, "user-1")
        .await
        .expect_err("running run must block update");
    assert_eq!(upd_err.code, ErrorCode::SyncAlreadyRunning);
    let del_err = store
        .delete_sync_pipeline("pipe-guard", "user-1")
        .await
        .expect_err("running run must block delete");
    assert_eq!(del_err.code, ErrorCode::SyncAlreadyRunning);

    // Once terminal, update and delete succeed.
    store
        .complete_sync_run(&SyncRunCompletion {
            run_id: run.id,
            status: SyncRunStatus::Failed,
            rows_read: 0,
            rows_written: 0,
            bytes_written: 0,
            rows_skipped_null_cursor: 0,
            cursor_after: None,
            error_summary: Some("boom".to_string()),
            error_class: None,
            target_schema_snapshot_json: None,
            finished_at: T3.to_string(),
        })
        .await
        .unwrap();
    assert!(store
        .update_sync_pipeline(&pipeline, "user-1")
        .await
        .unwrap());
    assert_eq!(
        store
            .get_sync_pipeline("pipe-guard")
            .await
            .unwrap()
            .unwrap()
            .name,
        "renamed-while-queued"
    );
    assert!(store
        .delete_sync_pipeline("pipe-guard", "user-1")
        .await
        .unwrap());

    store.close().await;
}
