//! Calma Spec 01B — upgrade safety and run definitions.

use std::path::Path;

use calma_store::{
    ActivityRepo, ConnectorRepo, DbtCommand, DbtRepo, DiscoveredTable, NewDbtRun, RunFilter,
    ScheduleRepo, SqliteStore, SyncRepo,
};
use serde_json::{json, Value};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::SqlitePool;
use tempfile::TempDir;

const T0: &str = "2026-12-20T00:00:00.000Z";
const MIGRATION: &str = include_str!("../migrations/0005_spec01b_process_tracking.sql");

/// Creates a database as a release before migration `next` left it: one pipeline
/// and one `dbt` project with runs, and audit events.
async fn previous_release(db: &Path, next: &str) {
    let old = TempDir::new().unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    for entry in std::fs::read_dir(source).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_string();
        if name.as_str() < next {
            std::fs::copy(&path, old.path().join(name)).unwrap();
        }
    }
    let pool = SqlitePoolOptions::new()
        .connect_with(
            SqliteConnectOptions::new()
                .filename(db)
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
    sqlx::migrate::Migrator::new(old.path())
        .await
        .unwrap()
        .run(&pool)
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
              created_at, updated_at)
             VALUES ('p1', 'orders', 'pg', 'public', 'orders', 'ch', 'analytics', 'orders',
                     '[\"id\"]', 'full_snapshot', 'pause_and_warn', 'bob', 'T', 'T');
         INSERT INTO dbt_projects
             (id, name, source_mode, target_connector_id, target_schema, created_by, created_at,
              updated_at)
             VALUES ('d1', 'shop', 'managed_bundle', 'ch', 'analytics', 'ann', 'T', 'T');
         INSERT INTO sync_runs (id, pipeline_id, run_seq, status, triggered_by, created_at) VALUES
             ('r1', 'p1', 1, 'success', 'bob', 'T'), ('r2', 'p1', 2, 'failed', 'bob', 'T');
         INSERT INTO dbt_runs (id, project_id, run_seq, command, status, triggered_by, created_at)
             VALUES ('r3', 'd1', 1, 'run', 'success', 'ann', 'T');
         INSERT INTO audit_events VALUES
             ('e1', 'bob', 'sync_pipeline.create', 'sync_pipeline', 'p1',
              '{\"mode\":\"full_snapshot\"}', 'T');",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
}

async fn count(pool: &SqlitePool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

async fn upgraded() -> (TempDir, SqliteStore) {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("calma.db");
    previous_release(&db, "0005").await;
    let store = SqliteStore::connect(&db).await.expect("upgrade must work");
    (dir, store)
}

#[tokio::test]
async fn ac_08_upgrade_keeps_everything() {
    let (_dir, store) = upgraded().await;
    let pool = store.pool();
    assert_eq!(count(pool, "SELECT COUNT(*) FROM sync_runs").await, 2);
    assert_eq!(count(pool, "SELECT COUNT(*) FROM dbt_runs").await, 1);
    assert_eq!(count(pool, "SELECT COUNT(*) FROM audit_events").await, 1);
    assert_eq!(
        count(
            pool,
            "SELECT COUNT(*) FROM sync_runs WHERE definition_json IS NOT NULL"
        )
        .await,
        0
    );

    let pipeline = store.get_sync_pipeline("p1").await.unwrap().unwrap();
    assert_eq!(pipeline.owner_id, "bob");
    assert_eq!(pipeline.description, "");
    let project = store.get_dbt_project("d1").await.unwrap().unwrap();
    assert_eq!(project.owner_id, "ann");

    let statements: String = MIGRATION
        .lines()
        .filter(|line| !line.starts_with("--"))
        .collect();
    for forbidden in ["DROP", "RENAME", "CREATE TABLE"] {
        assert!(
            !statements.to_uppercase().contains(forbidden),
            "{forbidden}"
        );
    }
}

/// Spec 03 AC-9 / NFR-6: the same for the release with Spec 01B.
#[tokio::test]
async fn spec_03_upgrade_keeps_every_run() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("calma.db");
    previous_release(&db, "0006").await;
    let store = SqliteStore::connect(&db).await.expect("upgrade must work");
    let runs = store
        .list_runs(&RunFilter {
            limit: 10,
            ..RunFilter::default()
        })
        .await
        .unwrap();
    assert_eq!(runs.len(), 3);
    assert!(runs.iter().all(|run| run.schedule.is_none()));
    assert!(store.list_schedules().await.unwrap().is_empty());
    let run = store.enqueue_sync_run("p1", "ann", T0).await.unwrap();
    assert_eq!(run.run_seq, 3);

    let statements: String = include_str!("../migrations/0006_spec03_schedules.sql")
        .lines()
        .filter(|line| !line.starts_with("--"))
        .collect();
    for forbidden in ["DROP", "RENAME", "UPDATE ", "DELETE FROM"] {
        assert!(
            !statements.to_uppercase().contains(forbidden),
            "{forbidden}"
        );
    }
}

/// FR-6: the history is append-only.
#[test]
fn no_code_changes_or_deletes_audit_events() {
    for source in [
        include_str!("../src/sqlite.rs"),
        include_str!("../src/history.rs"),
        include_str!("../src/activity.rs"),
        include_str!("../src/schedule.rs"),
    ] {
        assert!(!source.contains("UPDATE audit_events"));
        assert!(!source.contains("DELETE FROM audit_events"));
    }
}

/// FR-9: a run keeps the definition it was queued with.
#[tokio::test]
async fn runs_store_the_definition_they_were_queued_with() {
    let (_dir, store) = upgraded().await;
    let pool = store.pool();
    let definition = |sql: &'static str, id: String| async move {
        let raw: String = sqlx::query_scalar(sql)
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap();
        serde_json::from_str::<Value>(&raw).unwrap()
    };

    let run = store.enqueue_sync_run("p1", "bob", T0).await.unwrap();
    sqlx::query("UPDATE sync_runs SET status = 'success'")
        .execute(pool)
        .await
        .unwrap();
    let mut pipeline = store.get_sync_pipeline("p1").await.unwrap().unwrap();
    pipeline.batch_size = 77;
    assert!(store.update_sync_pipeline(&pipeline, "ann").await.unwrap());
    let mut connector = store.get_connector("pg").await.unwrap().unwrap();
    connector.name = "renamed".to_string();
    store.update_connector(&connector, "ann").await.unwrap();

    let sync = definition(
        "SELECT definition_json FROM sync_runs WHERE id = ?",
        run.id.clone(),
    )
    .await;
    assert_eq!(
        sync["source"],
        json!({ "connectorId": "pg", "connectorName": "shop db", "connectorType": "postgres" })
    );
    assert_eq!(sync["target"]["connectorName"], "warehouse");
    assert_eq!(sync["settings"]["batchSize"], 10_000);
    assert_eq!(sync["settings"]["name"], "orders");

    let dbt = store
        .enqueue_dbt_run(&NewDbtRun {
            id: "r9".to_string(),
            project_id: "d1".to_string(),
            command: DbtCommand::Run,
            select_expr: None,
            exclude_expr: None,
            full_refresh: false,
            timeout_secs: 60,
            triggered_by: "ann".to_string(),
            created_at: T0.to_string(),
        })
        .await
        .unwrap();
    let dbt = definition("SELECT definition_json FROM dbt_runs WHERE id = ?", dbt.id).await;
    assert_eq!(dbt["source"], Value::Null);
    assert_eq!(dbt["target"]["connectorType"], "clickhouse");
    assert!(dbt["settings"]
        .as_object()
        .unwrap()
        .contains_key("bundleHash"));

    // FR-10: columns are added one by one and keep their order.
    store
        .record_added_column(&run.id, "note", "Nullable(String)")
        .await
        .unwrap();
    store
        .record_added_column(&run.id, "it's", "Nullable(Int64)")
        .await
        .unwrap();
    let added = definition(
        "SELECT added_columns_json FROM sync_runs WHERE id = ?",
        run.id,
    )
    .await;
    assert_eq!(
        added,
        json!([
            { "name": "note", "type": "Nullable(String)" },
            { "name": "it's", "type": "Nullable(Int64)" },
        ])
    );
}

/// EC-1 and FR-8: a deleted connector keeps its row, so the store itself must
/// refuse new references and new discovered tables.
#[tokio::test]
async fn a_deleted_connector_accepts_nothing_new() {
    let (_dir, store) = upgraded().await;
    let pipeline = store.get_sync_pipeline("p1").await.unwrap().unwrap();
    let project = store.get_dbt_project("d1").await.unwrap().unwrap();
    assert_eq!(
        store
            .delete_connector("ch", "ann")
            .await
            .unwrap_err()
            .status,
        409
    );
    assert!(store.delete_sync_pipeline("p1", "ann").await.unwrap());
    assert!(store.delete_dbt_project("d1", "ann").await.unwrap());
    assert!(store.delete_connector("ch", "ann").await.unwrap());
    assert!(!store.delete_connector("ch", "ann").await.unwrap());

    let mut pipeline = pipeline;
    pipeline.id = "p2".to_string();
    assert_eq!(
        store
            .create_sync_pipeline(&pipeline)
            .await
            .unwrap_err()
            .status,
        409
    );
    let mut project = project;
    project.id = "d2".to_string();
    assert_eq!(
        store.create_dbt_project(&project).await.unwrap_err().status,
        409
    );
    let table = DiscoveredTable {
        id: "t1".to_string(),
        connector_id: "ch".to_string(),
        schema_name: "analytics".to_string(),
        name: "orders".to_string(),
        table_type: "table".to_string(),
        file_path: None,
        is_queryable: true,
        row_count: None,
        columns: Vec::new(),
        updated_at: T0.to_string(),
    };
    assert!(store
        .replace_discovered_tables("ch", std::slice::from_ref(&table))
        .await
        .is_err());
    assert!(store.register_uploaded_table(&table, "ann").await.is_err());
    assert_eq!(
        store
            .enqueue_sync_run("p1", "ann", T0)
            .await
            .unwrap_err()
            .status,
        404
    );
}
