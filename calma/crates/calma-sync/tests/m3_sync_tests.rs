//! Real-container Acceptance Criteria tests for Milestone M3 (`NFR-9`,
//! `AC-8`, `AC-9`, `AC-14`, `EC-6`, `EC-14`, `NFR-3`).
//!
//! Uses the exact pinned server images from `calma/ci/versions.toml`:
//! - `postgres:16-alpine`
//! - `clickhouse/clickhouse-server:24.8`
//!
//! Zero mocks (`NFR-9`). Marked `#[ignore]` so `cargo test --workspace` stays
//! green on developer machines without Docker; executed in CI by the
//! `container-tests` job via:
//! `cargo test -p calma-sync --test m3_sync_tests -- --ignored --nocapture --test-threads=1`

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use calma_connector::decrypt_secret;
use calma_core::{ErrorCode, SecretCipher};
use calma_store::{
    ConnectorRecord, ConnectorRepo, CursorType, DiscoveredTable, SchemaPolicy, SqliteStore,
    SyncMode, SyncPipeline, SyncRepo, SyncRun, SyncRunStatus, User, UserRepo, UserRole,
};
use calma_sync::{
    introspect_pg_table, map_pg_columns, staging_table_name, ClickHouseWriter, DriftReport,
    SyncError, SyncExecutor, SyncWorker, WorkerConfig,
};
use chrono::{SecondsFormat, Utc};
use sqlx::{Connection, PgConnection};
use tempfile::TempDir;
use testcontainers::runners::AsyncRunner;
use testcontainers::{ContainerAsync, ImageExt};
use testcontainers_modules::{clickhouse::ClickHouse, postgres::Postgres};
use tokio::sync::watch;
use uuid::Uuid;

const MASTER_KEY: [u8; 32] = [0x53; 32];
const PG_USER: &str = "calma";
const PG_PASS: &str = "pg-sync-secret-2026";
const PG_DB: &str = "calma_sync_test";
const CH_USER: &str = "calma";
const CH_PASS: &str = "ch-sync-secret-2026";
const CH_DB: &str = "analytics";
const NFR3_RSS_DELTA_LIMIT_MIB: f64 = 512.0;

struct TestEnv {
    _pg_container: ContainerAsync<Postgres>,
    _ch_container: ContainerAsync<ClickHouse>,
    _dir: TempDir,
    pg_dsn: String,
    ch_base_url: String,
    http: reqwest::Client,
    store: Arc<SqliteStore>,
    cipher: Arc<SecretCipher>,
    pg_connector: ConnectorRecord,
    ch_connector: ConnectorRecord,
}

fn now_millis() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn millis_of(dt: chrono::DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn make_connector_record(
    cipher: &SecretCipher,
    connector_type: &str,
    endpoint: (&str, u16),
    database: &str,
    schema: Option<&str>,
    username: &str,
    password: &str,
) -> ConnectorRecord {
    let (host, port) = endpoint;
    let id = Uuid::new_v4().to_string();
    let now = now_millis();
    let enc = cipher.encrypt(&id, password).expect("encrypt password");

    ConnectorRecord {
        id,
        name: format!("m3-{connector_type}-{}", Uuid::new_v4()),
        connector_type: connector_type.to_string(),
        host: Some(host.to_string()),
        port: Some(i64::from(port)),
        database_name: Some(database.to_string()),
        schema_name: schema.map(ToString::to_string),
        username: Some(username.to_string()),
        password_ciphertext: Some(enc.ciphertext),
        password_nonce: Some(enc.nonce.to_vec()),
        key_id: Some(enc.key_id),
        tls: false,
        status: "connected".to_string(),
        last_error: None,
        last_tested_at: Some(now.clone()),
        created_by: "editor-1".to_string(),
        created_at: now.clone(),
        updated_at: now,
    }
}

async fn setup_env() -> TestEnv {
    let pg_container = Postgres::default()
        .with_db_name(PG_DB)
        .with_user(PG_USER)
        .with_password(PG_PASS)
        .with_tag("16-alpine")
        .start()
        .await
        .expect("start postgres:16-alpine container");

    let ch_container = ClickHouse::default()
        .with_tag("24.8")
        .with_env_var("CLICKHOUSE_USER", CH_USER)
        .with_env_var("CLICKHOUSE_PASSWORD", CH_PASS)
        .with_env_var("CLICKHOUSE_DB", CH_DB)
        .with_env_var("CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT", "1")
        .start()
        .await
        .expect("start clickhouse/clickhouse-server:24.8 container");

    let pg_host = pg_container.get_host().await.expect("pg host").to_string();
    let pg_port = pg_container
        .get_host_port_ipv4(5432)
        .await
        .expect("pg port");
    let ch_host = ch_container.get_host().await.expect("ch host").to_string();
    let ch_port = ch_container
        .get_host_port_ipv4(8123)
        .await
        .expect("ch port");

    let pg_dsn = format!("postgres://{PG_USER}:{PG_PASS}@{pg_host}:{pg_port}/{PG_DB}");
    let ch_base_url = format!("http://{ch_host}:{ch_port}/");
    let http = reqwest::Client::new();

    // Ensure the default target database exists with Atomic engine.
    let resp = http
        .post(&ch_base_url)
        .header("X-ClickHouse-User", CH_USER)
        .header("X-ClickHouse-Key", CH_PASS)
        .body(format!(
            "CREATE DATABASE IF NOT EXISTS `{CH_DB}` ENGINE = Atomic"
        ))
        .send()
        .await
        .expect("create clickhouse database");
    assert!(
        resp.status().is_success(),
        "failed creating analytics db: {}",
        resp.text().await.unwrap_or_default()
    );

    let dir = TempDir::new().expect("tempdir");
    let store = Arc::new(
        SqliteStore::connect(&dir.path().join("calma.db"))
            .await
            .expect("sqlite store"),
    );
    let now = now_millis();
    store
        .create_user(&User {
            id: "editor-1".to_string(),
            email: "editor@example.com".to_string(),
            name: "Sync Test Editor".to_string(),
            password_hash: "$argon2id$v=19$m=19456,t=2,p=1$not-used-in-sync-test".to_string(),
            role: UserRole::Editor,
            disabled: false,
            created_at: now.clone(),
            updated_at: now,
        })
        .await
        .expect("seed editor user");

    let cipher = Arc::new(SecretCipher::from_key_bytes(MASTER_KEY));
    let pg_connector = make_connector_record(
        &cipher,
        "postgres",
        (&pg_host, pg_port),
        PG_DB,
        Some("public"),
        PG_USER,
        PG_PASS,
    );
    let ch_connector = make_connector_record(
        &cipher,
        "clickhouse",
        (&ch_host, ch_port),
        CH_DB,
        None,
        CH_USER,
        CH_PASS,
    );
    store
        .create_connector(&pg_connector)
        .await
        .expect("persist pg connector");
    store
        .create_connector(&ch_connector)
        .await
        .expect("persist ch connector");

    TestEnv {
        _pg_container: pg_container,
        _ch_container: ch_container,
        _dir: dir,
        pg_dsn,
        ch_base_url,
        http,
        store,
        cipher,
        pg_connector,
        ch_connector,
    }
}

impl TestEnv {
    async fn pg_connect(&self) -> PgConnection {
        PgConnection::connect(&self.pg_dsn)
            .await
            .expect("connect to postgres container")
    }

    async fn ch_exec(&self, sql: &str) -> String {
        let resp = self
            .http
            .post(&self.ch_base_url)
            .header("X-ClickHouse-User", CH_USER)
            .header("X-ClickHouse-Key", CH_PASS)
            .body(sql.to_string())
            .send()
            .await
            .expect("send clickhouse SQL");
        let status = resp.status();
        let body = resp.text().await.expect("read clickhouse response");
        assert!(
            status.is_success(),
            "clickhouse query failed ({status}): {sql}\n{body}"
        );
        body.trim().to_string()
    }

    fn ch_writer(&self) -> ClickHouseWriter {
        let secret = decrypt_secret(&self.cipher, &self.ch_connector).expect("decrypt ch secret");
        ClickHouseWriter::new(&self.ch_connector, secret, None).expect("build ClickHouseWriter")
    }

    fn executor(&self) -> SyncExecutor<SqliteStore> {
        SyncExecutor::new(self.store.clone(), self.cipher.clone(), None)
    }

    #[allow(clippy::too_many_arguments)]
    fn make_pipeline(
        &self,
        name: &str,
        source_table: &str,
        target_database: &str,
        target_table: &str,
        mode: SyncMode,
        cursor_column: Option<&str>,
        cursor_type: Option<CursorType>,
        last_cursor_value: Option<&str>,
        schema_policy: SchemaPolicy,
        batch_size: i64,
        cursor_lookback_seconds: i64,
    ) -> SyncPipeline {
        let now = now_millis();
        SyncPipeline {
            id: Uuid::new_v4().to_string(),
            name: name.to_string(),
            source_connector_id: self.pg_connector.id.clone(),
            source_schema: "public".to_string(),
            source_table: source_table.to_string(),
            target_connector_id: self.ch_connector.id.clone(),
            target_database: target_database.to_string(),
            target_table: target_table.to_string(),
            primary_key: vec!["id".to_string()],
            mode,
            cursor_column: cursor_column.map(ToString::to_string),
            cursor_type,
            last_cursor_value: last_cursor_value.map(ToString::to_string),
            schema_policy,
            target_schema_snapshot_json: None,
            batch_size,
            cursor_lookback_seconds,
            cursor_safety_lag_seconds: 0,
            exclude_columns: Vec::new(),
            description: String::new(),
            owner_id: "editor-1".to_string(),
            created_by: "editor-1".to_string(),
            created_at: now.clone(),
            updated_at: now,
        }
    }

    async fn enqueue_and_claim(&self, pipeline_id: &str, worker_id: &str) -> SyncRun {
        let now = now_millis();
        self.store
            .enqueue_sync_run(pipeline_id, "editor-1", &now)
            .await
            .expect("enqueue sync run");
        self.store
            .claim_next_queued_run(worker_id, &now)
            .await
            .expect("claim sync run")
            .expect("queued run present")
    }

    async fn wait_for_terminal_run(&self, run_id: &str, timeout: Duration) -> SyncRun {
        tokio::time::timeout(timeout, async {
            loop {
                let row = self
                    .store
                    .get_sync_run(run_id)
                    .await
                    .expect("get sync run")
                    .expect("sync run exists");
                if row.status.is_terminal() {
                    break row;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("timed out waiting for sync run to reach terminal status")
    }
}

fn read_vm_rss_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").expect("read /proc/self/status");
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kib = rest
                .split_whitespace()
                .next()
                .expect("VmRSS numeric value")
                .parse::<u64>()
                .expect("parse VmRSS kB");
            return kib;
        }
    }
    panic!("VmRSS line not found in /proc/self/status");
}

#[tokio::test]
#[ignore = "requires Docker engine; executed by the CI container-tests job"]
async fn ac_8_ec_6_ec_14_real_pg16_to_ch24_8_incremental_full_snapshot_empty_and_non_atomic() {
    let env = setup_env().await;
    let mut pg = env.pg_connect().await;
    let exec = env.executor();
    let writer = env.ch_writer();

    // Seed `public.raw_orders` exercising every key mapped type, including
    // BOOL, NUMERIC(10,2), unconstrained NUMERIC, TIMESTAMPTZ, DATE, UUID,
    // JSONB, INT, TEXT, and TIMESTAMP(3) WITHOUT TIME ZONE.
    sqlx::query(
        "CREATE TABLE public.raw_orders (
            id INT PRIMARY KEY,
            amount NUMERIC(10, 2) NOT NULL,
            raw_numeric NUMERIC,
            flag BOOL NOT NULL,
            event_date DATE NOT NULL,
            ext_id UUID NOT NULL,
            payload JSONB NOT NULL,
            label TEXT NOT NULL,
            created_ts TIMESTAMP(3) WITHOUT TIME ZONE NOT NULL,
            updated_at TIMESTAMPTZ
         )",
    )
    .execute(&mut pg)
    .await
    .expect("create raw_orders");

    sqlx::query(
        "INSERT INTO public.raw_orders
         (id, amount, raw_numeric, flag, event_date, ext_id, payload, label, created_ts, updated_at)
         VALUES (
            1,
            123.45,
            123456789012345678901234567890.123456789,
            true,
            DATE '2026-02-28',
            '11111111-2222-3333-4444-555555555555'::uuid,
            '{\"k\":\"v\",\"n\":1}'::jsonb,
            'order-1',
            TIMESTAMP '2026-01-01 08:30:15.123',
            TIMESTAMPTZ '2026-01-01T00:00:01Z'
         )",
    )
    .execute(&mut pg)
    .await
    .expect("insert sentinel row 1");

    sqlx::query(
        "INSERT INTO public.raw_orders
         (id, amount, raw_numeric, flag, event_date, ext_id, payload, label, created_ts, updated_at)
         SELECT
            g,
            ((g % 50000)::numeric / 100.0)::numeric(10, 2),
            (g::numeric * 1.25),
            (g % 2 = 0),
            DATE '2026-01-01' + (g % 300),
            ('00000000-0000-4000-8000-' || lpad(to_hex(g), 12, '0'))::uuid,
            jsonb_build_object('idx', g, 'even', (g % 2 = 0)),
            'order-' || g,
            TIMESTAMP '2026-01-01 08:00:00.123' + make_interval(secs => g::double precision),
            TIMESTAMPTZ '2026-01-01T00:00:00Z' + make_interval(secs => g::double precision)
         FROM generate_series(2, 25000) g",
    )
    .execute(&mut pg)
    .await
    .expect("insert 24999 rows");

    // 3 NULL-cursor rows excluded from incremental runs but included in full_snapshot.
    sqlx::query(
        "INSERT INTO public.raw_orders
         (id, amount, raw_numeric, flag, event_date, ext_id, payload, label, created_ts, updated_at)
         SELECT
            g,
            10.00,
            NULL,
            false,
            DATE '2026-03-01',
            ('00000000-0000-4000-8000-' || lpad(to_hex(g), 12, '0'))::uuid,
            '{\"null_cursor\":true}'::jsonb,
            'null-cursor-' || g,
            TIMESTAMP '2026-01-02 00:00:00.456',
            NULL
         FROM generate_series(25001, 25003) g",
    )
    .execute(&mut pg)
    .await
    .expect("insert 3 null-cursor rows");

    // Task 4 carry-forward proof: custom domain is preserved during live PG16
    // introspection and rejected by `map_pg_columns` unless excluded.
    sqlx::query("CREATE DOMAIN public.positive_amount AS NUMERIC(10, 2) CHECK (VALUE > 0)")
        .execute(&mut pg)
        .await
        .expect("create custom domain");
    sqlx::query(
        "CREATE TABLE public.domain_probe (id INT PRIMARY KEY, amt public.positive_amount)",
    )
    .execute(&mut pg)
    .await
    .expect("create domain_probe");
    let pg_secret = decrypt_secret(&env.cipher, &env.pg_connector).expect("decrypt pg secret");
    let domain_cols = introspect_pg_table(
        &env.pg_connector,
        &pg_secret,
        None,
        "public",
        "domain_probe",
    )
    .await
    .expect("introspect domain_probe");
    let domain_err = map_pg_columns(&domain_cols, &[])
        .expect_err("custom domain column must be rejected unless excluded");
    match domain_err {
        SyncError::UnsupportedColumns(bad) => {
            assert_eq!(bad.len(), 1);
            assert_eq!(bad[0].name, "amt");
            assert!(
                bad[0].pg_type.contains("positive_amount"),
                "expected domain name in pg_type, got {:?}",
                bad[0].pg_type
            );
        }
        other => panic!("expected UnsupportedColumns for domain column, got {other:?}"),
    }
    let filtered_domain = map_pg_columns(&domain_cols, &["amt".to_string()])
        .expect("excluding custom domain column must pass");
    assert_eq!(filtered_domain.len(), 1);
    assert_eq!(filtered_domain[0].name, "id");

    // AC-8 step 1: initial incremental sync of 25,000 non-null rows (+3 null-cursor skipped).
    let pipeline = env.make_pipeline(
        "ac8-orders",
        "raw_orders",
        CH_DB,
        "raw_orders",
        SyncMode::Incremental,
        Some("updated_at"),
        Some(CursorType::Timestamp),
        None,
        SchemaPolicy::PauseAndWarn,
        10_000,
        0,
    );
    env.store
        .create_sync_pipeline(&pipeline)
        .await
        .expect("create pipeline");

    let run1 = env.enqueue_and_claim(&pipeline.id, "worker-ac8").await;
    exec.execute_run(&run1).await.expect("ac8 run1 succeeds");
    let run1_done = env
        .store
        .get_sync_run(&run1.id)
        .await
        .expect("get run1")
        .expect("run1 exists");
    assert_eq!(run1_done.status, SyncRunStatus::Success);
    assert_eq!(run1_done.rows_read, 25_000);
    assert_eq!(run1_done.rows_written, 25_000);
    assert_eq!(run1_done.rows_skipped_null_cursor, 3);
    let cursor_after_run1 = run1_done
        .cursor_after
        .clone()
        .expect("cursor_after populated");

    let p_after_1 = env
        .store
        .get_sync_pipeline(&pipeline.id)
        .await
        .expect("get pipeline")
        .expect("exists");
    assert_eq!(
        p_after_1.last_cursor_value.as_deref(),
        Some(cursor_after_run1.as_str())
    );
    assert_eq!(
        env.ch_exec("SELECT count() FROM `analytics`.`raw_orders` FINAL FORMAT TabSeparatedRaw")
            .await,
        "25000"
    );
    assert_eq!(
        env.ch_exec(
            "SELECT engine FROM system.tables WHERE database = 'analytics' AND name = 'raw_orders' FORMAT TabSeparatedRaw"
        )
        .await,
        "ReplacingMergeTree"
    );

    // Spot-check sentinel row 1 across all mapped types (including `timestamp(3)`).
    let row1_check = env
        .ch_exec(
            "SELECT toString(amount), raw_numeric, if(flag, 'true', 'false'), toString(event_date), \
                    ext_id, payload, label, toString(created_ts, 'UTC'), _calma_version, _calma_is_deleted \
             FROM `analytics`.`raw_orders` FINAL WHERE id = 1 FORMAT TabSeparatedRaw",
        )
        .await;
    let fields: Vec<&str> = row1_check.split('\t').collect();
    assert_eq!(fields.len(), 10, "unexpected row1 fields: {row1_check:?}");
    assert_eq!(fields[0], "123.45");
    assert_eq!(fields[1], "123456789012345678901234567890.123456789");
    assert_eq!(fields[2], "true");
    assert_eq!(fields[3], "2026-02-28");
    assert_eq!(fields[4], "11111111-2222-3333-4444-555555555555");
    let payload_json: serde_json::Value =
        serde_json::from_str(fields[5]).expect("valid JSONB text in ClickHouse");
    assert_eq!(payload_json, serde_json::json!({"k": "v", "n": 1}));
    assert_eq!(fields[6], "order-1");
    assert!(
        fields[7].starts_with("2026-01-01 08:30:15.123"),
        "expected timestamp(3) preserved, got {:?}",
        fields[7]
    );
    assert_eq!(fields[8], "1");
    assert_eq!(fields[9], "0");

    // Verify column types in ClickHouse system.columns match Task 2 contract.
    let col_types = env
        .ch_exec(
            "SELECT concat(name, ':', type) FROM system.columns \
             WHERE database = 'analytics' AND table = 'raw_orders' ORDER BY position FORMAT TabSeparatedRaw",
        )
        .await;
    let type_map: std::collections::HashMap<&str, &str> = col_types
        .lines()
        .filter_map(|l| l.split_once(':'))
        .collect();
    assert_eq!(type_map.get("id").copied(), Some("Int32"));
    assert_eq!(type_map.get("amount").copied(), Some("Decimal(10, 2)"));
    assert_eq!(
        type_map.get("raw_numeric").copied(),
        Some("Nullable(String)")
    );
    assert_eq!(type_map.get("flag").copied(), Some("Bool"));
    assert_eq!(type_map.get("event_date").copied(), Some("Date32"));
    assert_eq!(type_map.get("ext_id").copied(), Some("String"));
    assert_eq!(type_map.get("payload").copied(), Some("String"));
    assert_eq!(type_map.get("label").copied(), Some("String"));
    assert_eq!(
        type_map.get("created_ts").copied(),
        Some("DateTime64(6, 'UTC')")
    );
    assert_eq!(
        type_map.get("updated_at").copied(),
        Some("Nullable(DateTime64(6, 'UTC'))")
    );

    // AC-8 step 2: insert 500 new rows, including 10 sharing the exact max updated_at
    // boundary (row 25000's timestamp). Re-run must deduplicate cleanly to 25,500.
    sqlx::query(
        "INSERT INTO public.raw_orders
         (id, amount, raw_numeric, flag, event_date, ext_id, payload, label, created_ts, updated_at)
         SELECT
            g,
            42.50,
            '42.50',
            true,
            DATE '2026-04-01',
            ('00000000-0000-4000-8000-' || lpad(to_hex(g), 12, '0'))::uuid,
            '{\"boundary\":true}'::jsonb,
            'boundary-' || g,
            TIMESTAMP '2026-01-01 15:00:00.000',
            CASE
                WHEN g <= 25013
                THEN TIMESTAMPTZ '2026-01-01T00:00:00Z' + make_interval(secs => 25000::double precision)
                ELSE TIMESTAMPTZ '2026-01-01T00:00:00Z' + make_interval(secs => g::double precision)
            END
         FROM generate_series(25004, 25503) g",
    )
    .execute(&mut pg)
    .await
    .expect("insert 500 incremental rows");

    let run2 = env.enqueue_and_claim(&pipeline.id, "worker-ac8").await;
    exec.execute_run(&run2).await.expect("ac8 run2 succeeds");
    let run2_done = env
        .store
        .get_sync_run(&run2.id)
        .await
        .expect("get run2")
        .expect("run2 exists");
    assert_eq!(run2_done.status, SyncRunStatus::Success);
    // Row 25000 (at exact boundary) + 10 new boundary rows + 490 newer rows = 501.
    assert_eq!(run2_done.rows_read, 501);
    assert_eq!(run2_done.rows_written, 501);
    assert_eq!(run2_done.rows_skipped_null_cursor, 3);
    assert_eq!(
        env.ch_exec("SELECT count() FROM `analytics`.`raw_orders` FINAL FORMAT TabSeparatedRaw")
            .await,
        "25500"
    );

    // AC-8 step 3: full_snapshot swaps via staging table, cleans up staging, and
    // captures all 25,503 rows including the 3 NULL-cursor rows.
    let mut full_pipeline = env
        .store
        .get_sync_pipeline(&pipeline.id)
        .await
        .expect("get pipeline")
        .expect("exists");
    full_pipeline.mode = SyncMode::FullSnapshot;
    full_pipeline.updated_at = now_millis();
    assert!(env
        .store
        .update_sync_pipeline(&full_pipeline, &full_pipeline.created_by)
        .await
        .expect("switch to full_snapshot"));

    let run3 = env.enqueue_and_claim(&pipeline.id, "worker-ac8").await;
    assert_eq!(run3.run_seq, 3);
    exec.execute_run(&run3)
        .await
        .expect("ac8 run3 full_snapshot");
    let run3_done = env
        .store
        .get_sync_run(&run3.id)
        .await
        .expect("get run3")
        .expect("run3 exists");
    assert_eq!(run3_done.status, SyncRunStatus::Success);
    assert_eq!(run3_done.rows_read, 25_503);
    assert_eq!(run3_done.rows_written, 25_503);
    let staging_3 = staging_table_name("raw_orders", run3.run_seq).expect("staging name");
    assert!(
        !writer
            .table_exists(CH_DB, &staging_3)
            .await
            .expect("check staging absence"),
        "staging table {staging_3} must be dropped after EXCHANGE TABLES"
    );
    assert_eq!(
        env.ch_exec("SELECT count() FROM `analytics`.`raw_orders` FINAL FORMAT TabSeparatedRaw")
            .await,
        "25503"
    );

    // EC-6: empty table (0 rows) succeeds and leaves existing cursor untouched.
    sqlx::query(
        "CREATE TABLE public.empty_orders (
            id INT PRIMARY KEY,
            amount NUMERIC(10, 2) NOT NULL,
            updated_at TIMESTAMPTZ
         )",
    )
    .execute(&mut pg)
    .await
    .expect("create empty_orders");
    let sentinel_cursor = "2026-01-01T12:00:00.000000Z";
    let empty_pipeline = env.make_pipeline(
        "ec6-empty",
        "empty_orders",
        CH_DB,
        "empty_orders",
        SyncMode::Incremental,
        Some("updated_at"),
        Some(CursorType::Timestamp),
        Some(sentinel_cursor),
        SchemaPolicy::PauseAndWarn,
        10_000,
        0,
    );
    env.store
        .create_sync_pipeline(&empty_pipeline)
        .await
        .expect("create empty pipeline");
    let empty_run = env
        .enqueue_and_claim(&empty_pipeline.id, "worker-ec6")
        .await;
    exec.execute_run(&empty_run)
        .await
        .expect("ec6 empty sync succeeds");
    let empty_done = env
        .store
        .get_sync_run(&empty_run.id)
        .await
        .expect("get empty run")
        .expect("exists");
    assert_eq!(empty_done.status, SyncRunStatus::Success);
    assert_eq!(empty_done.rows_read, 0);
    assert_eq!(empty_done.rows_written, 0);
    assert_eq!(empty_done.rows_skipped_null_cursor, 0);
    assert_eq!(empty_done.cursor_after, None);
    let empty_reloaded = env
        .store
        .get_sync_pipeline(&empty_pipeline.id)
        .await
        .expect("reload empty pipeline")
        .expect("exists");
    assert_eq!(
        empty_reloaded.last_cursor_value.as_deref(),
        Some(sentinel_cursor)
    );

    // EC-14: non-Atomic ClickHouse database (`ENGINE = Memory`) is rejected
    // with VALIDATION_ERROR before any staging table is created or swapped.
    env.ch_exec("CREATE DATABASE IF NOT EXISTS `non_atomic_db` ENGINE = Memory")
        .await;
    let atomic_err = writer
        .ensure_atomic_database("non_atomic_db")
        .await
        .expect_err("Memory engine must be rejected for EXCHANGE TABLES");
    assert!(
        matches!(atomic_err, SyncError::Validation(ref msg) if msg.contains("Memory") && msg.contains("Atomic")),
        "unexpected non-atomic error: {atomic_err:?}"
    );
    let api_err: calma_core::ApiError = atomic_err.into();
    assert_eq!(api_err.status, 400);
    assert_eq!(api_err.code, ErrorCode::ValidationError);

    let non_atomic_pipeline = env.make_pipeline(
        "ec14-non-atomic",
        "empty_orders",
        "non_atomic_db",
        "orders_mem",
        SyncMode::FullSnapshot,
        None,
        None,
        None,
        SchemaPolicy::PauseAndWarn,
        10_000,
        0,
    );
    env.store
        .create_sync_pipeline(&non_atomic_pipeline)
        .await
        .expect("create non-atomic pipeline");
    let mem_run = env
        .enqueue_and_claim(&non_atomic_pipeline.id, "worker-ec14")
        .await;
    let mem_err = exec
        .execute_run(&mem_run)
        .await
        .expect_err("full_snapshot against Memory db must fail");
    assert!(matches!(mem_err, SyncError::Validation(_)), "{mem_err:?}");
    let mem_done = env
        .store
        .get_sync_run(&mem_run.id)
        .await
        .expect("get mem run")
        .expect("exists");
    assert_eq!(mem_done.status, SyncRunStatus::Failed);
    assert!(
        mem_done
            .error_summary
            .as_deref()
            .is_some_and(|s| s.contains("Memory") && s.contains("Atomic")),
        "expected Memory/Atomic explanation in {:?}",
        mem_done.error_summary
    );

    let _ = pg.close().await;
    env.store.close().await;
}

#[tokio::test]
#[ignore = "requires Docker engine; executed by the CI container-tests job"]
async fn ac_9_real_pg16_to_ch24_8_schema_drift_pause_and_auto_add() {
    let env = setup_env().await;
    let mut pg = env.pg_connect().await;
    let exec = env.executor();

    // Part 1: `pause_and_warn` halts on INT -> TEXT change and dropped column.
    sqlx::query(
        "CREATE TABLE public.drift_orders (
            id INT PRIMARY KEY,
            qty INT NOT NULL,
            legacy_col TEXT,
            updated_at TIMESTAMPTZ NOT NULL
         )",
    )
    .execute(&mut pg)
    .await
    .expect("create drift_orders");
    sqlx::query(
        "INSERT INTO public.drift_orders (id, qty, legacy_col, updated_at)
         SELECT g, g, 'old-' || g, TIMESTAMPTZ '2026-01-01T00:00:00Z' + make_interval(secs => g::double precision)
         FROM generate_series(1, 50) g",
    )
    .execute(&mut pg)
    .await
    .expect("seed drift_orders");

    let pause_pipeline = env.make_pipeline(
        "ac9-pause",
        "drift_orders",
        CH_DB,
        "drift_orders",
        SyncMode::Incremental,
        Some("updated_at"),
        Some(CursorType::Timestamp),
        None,
        SchemaPolicy::PauseAndWarn,
        1_000,
        0,
    );
    env.store
        .create_sync_pipeline(&pause_pipeline)
        .await
        .expect("create pause pipeline");

    let run1 = env
        .enqueue_and_claim(&pause_pipeline.id, "worker-ac9")
        .await;
    exec.execute_run(&run1).await.expect("run1 succeeds");
    assert_eq!(
        env.ch_exec("SELECT count() FROM `analytics`.`drift_orders` FINAL FORMAT TabSeparatedRaw")
            .await,
        "50"
    );
    let cursor_before_drift = env
        .store
        .get_sync_pipeline(&pause_pipeline.id)
        .await
        .expect("get pause pipeline")
        .expect("exists")
        .last_cursor_value
        .expect("cursor set after run1");

    // Mutate PG schema and add a newer row that must NOT be ingested while paused.
    sqlx::query("ALTER TABLE public.drift_orders ALTER COLUMN qty TYPE TEXT USING qty::text")
        .execute(&mut pg)
        .await
        .expect("alter qty int -> text");
    sqlx::query("ALTER TABLE public.drift_orders DROP COLUMN legacy_col")
        .execute(&mut pg)
        .await
        .expect("drop legacy_col");
    sqlx::query(
        "INSERT INTO public.drift_orders (id, qty, updated_at)
         VALUES (51, 'ninety', TIMESTAMPTZ '2026-01-01T01:00:00Z')",
    )
    .execute(&mut pg)
    .await
    .expect("insert post-drift row");

    let run2 = env
        .enqueue_and_claim(&pause_pipeline.id, "worker-ac9")
        .await;
    exec.execute_run(&run2)
        .await
        .expect("paused drift completes gracefully");
    let run2_done = env
        .store
        .get_sync_run(&run2.id)
        .await
        .expect("get run2")
        .expect("exists");
    assert_eq!(run2_done.status, SyncRunStatus::PausedSchemaDrift);
    assert_eq!(run2_done.rows_written, 0);
    let summary = run2_done
        .error_summary
        .as_deref()
        .expect("drift report summary");
    assert!(summary.contains("qty"), "missing qty in {summary}");
    assert!(
        summary.contains("legacy_col"),
        "missing legacy_col in {summary}"
    );
    let report: DriftReport =
        serde_json::from_str(summary).expect("error_summary contains serialized DriftReport");
    assert_eq!(report.removed_columns, vec!["legacy_col"]);
    assert!(report.type_changes.iter().any(|c| c.column == "qty"));

    assert_eq!(
        env.ch_exec("SELECT count() FROM `analytics`.`drift_orders` FINAL FORMAT TabSeparatedRaw")
            .await,
        "50"
    );
    let after_pause = env
        .store
        .get_sync_pipeline(&pause_pipeline.id)
        .await
        .expect("reload pause pipeline")
        .expect("exists");
    assert_eq!(
        after_pause.last_cursor_value.as_deref(),
        Some(cursor_before_drift.as_str())
    );

    // Part 2: `auto_add_nullable` adds `notes Nullable(String)` and continues syncing.
    sqlx::query(
        "CREATE TABLE public.drift_auto (
            id INT PRIMARY KEY,
            amount NUMERIC(10, 2) NOT NULL,
            updated_at TIMESTAMPTZ NOT NULL
         )",
    )
    .execute(&mut pg)
    .await
    .expect("create drift_auto");
    sqlx::query(
        "INSERT INTO public.drift_auto (id, amount, updated_at)
         SELECT g, g::numeric(10, 2), TIMESTAMPTZ '2026-01-01T00:00:00Z' + make_interval(secs => g::double precision)
         FROM generate_series(1, 20) g",
    )
    .execute(&mut pg)
    .await
    .expect("seed drift_auto");

    let auto_pipeline = env.make_pipeline(
        "ac9-auto",
        "drift_auto",
        CH_DB,
        "drift_auto",
        SyncMode::Incremental,
        Some("updated_at"),
        Some(CursorType::Timestamp),
        None,
        SchemaPolicy::AutoAddNullable,
        1_000,
        0,
    );
    env.store
        .create_sync_pipeline(&auto_pipeline)
        .await
        .expect("create auto pipeline");

    let auto_run1 = env.enqueue_and_claim(&auto_pipeline.id, "worker-ac9").await;
    exec.execute_run(&auto_run1)
        .await
        .expect("auto run1 succeeds");
    assert_eq!(
        env.ch_exec("SELECT count() FROM `analytics`.`drift_auto` FINAL FORMAT TabSeparatedRaw")
            .await,
        "20"
    );

    sqlx::query("ALTER TABLE public.drift_auto ADD COLUMN notes TEXT")
        .execute(&mut pg)
        .await
        .expect("add nullable notes column");
    sqlx::query(
        "INSERT INTO public.drift_auto (id, amount, updated_at, notes)
         SELECT g, g::numeric(10, 2), TIMESTAMPTZ '2026-01-01T00:00:00Z' + make_interval(secs => g::double precision),
                'added-' || g
         FROM generate_series(21, 25) g",
    )
    .execute(&mut pg)
    .await
    .expect("insert 5 rows with notes");

    let auto_run2 = env.enqueue_and_claim(&auto_pipeline.id, "worker-ac9").await;
    exec.execute_run(&auto_run2)
        .await
        .expect("auto run2 succeeds");
    let auto_done = env
        .store
        .get_sync_run(&auto_run2.id)
        .await
        .expect("get auto run2")
        .expect("exists");
    assert_eq!(auto_done.status, SyncRunStatus::Success);
    assert_eq!(
        env.ch_exec(
            "SELECT type FROM system.columns \
             WHERE database = 'analytics' AND table = 'drift_auto' AND name = 'notes' FORMAT TabSeparatedRaw"
        )
        .await,
        "Nullable(String)"
    );
    assert_eq!(
        env.ch_exec("SELECT count() FROM `analytics`.`drift_auto` FINAL FORMAT TabSeparatedRaw")
            .await,
        "25"
    );
    assert_eq!(
        env.ch_exec(
            "SELECT notes FROM `analytics`.`drift_auto` FINAL WHERE id = 25 FORMAT TabSeparatedRaw"
        )
        .await,
        "added-25"
    );

    let _ = pg.close().await;
    env.store.close().await;
}

#[tokio::test]
#[ignore = "requires Docker engine; executed by the CI container-tests job"]
async fn ac_14_real_late_commit_lookback_and_worker_crash_recovery() {
    let env = setup_env().await;
    let mut pg = env.pg_connect().await;

    sqlx::query(
        "CREATE TABLE public.events_ac14 (
            id INT PRIMARY KEY,
            payload TEXT NOT NULL,
            updated_at TIMESTAMPTZ NOT NULL
         )",
    )
    .execute(&mut pg)
    .await
    .expect("create events_ac14");
    sqlx::query(
        "INSERT INTO public.events_ac14 (id, payload, updated_at)
         SELECT
            g,
            'evt-' || g,
            TIMESTAMPTZ '2026-06-01T12:00:00Z' - make_interval(mins => (100 - g)::int)
         FROM generate_series(1, 100) g",
    )
    .execute(&mut pg)
    .await
    .expect("seed 100 events ending at 2026-06-01T12:00:00Z");

    let pipeline = env.make_pipeline(
        "ac14-events",
        "events_ac14",
        CH_DB,
        "events_ac14",
        SyncMode::Incremental,
        Some("updated_at"),
        Some(CursorType::Timestamp),
        None,
        SchemaPolicy::PauseAndWarn,
        50,
        300,
    );
    env.store
        .create_sync_pipeline(&pipeline)
        .await
        .expect("create ac14 pipeline");

    let (stop1_tx, stop1_rx) = watch::channel(false);
    let worker1 = SyncWorker::new(
        env.store.clone(),
        env.cipher.clone(),
        None,
        WorkerConfig {
            worker_id: "ac14-worker-1".to_string(),
            poll_interval: Duration::from_millis(50),
            heartbeat_interval: Duration::from_millis(200),
            stale_threshold: Duration::from_secs(1),
        },
    );
    let worker1_handle = tokio::spawn(worker1.run(stop1_rx));

    // Initial sync reaches cursor T = 2026-06-01T12:00:00.000000Z.
    let run1 = env
        .store
        .enqueue_sync_run(&pipeline.id, "editor-1", &now_millis())
        .await
        .expect("enqueue run1");
    let run1_done = env
        .wait_for_terminal_run(&run1.id, Duration::from_secs(30))
        .await;
    assert_eq!(run1_done.status, SyncRunStatus::Success);
    assert_eq!(run1_done.rows_read, 100);
    assert_eq!(run1_done.rows_written, 100);
    assert_eq!(
        env.ch_exec("SELECT count() FROM `analytics`.`events_ac14` FINAL FORMAT TabSeparatedRaw")
            .await,
        "100"
    );
    let cursor_t = "2026-06-01T12:00:00.000000Z";
    assert_eq!(
        env.store
            .get_sync_pipeline(&pipeline.id)
            .await
            .expect("get pipeline")
            .expect("exists")
            .last_cursor_value
            .as_deref(),
        Some(cursor_t)
    );

    // Late-committed row at T - 2 minutes (inside the 5-minute lookback window).
    sqlx::query(
        "INSERT INTO public.events_ac14 (id, payload, updated_at)
         VALUES (101, 'late-commit', TIMESTAMPTZ '2026-06-01T11:58:00Z')",
    )
    .execute(&mut pg)
    .await
    .expect("insert late-committed row");

    let run2 = env
        .store
        .enqueue_sync_run(&pipeline.id, "editor-1", &now_millis())
        .await
        .expect("enqueue run2");
    let run2_done = env
        .wait_for_terminal_run(&run2.id, Duration::from_secs(30))
        .await;
    assert_eq!(run2_done.status, SyncRunStatus::Success);
    // Rows 95..=100 (at 11:55..=12:00) + late row 101 (at 11:58) = 7 rows read/written.
    assert_eq!(run2_done.rows_read, 7);
    assert_eq!(run2_done.rows_written, 7);
    assert_eq!(run2_done.cursor_after, None);
    assert_eq!(
        env.ch_exec("SELECT count() FROM `analytics`.`events_ac14` FINAL FORMAT TabSeparatedRaw")
            .await,
        "101"
    );
    assert_eq!(
        env.ch_exec(
            "SELECT payload FROM `analytics`.`events_ac14` FINAL WHERE id = 101 FORMAT TabSeparatedRaw"
        )
        .await,
        "late-commit"
    );

    stop1_tx.send(true).expect("stop worker 1");
    worker1_handle
        .await
        .expect("join worker 1")
        .expect("worker 1 clean shutdown");

    // Simulate a crashed worker leaving run 3 stuck `running` with expired heartbeat.
    let stale_at = millis_of(Utc::now() - chrono::Duration::seconds(120));
    env.store
        .enqueue_sync_run(&pipeline.id, "editor-1", &stale_at)
        .await
        .expect("enqueue stale run3");
    let stuck_run3 = env
        .store
        .claim_next_queued_run("crashed-worker-dead", &stale_at)
        .await
        .expect("claim stale run3")
        .expect("run3 present");
    assert_eq!(stuck_run3.run_seq, 3);

    let busy_err = env
        .store
        .enqueue_sync_run(&pipeline.id, "editor-1", &now_millis())
        .await
        .expect_err("stuck running row must block new enqueue with 409");
    assert_eq!(busy_err.code, ErrorCode::SyncAlreadyRunning);

    let (stop2_tx, stop2_rx) = watch::channel(false);
    let worker2 = SyncWorker::new(
        env.store.clone(),
        env.cipher.clone(),
        None,
        WorkerConfig {
            worker_id: "ac14-worker-2".to_string(),
            poll_interval: Duration::from_millis(50),
            heartbeat_interval: Duration::from_millis(200),
            stale_threshold: Duration::from_secs(1),
        },
    );
    let worker2_handle = tokio::spawn(worker2.run(stop2_rx));

    let reaped_run3 = env
        .wait_for_terminal_run(&stuck_run3.id, Duration::from_secs(10))
        .await;
    assert_eq!(reaped_run3.status, SyncRunStatus::Failed);
    assert_eq!(reaped_run3.error_summary.as_deref(), Some("WORKER_LOST"));
    assert_eq!(
        env.store
            .get_sync_pipeline(&pipeline.id)
            .await
            .expect("get pipeline after reap")
            .expect("exists")
            .last_cursor_value
            .as_deref(),
        Some(cursor_t)
    );

    sqlx::query(
        "INSERT INTO public.events_ac14 (id, payload, updated_at)
         VALUES (102, 'after-recovery', TIMESTAMPTZ '2026-06-01T12:01:00Z')",
    )
    .execute(&mut pg)
    .await
    .expect("insert post-recovery row");

    let run4 = env
        .store
        .enqueue_sync_run(&pipeline.id, "editor-1", &now_millis())
        .await
        .expect("reaped run must release partial unique index");
    assert_eq!(run4.run_seq, 4);
    let run4_done = env
        .wait_for_terminal_run(&run4.id, Duration::from_secs(30))
        .await;
    assert_eq!(run4_done.status, SyncRunStatus::Success);
    assert_eq!(
        env.ch_exec("SELECT count() FROM `analytics`.`events_ac14` FINAL FORMAT TabSeparatedRaw")
            .await,
        "102"
    );
    assert_eq!(
        env.store
            .get_sync_pipeline(&pipeline.id)
            .await
            .expect("get pipeline after recovery")
            .expect("exists")
            .last_cursor_value
            .as_deref(),
        Some("2026-06-01T12:01:00.000000Z")
    );

    stop2_tx.send(true).expect("stop worker 2");
    worker2_handle
        .await
        .expect("join worker 2")
        .expect("worker 2 clean shutdown");

    let _ = pg.close().await;
    env.store.close().await;
}

#[tokio::test]
#[ignore = "requires Docker engine; executed by the CI container-tests job"]
async fn nfr_3_million_row_streaming_sync_rss_bound() {
    let env = setup_env().await;
    let mut pg = env.pg_connect().await;
    let exec = env.executor();
    let writer = env.ch_writer();

    sqlx::query(
        "CREATE TABLE public.big_orders (
            id BIGINT PRIMARY KEY,
            amount NUMERIC(10, 2) NOT NULL,
            label TEXT NOT NULL,
            updated_at TIMESTAMPTZ NOT NULL
         )",
    )
    .execute(&mut pg)
    .await
    .expect("create big_orders");
    sqlx::query(
        "INSERT INTO public.big_orders (id, amount, label, updated_at)
         SELECT
            g,
            ((g % 10000)::numeric / 100.0)::numeric(10, 2),
            'order-' || g,
            TIMESTAMPTZ '2026-01-01T00:00:00Z' + make_interval(secs => g::double precision)
         FROM generate_series(1, 1000000) g",
    )
    .execute(&mut pg)
    .await
    .expect("seed 1,000,000 rows");
    let _ = pg.close().await;

    let pipeline = env.make_pipeline(
        "nfr3-big-orders",
        "big_orders",
        CH_DB,
        "big_orders",
        SyncMode::FullSnapshot,
        None,
        None,
        None,
        SchemaPolicy::PauseAndWarn,
        10_000,
        0,
    );
    env.store
        .create_sync_pipeline(&pipeline)
        .await
        .expect("create nfr3 pipeline");
    let run = env.enqueue_and_claim(&pipeline.id, "worker-nfr3").await;

    let baseline_kib = read_vm_rss_kib();
    let peak_kib = Arc::new(AtomicU64::new(baseline_kib));
    let done_flag = Arc::new(AtomicBool::new(false));

    let sampler_peak = peak_kib.clone();
    let sampler_done = done_flag.clone();
    let sampler = std::thread::spawn(move || {
        while !sampler_done.load(Ordering::Relaxed) {
            let rss = read_vm_rss_kib();
            sampler_peak.fetch_max(rss, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(200));
        }
    });

    let started = Instant::now();
    let sync_res = exec.execute_run(&run).await;
    let elapsed_ms = started.elapsed().as_millis();
    peak_kib.fetch_max(read_vm_rss_kib(), Ordering::Relaxed);
    done_flag.store(true, Ordering::Relaxed);
    sampler.join().expect("join RSS sampler thread");

    sync_res.expect("1M row streaming sync succeeds");
    let run_done = env
        .store
        .get_sync_run(&run.id)
        .await
        .expect("get nfr3 run")
        .expect("exists");
    assert_eq!(run_done.status, SyncRunStatus::Success);
    assert_eq!(run_done.rows_read, 1_000_000);
    assert_eq!(run_done.rows_written, 1_000_000);

    let baseline_mib = baseline_kib as f64 / 1024.0;
    let peak_mib = peak_kib.load(Ordering::Relaxed).max(baseline_kib) as f64 / 1024.0;
    let delta_mib = peak_mib - baseline_mib;
    println!(
        "NFR-3 MEASURED: baseline_mib={baseline_mib:.1} peak_mib={peak_mib:.1} delta_mib={delta_mib:.1} rows_written={} elapsed_ms={elapsed_ms}",
        run_done.rows_written
    );

    assert_eq!(
        env.ch_exec("SELECT count() FROM `analytics`.`big_orders` FINAL FORMAT TabSeparatedRaw")
            .await,
        "1000000"
    );
    let staging = staging_table_name("big_orders", run.run_seq).expect("staging name");
    assert!(!writer
        .table_exists(CH_DB, &staging)
        .await
        .expect("check staging table dropped"));
    assert!(
        delta_mib <= NFR3_RSS_DELTA_LIMIT_MIB,
        "NFR-3 RSS delta {delta_mib:.1} MiB exceeded {NFR3_RSS_DELTA_LIMIT_MIB:.1} MiB limit"
    );

    env.store.close().await;
}

/// Spec 01B AC-7: a run knows what it ran and which columns it added, also
/// when it fails afterwards.
#[tokio::test]
#[ignore = "requires Docker engine; executed by the CI container-tests job"]
async fn spec01b_ac_07_runs_record_their_definition_and_added_columns() {
    let env = setup_env().await;
    let mut pg = env.pg_connect().await;
    let exec = env.executor();

    sqlx::query("CREATE TABLE public.tracked (id INT PRIMARY KEY)")
        .execute(&mut pg)
        .await
        .expect("create source");
    sqlx::query("INSERT INTO public.tracked VALUES (1)")
        .execute(&mut pg)
        .await
        .expect("seed source");
    let pipeline = env.make_pipeline(
        "tracked",
        "tracked",
        CH_DB,
        "tracked",
        SyncMode::Incremental,
        Some("id"),
        Some(CursorType::Int64),
        None,
        SchemaPolicy::AutoAddNullable,
        1_000,
        0,
    );
    env.store.create_sync_pipeline(&pipeline).await.unwrap();

    let first = env.enqueue_and_claim(&pipeline.id, "w").await;
    exec.execute_run(&first).await.expect("first run");

    let mut edited = env
        .store
        .get_sync_pipeline(&pipeline.id)
        .await
        .unwrap()
        .unwrap();
    edited.batch_size = 500;
    env.store
        .update_sync_pipeline(&edited, "editor-1")
        .await
        .unwrap();

    sqlx::raw_sql(
        "ALTER TABLE public.tracked ADD COLUMN note TEXT;
         INSERT INTO public.tracked VALUES (2, 'two');",
    )
    .execute(&mut pg)
    .await
    .expect("add note");
    let second = env.enqueue_and_claim(&pipeline.id, "w").await;
    exec.execute_run(&second).await.expect("second run");

    // The column can be added, but no row satisfies the constraint.
    sqlx::raw_sql(
        "ALTER TABLE public.tracked ADD COLUMN extra TEXT;
         INSERT INTO public.tracked VALUES (3, 'three', 'x');",
    )
    .execute(&mut pg)
    .await
    .expect("add extra");
    env.ch_exec("ALTER TABLE `analytics`.`tracked` ADD CONSTRAINT no_rows CHECK id < 0")
        .await;
    let third = env.enqueue_and_claim(&pipeline.id, "w").await;
    exec.execute_run(&third)
        .await
        .expect_err("the target must reject the rows");
    // A retry finds the column in place, so it did not add it.
    let fourth = env.enqueue_and_claim(&pipeline.id, "w").await;
    exec.execute_run(&fourth)
        .await
        .expect_err("the target still rejects the rows");

    let mut seen = Vec::new();
    for run in [&first, &second, &third, &fourth] {
        let (status, definition, added): (String, String, String) = sqlx::query_as(
            "SELECT status, definition_json, added_columns_json FROM sync_runs WHERE id = ?",
        )
        .bind(&run.id)
        .fetch_one(env.store.pool())
        .await
        .unwrap();
        let definition: serde_json::Value = serde_json::from_str(&definition).unwrap();
        assert_eq!(definition["source"]["connectorName"], env.pg_connector.name);
        assert_eq!(definition["source"]["connectorType"], "postgres");
        assert_eq!(definition["target"]["connectorName"], env.ch_connector.name);
        assert_eq!(definition["target"]["connectorType"], "clickhouse");
        seen.push((status, definition["settings"]["batchSize"].clone(), added));
    }
    let row = |status: &str, batch: i64, added: &str| {
        (
            status.to_string(),
            serde_json::json!(batch),
            added.to_string(),
        )
    };
    assert_eq!(
        seen,
        vec![
            row("success", 1_000, "[]"),
            row(
                "success",
                500,
                r#"[{"name":"note","type":"Nullable(String)"}]"#
            ),
            row(
                "failed",
                500,
                r#"[{"name":"extra","type":"Nullable(String)"}]"#
            ),
            row("failed", 500, "[]"),
        ]
    );
}

/// Spec 02 AC-14: a sync makes its new table and new columns visible, keeps the
/// settings of the other tables, and stays successful if the refresh fails.
#[tokio::test]
#[ignore = "requires Docker engine; executed by the CI container-tests job"]
async fn spec02_ac_14_a_sync_refreshes_the_catalog() {
    let env = setup_env().await;
    let mut pg = env.pg_connect().await;
    let exec = env.executor();
    let catalog = || async {
        env.store
            .list_discovered_tables(&env.ch_connector.id)
            .await
            .unwrap()
    };
    sqlx::raw_sql(
        "CREATE TABLE public.fresh (id INT PRIMARY KEY); INSERT INTO public.fresh VALUES (1);",
    )
    .execute(&mut pg)
    .await
    .expect("seed source");
    env.ch_exec("CREATE TABLE analytics.hidden (id Int32) ENGINE = MergeTree ORDER BY id")
        .await;
    env.store
        .replace_discovered_tables(
            &env.ch_connector.id,
            &[DiscoveredTable {
                id: "hidden-id".to_string(),
                connector_id: env.ch_connector.id.clone(),
                schema_name: CH_DB.to_string(),
                name: "hidden".to_string(),
                table_type: "table".to_string(),
                file_path: None,
                is_queryable: false,
                row_count: None,
                columns: Vec::new(),
                updated_at: now_millis(),
            }],
        )
        .await
        .unwrap();
    let pipeline = env.make_pipeline(
        "fresh",
        "fresh",
        CH_DB,
        "fresh",
        SyncMode::Incremental,
        Some("id"),
        Some(CursorType::Int64),
        None,
        SchemaPolicy::AutoAddNullable,
        1_000,
        0,
    );
    env.store.create_sync_pipeline(&pipeline).await.unwrap();

    let run = env.enqueue_and_claim(&pipeline.id, "w").await;
    exec.execute_run(&run).await.expect("first run");
    let tables = catalog().await;
    let hidden = tables.iter().find(|t| t.name == "hidden").unwrap();
    assert_eq!(
        (hidden.id.as_str(), hidden.is_queryable),
        ("hidden-id", false)
    );
    let fresh = tables
        .iter()
        .find(|t| t.name == "fresh")
        .expect("new table");
    assert!(fresh.is_queryable);
    let fresh_id = fresh.id.clone();

    // Nothing new: the catalog is not read again.
    let run = env.enqueue_and_claim(&pipeline.id, "w").await;
    exec.execute_run(&run).await.expect("second run");
    assert_eq!(catalog().await, tables);

    sqlx::raw_sql("ALTER TABLE public.fresh ADD COLUMN note TEXT; INSERT INTO public.fresh VALUES (2, 'two');")
        .execute(&mut pg)
        .await
        .expect("add note");
    let run = env.enqueue_and_claim(&pipeline.id, "w").await;
    exec.execute_run(&run).await.expect("third run");
    let tables = catalog().await;
    let fresh = tables.iter().find(|t| t.name == "fresh").unwrap();
    assert_eq!(fresh.id, fresh_id);
    assert!(fresh.columns.iter().any(|c| c.name == "note"));

    // The catalog cannot be stored.
    sqlx::raw_sql(
        "DELETE FROM data_source_tables;
         CREATE TRIGGER no_catalog BEFORE INSERT ON data_source_tables
         BEGIN SELECT RAISE(ABORT, 'no catalog'); END;",
    )
    .execute(env.store.pool())
    .await
    .unwrap();
    let run = env.enqueue_and_claim(&pipeline.id, "w").await;
    exec.execute_run(&run).await.expect("fourth run");
    let run = env.store.get_sync_run(&run.id).await.unwrap().unwrap();
    assert_eq!(run.status, SyncRunStatus::Success);
    assert!(catalog().await.is_empty());
    env.store.close().await;
}
