//! Calma Spec 02 — Milestone M1 `DbtRepo` & `ContractRepo` store integration tests.
//!
//! Covers `0004_spec02_dbt_lineage.sql`, `dbt_projects` CRUD & connector ref
//! guard (`FR-1`), atomic artifact import snapshot replacement & `lastResult`
//! projection (`FR-7`, `FR-8`), `idx_dbt_runs_one_active` (`409 DBT_ALREADY_RUNNING`),
//! `contract_check_runs` persistence (`FR-13`), and online SQLite backup (`NFR-6`).

use calma_core::ErrorCode;
use calma_store::{
    ConnectorRecord, ConnectorRepo, ContractCheckRunRecord, ContractRepo, ContractTargetType,
    ContractViolationRecord, DbtCommand, DbtNodeColumnRecord, DbtNodeRecord, DbtProjectRecord,
    DbtRepo, DbtResourceType, DbtRunNodeResultRecord, DbtRunStatus, DbtSourceMode, SqliteStore,
    User, UserRepo, UserRole,
};
use tempfile::TempDir;

const T0: &str = "2026-12-22T00:00:00.000Z";
const T1: &str = "2026-12-22T00:00:01.000Z";
const T2: &str = "2026-12-22T00:00:02.000Z";

async fn setup_store() -> (TempDir, SqliteStore, String, String) {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("calma.db");
    let store = SqliteStore::connect(&db_path).await.unwrap();

    let user_id = "user-editor-1".to_string();
    store
        .create_user(&User {
            id: user_id.clone(),
            email: "editor@calma.test".to_string(),
            name: "Editor".to_string(),
            password_hash: "argon2id-stub-hash".to_string(),
            role: UserRole::Editor,
            disabled: false,
            created_at: T0.to_string(),
            updated_at: T0.to_string(),
        })
        .await
        .unwrap();

    let conn_id = "conn-ch-1".to_string();
    store
        .create_connector(&ConnectorRecord {
            id: conn_id.clone(),
            name: "ch-analytics".to_string(),
            connector_type: "clickhouse".to_string(),
            host: Some("127.0.0.1".to_string()),
            port: Some(8123),
            database_name: Some("analytics".to_string()),
            schema_name: None,
            username: Some("default".to_string()),
            password_ciphertext: None,
            password_nonce: None,
            key_id: None,
            tls: false,
            status: "connected".to_string(),
            last_error: None,
            last_tested_at: Some(T0.to_string()),
            created_by: user_id.clone(),
            created_at: T0.to_string(),
            updated_at: T0.to_string(),
        })
        .await
        .unwrap();

    (dir, store, user_id, conn_id)
}

fn sample_project(id: &str, name: &str, conn_id: &str, user_id: &str) -> DbtProjectRecord {
    DbtProjectRecord {
        id: id.to_string(),
        name: name.to_string(),
        source_mode: DbtSourceMode::ManagedBundle,
        local_path: None,
        bundle_hash: Some("abc123".to_string()),
        dbt_project_name: Some("jaffle_shop".to_string()),
        target_connector_id: conn_id.to_string(),
        target_schema: "analytics".to_string(),
        threads: 4,
        timeout_secs: 600,
        allow_network_packages: false,
        last_manifest_hash: None,
        last_manifest_at: None,
        description: String::new(),
        owner_id: user_id.to_string(),
        created_by: user_id.to_string(),
        created_at: T0.to_string(),
        updated_at: T0.to_string(),
    }
}

#[tokio::test]
async fn dbt_project_crud_duplicate_name_and_connector_reference_guard() {
    let (_dir, store, user_id, conn_id) = setup_store().await;
    let project = sample_project("proj-1", "Jaffle Shop", &conn_id, &user_id);

    store.create_dbt_project(&project).await.unwrap();

    let dup = sample_project("proj-2", "Jaffle Shop", &conn_id, &user_id);
    let err = store.create_dbt_project(&dup).await.unwrap_err();
    assert_eq!(err.status, 409);
    assert_eq!(err.code, ErrorCode::Conflict);

    let refs = store
        .list_dbt_projects_for_connector(&conn_id)
        .await
        .unwrap();
    assert_eq!(refs, vec!["proj-1".to_string()]);

    let mut updated = store.get_dbt_project("proj-1").await.unwrap().unwrap();
    updated.target_schema = "marts".to_string();
    updated.threads = 2;
    updated.updated_at = T1.to_string();
    assert!(store.update_dbt_project(&updated, &user_id).await.unwrap());

    let fetched = store.get_dbt_project("proj-1").await.unwrap().unwrap();
    assert_eq!(fetched.target_schema, "marts");
    assert_eq!(fetched.threads, 2);

    assert_eq!(store.list_dbt_projects().await.unwrap().len(), 1);
    let summaries = store.list_dbt_project_summaries().await.unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].target_connector_type, "clickhouse");
    assert!(store.delete_dbt_project("proj-1", &user_id).await.unwrap());
    assert!(store.get_dbt_project("proj-1").await.unwrap().is_none());
    assert!(store
        .list_dbt_projects_for_connector(&conn_id)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn artifact_import_replaces_catalog_records_run_and_enforces_active_lock() {
    let (_dir, store, user_id, conn_id) = setup_store().await;
    let project = sample_project("proj-1", "Shop", &conn_id, &user_id);
    store.create_dbt_project(&project).await.unwrap();

    let nodes = vec![DbtNodeRecord {
        project_id: "proj-1".to_string(),
        unique_id: "model.shop.stg_orders".to_string(),
        resource_type: DbtResourceType::Model,
        package_name: "shop".to_string(),
        name: "stg_orders".to_string(),
        database_name: Some("analytics".to_string()),
        schema_name: "analytics".to_string(),
        relation_name: "stg_orders".to_string(),
        materialization: Some("view".to_string()),
        description: Some("Staged orders".to_string()),
        tags: vec!["core".to_string()],
        contract_enforced: true,
        raw_sql: Some("select * from {{ source('raw', 'orders') }}".to_string()),
        compiled_sql: Some("select id, amount from raw.orders".to_string()),
        depends_on: vec!["source.shop.raw.orders".to_string()],
        updated_at: T1.to_string(),
    }];
    let columns = vec![DbtNodeColumnRecord {
        project_id: "proj-1".to_string(),
        unique_id: "model.shop.stg_orders".to_string(),
        column_name: "id".to_string(),
        ordinal: 0,
        data_type: Some("int64".to_string()),
        description: Some("PK".to_string()),
        not_null: true,
        is_unique: true,
        accepted_values: None,
    }];
    let run_results = vec![DbtRunNodeResultRecord {
        run_id: String::new(),
        unique_id: "model.shop.stg_orders".to_string(),
        resource_type: "model".to_string(),
        status: "success".to_string(),
        execution_time_ms: 42,
        rows_affected: Some(150),
        failures: None,
        message: Some("OK".to_string()),
    }];

    let run = store
        .record_artifact_import_snapshot(
            "proj-1",
            "manifest-sha-1",
            "v12",
            T1,
            &user_id,
            &nodes,
            &columns,
            &run_results,
        )
        .await
        .unwrap();
    assert_eq!(run.run_seq, 1);
    assert_eq!(run.command, DbtCommand::ArtifactImport);
    assert_eq!(run.status, DbtRunStatus::Success);
    assert_eq!(run.models_succeeded, 1);

    let listed = store.list_dbt_nodes("proj-1").await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].1.len(), 1);
    assert_eq!(listed[0].2.as_ref().unwrap().execution_time_ms, 42);

    let (got_run, got_results) = store.get_dbt_run(&run.id).await.unwrap().unwrap();
    assert_eq!(got_run.id, run.id);
    assert_eq!(got_results.len(), 1);

    let updated_proj = store.get_dbt_project("proj-1").await.unwrap().unwrap();
    assert_eq!(
        updated_proj.last_manifest_hash.as_deref(),
        Some("manifest-sha-1")
    );
    assert_eq!(updated_proj.last_manifest_at.as_deref(), Some(T1));

    // Insert an active `running` run directly to verify `idx_dbt_runs_one_active`
    // and active-run guards on update/delete/import.
    sqlx::query(
        "INSERT INTO dbt_runs (id, project_id, run_seq, command, status, triggered_by, created_at) \
         VALUES ('run-active', 'proj-1', 2, 'run', 'running', ?1, ?2)",
    )
    .bind(&user_id)
    .bind(T2)
    .execute(store.pool())
    .await
    .unwrap();

    let import_err = store
        .record_artifact_import_snapshot(
            "proj-1",
            "manifest-sha-2",
            "v12",
            T2,
            &user_id,
            &[],
            &[],
            &[],
        )
        .await
        .unwrap_err();
    assert_eq!(import_err.status, 409);
    assert_eq!(import_err.code, ErrorCode::DbtAlreadyRunning);

    let del_err = store
        .delete_dbt_project("proj-1", &user_id)
        .await
        .unwrap_err();
    assert_eq!(del_err.status, 409);
    assert_eq!(del_err.code, ErrorCode::DbtAlreadyRunning);
}

#[tokio::test]
async fn contract_check_runs_persist_and_survive_online_backup() {
    let (dir, store, user_id, _conn_id) = setup_store().await;

    let run1 = ContractCheckRunRecord {
        id: "chk-1".to_string(),
        target_type: ContractTargetType::Dataset,
        target_id: "ds-1".to_string(),
        commit_id: None,
        dbt_run_id: None,
        passed: false,
        row_count_checked: 15_000,
        violations: vec![ContractViolationRecord {
            column: Some("order_id".to_string()),
            rule: "uniqueness_violation".to_string(),
            expected: "unique".to_string(),
            actual: "1 duplicate".to_string(),
            violation_count: 1,
        }],
        elapsed_ms: 88,
        checked_by: user_id.clone(),
        checked_at: T1.to_string(),
    };
    let run2 = ContractCheckRunRecord {
        id: "chk-2".to_string(),
        target_type: ContractTargetType::Dataset,
        target_id: "ds-1".to_string(),
        commit_id: None,
        dbt_run_id: None,
        passed: true,
        row_count_checked: 15_000,
        violations: vec![],
        elapsed_ms: 61,
        checked_by: user_id,
        checked_at: T2.to_string(),
    };

    store.insert_contract_check_run(&run1).await.unwrap();
    store.insert_contract_check_run(&run2).await.unwrap();

    let runs = store
        .list_contract_check_runs(ContractTargetType::Dataset, "ds-1", 10)
        .await
        .unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].id, "chk-2");
    assert!(runs[0].passed);
    assert_eq!(runs[1].id, "chk-1");
    assert_eq!(runs[1].violations.len(), 1);

    let backup_path = dir.path().join("backup.db");
    store.backup_to(&backup_path).await.unwrap();
    let restored = SqliteStore::connect(&backup_path).await.unwrap();
    let integrity: String = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_one(restored.pool())
        .await
        .unwrap();
    assert_eq!(integrity, "ok");
    assert_eq!(
        restored
            .list_contract_check_runs(ContractTargetType::Dataset, "ds-1", 10)
            .await
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn dbt_run_queue_claim_heartbeat_cancel_reap_and_completion_lifecycle() {
    use calma_store::{DbtCommand, DbtManifestSnapshot, DbtRunCompletion, DbtRunStatus, NewDbtRun};

    let (_dir, store, user_id, conn_id) = setup_store().await;
    store
        .create_dbt_project(&sample_project("proj-q", "Queue Shop", &conn_id, &user_id))
        .await
        .unwrap();

    // 1. Enqueue run 1 -> run_seq = 1, Queued; duplicate active enqueue -> 409 DBT_ALREADY_RUNNING
    let r1 = store
        .enqueue_dbt_run(&NewDbtRun {
            id: "run-1".into(),
            project_id: "proj-q".into(),
            command: DbtCommand::Build,
            select_expr: Some("stg_orders".into()),
            exclude_expr: None,
            full_refresh: true,
            timeout_secs: 300,
            triggered_by: user_id.clone(),
            created_at: T1.into(),
        })
        .await
        .unwrap();
    assert_eq!(r1.run_seq, 1);
    assert_eq!(r1.status, DbtRunStatus::Queued);

    let dup_err = store
        .enqueue_dbt_run(&NewDbtRun {
            id: "run-dup".into(),
            project_id: "proj-q".into(),
            command: DbtCommand::Test,
            select_expr: None,
            exclude_expr: None,
            full_refresh: false,
            timeout_secs: 60,
            triggered_by: user_id.clone(),
            created_at: T1.into(),
        })
        .await
        .unwrap_err();
    assert_eq!(dup_err.status, 409);
    assert_eq!(dup_err.code, ErrorCode::DbtAlreadyRunning);

    // 2. Cancel queued run immediately -> Cancelled; claim returns None; second cancel -> 409
    let cancelled = store.request_cancel_dbt_run("run-1", T2).await.unwrap();
    assert_eq!(cancelled.status, DbtRunStatus::Cancelled);
    assert!(cancelled.finished_at.is_some());
    assert!(store.claim_next_dbt_run("w1", T2).await.unwrap().is_none());

    let cancel_again = store.request_cancel_dbt_run("run-1", T2).await.unwrap_err();
    assert_eq!(cancel_again.status, 409);
    assert_eq!(cancel_again.code, ErrorCode::Conflict);

    // 3. Enqueue run 2 -> claim -> heartbeat -> cancel_requested -> reap WORKER_LOST
    let r2 = store
        .enqueue_dbt_run(&NewDbtRun {
            id: "run-2".into(),
            project_id: "proj-q".into(),
            command: DbtCommand::Run,
            select_expr: None,
            exclude_expr: None,
            full_refresh: false,
            timeout_secs: 120,
            triggered_by: user_id.clone(),
            created_at: T1.into(),
        })
        .await
        .unwrap();
    assert_eq!(r2.run_seq, 2);

    let claimed = store.claim_next_dbt_run("w1", T1).await.unwrap().unwrap();
    assert_eq!(claimed.id, "run-2");
    assert_eq!(claimed.status, DbtRunStatus::Running);
    assert_eq!(claimed.worker_id.as_deref(), Some("w1"));
    assert_eq!(claimed.heartbeat_at.as_deref(), Some(T1));

    assert!(store.heartbeat_dbt_run("run-2", "w1", T1).await.unwrap());
    assert!(!store.heartbeat_dbt_run("run-2", "w2", T1).await.unwrap());

    let cancel_running = store.request_cancel_dbt_run("run-2", T2).await.unwrap();
    assert_eq!(cancel_running.status, DbtRunStatus::Running);
    assert!(cancel_running.cancel_requested);
    assert!(store.is_dbt_run_cancel_requested("run-2").await.unwrap());

    let reaped = store.reap_stale_dbt_runs(T2, T2).await.unwrap();
    assert_eq!(reaped, vec!["run-2".to_string()]);
    let (reaped_row, _) = store.get_dbt_run("run-2").await.unwrap().unwrap();
    assert_eq!(reaped_row.status, DbtRunStatus::Failed);
    assert_eq!(reaped_row.error_summary.as_deref(), Some("WORKER_LOST"));

    // 4. Enqueue run 3 -> claim -> complete_dbt_run with manifest snapshot & node results
    let r3 = store
        .enqueue_dbt_run(&NewDbtRun {
            id: "run-3".into(),
            project_id: "proj-q".into(),
            command: DbtCommand::Build,
            select_expr: None,
            exclude_expr: None,
            full_refresh: false,
            timeout_secs: 120,
            triggered_by: user_id,
            created_at: T2.into(),
        })
        .await
        .unwrap();
    assert_eq!(r3.run_seq, 3);
    store.claim_next_dbt_run("w1", T2).await.unwrap().unwrap();

    let node = DbtNodeRecord {
        project_id: "proj-q".into(),
        unique_id: "model.shop.fct_orders".into(),
        resource_type: DbtResourceType::Model,
        package_name: "shop".into(),
        name: "fct_orders".into(),
        database_name: Some("analytics".into()),
        schema_name: "marts".into(),
        relation_name: "fct_orders".into(),
        materialization: Some("table".into()),
        description: None,
        tags: vec!["core".into()],
        contract_enforced: false,
        raw_sql: Some("select 1 as id".into()),
        compiled_sql: Some("select 1 as id".into()),
        depends_on: vec![],
        updated_at: T2.into(),
    };
    let col = DbtNodeColumnRecord {
        project_id: "proj-q".into(),
        unique_id: "model.shop.fct_orders".into(),
        column_name: "id".into(),
        ordinal: 0,
        data_type: Some("bigint".into()),
        description: None,
        not_null: true,
        is_unique: true,
        accepted_values: None,
    };
    store
        .complete_dbt_run(&DbtRunCompletion {
            run_id: "run-3".into(),
            project_id: "proj-q".into(),
            status: DbtRunStatus::Failed,
            log_tail: "dbt build tail".into(),
            error_summary: Some("1 test failed".into()),
            finished_at: T2.into(),
            manifest_snapshot: Some(DbtManifestSnapshot {
                manifest_hash: "sha-m2".into(),
                updated_at: T2.into(),
                nodes: vec![node],
                columns: vec![col],
            }),
            node_results: vec![
                DbtRunNodeResultRecord {
                    run_id: "run-3".into(),
                    unique_id: "model.shop.fct_orders".into(),
                    resource_type: "model".into(),
                    status: "success".into(),
                    execution_time_ms: 42,
                    rows_affected: Some(10),
                    failures: None,
                    message: Some("OK".into()),
                },
                DbtRunNodeResultRecord {
                    run_id: "run-3".into(),
                    unique_id: "test.shop.not_null_fct_orders_id".into(),
                    resource_type: "test".into(),
                    status: "fail".into(),
                    execution_time_ms: 9,
                    rows_affected: None,
                    failures: Some(2),
                    message: Some("Got 2 results".into()),
                },
            ],
        })
        .await
        .unwrap();

    let (done_run, done_results) = store.get_dbt_run("run-3").await.unwrap().unwrap();
    assert_eq!(done_run.status, DbtRunStatus::Failed);
    assert_eq!(done_run.models_succeeded, 1);
    assert_eq!(done_run.tests_failed, 1);
    assert_eq!(done_run.log_tail, "dbt build tail");
    assert_eq!(done_results.len(), 2);
    let proj_after = store.get_dbt_project("proj-q").await.unwrap().unwrap();
    assert_eq!(proj_after.last_manifest_hash.as_deref(), Some("sha-m2"));
    assert_eq!(store.count_dbt_nodes("proj-q").await.unwrap(), 1);
}

#[tokio::test]
async fn complete_dbt_run_fences_terminal_runs_cancel_beats_failed_and_reap_uses_unixepoch() {
    use calma_store::{DbtCommand, DbtManifestSnapshot, DbtRunCompletion, DbtRunStatus, NewDbtRun};

    let (_dir, store, user_id, conn_id) = setup_store().await;
    store
        .create_dbt_project(&sample_project("proj-f", "Fence Shop", &conn_id, &user_id))
        .await
        .unwrap();

    // 1. Important #6: Mixed fractional-second RFC 3339 format ('.500Z' vs 'Z' — '.' < 'Z' in ASCII).
    // A healthy run with heartbeat at 12:00:00.500Z must NOT be reaped against stale_before 12:00:00Z.
    store
        .enqueue_dbt_run(&NewDbtRun {
            id: "run-ts".into(),
            project_id: "proj-f".into(),
            command: DbtCommand::Run,
            select_expr: None,
            exclude_expr: None,
            full_refresh: false,
            timeout_secs: 60,
            triggered_by: user_id.clone(),
            created_at: "2026-12-22T12:00:00Z".into(),
        })
        .await
        .unwrap();
    store
        .claim_next_dbt_run("w1", "2026-12-22T12:00:00.500Z")
        .await
        .unwrap()
        .unwrap();
    let reaped_none = store
        .reap_stale_dbt_runs("2026-12-22T12:00:00Z", "2026-12-22T12:00:31Z")
        .await
        .unwrap();
    assert!(
        reaped_none.is_empty(),
        "healthy run with .500Z heartbeat must not be reaped against Z threshold"
    );

    // 2. Important #7: cancel_requested = 1 + non-zero Failed exit -> Cancelled (not Failed).
    store
        .request_cancel_dbt_run("run-ts", "2026-12-22T12:00:01Z")
        .await
        .unwrap();
    store
        .complete_dbt_run(&DbtRunCompletion {
            run_id: "run-ts".into(),
            project_id: "proj-f".into(),
            status: DbtRunStatus::Failed,
            log_tail: "terminated".into(),
            error_summary: Some("dbt run exited with code 2".into()),
            finished_at: "2026-12-22T12:00:02Z".into(),
            manifest_snapshot: None,
            node_results: vec![],
        })
        .await
        .unwrap();
    let (r_cancelled, _) = store.get_dbt_run("run-ts").await.unwrap().unwrap();
    assert_eq!(r_cancelled.status, DbtRunStatus::Cancelled);

    // 3. Critical #3: Late complete_dbt_run on already-terminal run must fail 409 Conflict
    // and must NOT overwrite status or clobber dbt_nodes / last_manifest_hash.
    let stale_node = DbtNodeRecord {
        project_id: "proj-f".into(),
        unique_id: "model.shop.stale".into(),
        resource_type: DbtResourceType::Model,
        package_name: "shop".into(),
        name: "stale".into(),
        database_name: None,
        schema_name: "public".into(),
        relation_name: "stale".into(),
        materialization: Some("table".into()),
        description: None,
        tags: vec![],
        contract_enforced: false,
        raw_sql: None,
        compiled_sql: None,
        depends_on: vec![],
        updated_at: "2026-12-22T12:00:02Z".into(),
    };
    let err = store
        .complete_dbt_run(&DbtRunCompletion {
            run_id: "run-ts".into(),
            project_id: "proj-f".into(),
            status: DbtRunStatus::Success,
            log_tail: "stale late write".into(),
            error_summary: None,
            finished_at: "2026-12-22T12:01:00Z".into(),
            manifest_snapshot: Some(DbtManifestSnapshot {
                manifest_hash: "stale-hash".into(),
                updated_at: "2026-12-22T12:01:00Z".into(),
                nodes: vec![stale_node],
                columns: vec![],
            }),
            node_results: vec![],
        })
        .await
        .unwrap_err();
    assert_eq!(err.status, 409);
    assert_eq!(err.code, ErrorCode::Conflict);
    let proj_after = store.get_dbt_project("proj-f").await.unwrap().unwrap();
    assert!(proj_after.last_manifest_hash.is_none());
    assert_eq!(store.count_dbt_nodes("proj-f").await.unwrap(), 0);
}

#[tokio::test]
async fn run_counters_treat_unit_tests_as_tests_and_ignore_operations() {
    let (_dir, store, user_id, conn_id) = setup_store().await;
    let project = sample_project("proj-u", "Units", &conn_id, &user_id);
    store.create_dbt_project(&project).await.unwrap();
    let result = |kind: &str, status: &str| DbtRunNodeResultRecord {
        run_id: String::new(),
        unique_id: format!("{kind}.shop.x"),
        resource_type: kind.to_string(),
        status: status.to_string(),
        execution_time_ms: 1,
        rows_affected: None,
        failures: None,
        message: None,
    };
    let run = store
        .record_artifact_import_snapshot(
            "proj-u",
            "sha",
            "v12",
            T1,
            &user_id,
            &[],
            &[],
            &[
                result("model", "success"),
                result("unit_test", "pass"),
                result("operation", "success"),
            ],
        )
        .await
        .unwrap();
    assert_eq!((run.models_succeeded, run.tests_passed), (1, 1));
}
