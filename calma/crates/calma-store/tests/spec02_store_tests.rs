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
    assert!(store.update_dbt_project(&updated).await.unwrap());

    let fetched = store.get_dbt_project("proj-1").await.unwrap().unwrap();
    assert_eq!(fetched.target_schema, "marts");
    assert_eq!(fetched.threads, 2);

    assert_eq!(store.list_dbt_projects().await.unwrap().len(), 1);
    assert!(store.delete_dbt_project("proj-1").await.unwrap());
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
        .record_artifact_import_snapshot("proj-1", "manifest-sha-2", T2, &user_id, &[], &[], &[])
        .await
        .unwrap_err();
    assert_eq!(import_err.status, 409);
    assert_eq!(import_err.code, ErrorCode::DbtAlreadyRunning);

    let del_err = store.delete_dbt_project("proj-1").await.unwrap_err();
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
