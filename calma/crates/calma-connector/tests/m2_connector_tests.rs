//! Real-container Acceptance Criteria tests for Milestone M2 (`NFR-9`,
//! `AC-5`, `AC-7`, `AC-13`, `EC-5`).
//!
//! Uses the exact pinned server images from `calma/ci/versions.toml`:
//! - `postgres:16-alpine`
//! - `clickhouse/clickhouse-server:24.8`
//!
//! Zero mocks (`NFR-9`). Marked `#[ignore]` so `cargo test --workspace` stays
//! green on developer machines without Docker; executed in CI by the
//! `container-tests` job via:
//! `cargo test -p calma-connector --test m2_connector_tests -- --ignored --nocapture`

use calma_connector::{
    decrypt_secret, guard, ClickHouseEngine, ConnectorEngine, EngineContext, EngineError,
    GuardError, PostgresEngine, SqlDialect,
};
use calma_core::{QueryCaps, SecretCipher, SecretString};
use calma_store::{
    AuditEvent, AuditRepo, ConnectorRecord, ConnectorRepo, SqliteStore, User, UserRepo, UserRole,
};
use sqlx::{Connection, PgConnection};
use tempfile::TempDir;
use testcontainers::runners::AsyncRunner;
use testcontainers::ImageExt;
use testcontainers_modules::{clickhouse::ClickHouse, postgres::Postgres};
use uuid::Uuid;

const MASTER_KEY: [u8; 32] = [0x42; 32];

async fn seed_editor_user(store: &SqliteStore) {
    store
        .create_user(&User {
            id: "editor-1".to_string(),
            email: "editor@example.com".to_string(),
            name: "Test Editor".to_string(),
            password_hash: "$argon2id$v=19$m=19456,t=2,p=1$not-used-in-connector-test".to_string(),
            role: UserRole::Editor,
            disabled: false,
            created_at: "2026-12-21T00:00:00Z".to_string(),
            updated_at: "2026-12-21T00:00:00Z".to_string(),
        })
        .await
        .expect("seed editor user");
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
    let (ciphertext, nonce, key_id) = if password.is_empty() {
        (None, None, None)
    } else {
        let enc = cipher.encrypt(&id, password).expect("encrypt password");
        (
            Some(enc.ciphertext),
            Some(enc.nonce.to_vec()),
            Some(enc.key_id),
        )
    };

    ConnectorRecord {
        id,
        name: format!("test-{connector_type}"),
        connector_type: connector_type.to_string(),
        host: Some(host.to_string()),
        port: Some(i64::from(port)),
        database_name: Some(database.to_string()),
        schema_name: schema.map(ToString::to_string),
        username: Some(username.to_string()),
        password_ciphertext: ciphertext,
        password_nonce: nonce,
        key_id,
        tls: false,
        status: "disconnected".to_string(),
        last_error: None,
        last_tested_at: None,
        created_by: "editor-1".to_string(),
        created_at: "2026-12-21T00:00:00Z".to_string(),
        updated_at: "2026-12-21T00:00:00Z".to_string(),
    }
}

#[tokio::test]
#[ignore = "requires Docker engine; executed by the CI container-tests job"]
async fn ac_5_ac_7_ac_13_real_postgres_16_discovery_guarded_queries_and_timeout() {
    let container = Postgres::default()
        .with_db_name("calma_test")
        .with_user("calma")
        .with_password("pg-real-secret-2026")
        .with_tag("16-alpine")
        .start()
        .await
        .expect("start postgres:16-alpine container");

    let host = container.get_host().await.expect("pg host").to_string();
    let port = container.get_host_port_ipv4(5432).await.expect("pg port");

    // Seed real `public.orders` table.
    let dsn = format!("postgres://calma:pg-real-secret-2026@{host}:{port}/calma_test");
    let mut seed_conn = PgConnection::connect(&dsn).await.expect("seed connect");
    sqlx::query(
        "CREATE TABLE public.orders (
            id INT PRIMARY KEY,
            amount NUMERIC(10, 2) NOT NULL,
            region TEXT NOT NULL
         )",
    )
    .execute(&mut seed_conn)
    .await
    .expect("create orders");
    sqlx::query(
        "INSERT INTO public.orders (id, amount, region) VALUES
         (1, 100.50, 'north'),
         (2, 200.25, 'south'),
         (3, 50.00, 'north')",
    )
    .execute(&mut seed_conn)
    .await
    .expect("insert orders");
    seed_conn.close().await.expect("close seed");

    // Open real SQLite metadata store in a temp dir.
    let dir = TempDir::new().expect("tempdir");
    let store = SqliteStore::connect(&dir.path().join("calma.db"))
        .await
        .expect("sqlite store");
    seed_editor_user(&store).await;
    let cipher = SecretCipher::from_key_bytes(MASTER_KEY);

    let connector = make_connector_record(
        &cipher,
        "postgres",
        (&host, port),
        "calma_test",
        Some("public"),
        "calma",
        "pg-real-secret-2026",
    );
    store
        .create_connector(&connector)
        .await
        .expect("persist connector");

    let engine = PostgresEngine::new();
    let secret = decrypt_secret(&cipher, &connector).expect("decrypt");
    let ctx = EngineContext::new(&connector, secret, None);

    // AC-5: real discovery persists `public.orders` with real columns and `is_queryable = true`.
    let discovered = engine.discover(&ctx).await.expect("discover postgres");
    store
        .replace_discovered_tables(&connector.id, &discovered)
        .await
        .expect("persist discovered tables");
    store
        .insert_audit_event(&AuditEvent {
            id: Uuid::new_v4().to_string(),
            actor_id: Some("editor-1".to_string()),
            action: "connector.test".to_string(),
            target_type: "connector".to_string(),
            target_id: Some(connector.id.clone()),
            details_json: Some(r#"{"success":true}"#.to_string()),
            created_at: "2026-12-21T00:00:00Z".to_string(),
        })
        .await
        .expect("audit");

    let persisted = store
        .list_discovered_tables(&connector.id)
        .await
        .expect("list discovered");
    let orders = persisted
        .iter()
        .find(|t| t.schema_name == "public" && t.name == "orders")
        .expect("public.orders discovered");
    assert!(orders.is_queryable);
    assert_eq!(orders.columns.len(), 3);
    assert!(orders
        .columns
        .iter()
        .any(|c| c.name == "id" && c.is_primary_key));

    // AC-5 negative: wrong password returns real auth error without leaking the secret.
    let bad_connector = make_connector_record(
        &cipher,
        "postgres",
        (&host, port),
        "calma_test",
        Some("public"),
        "calma",
        "wrong-secret-password",
    );
    let bad_ctx = EngineContext::new(
        &bad_connector,
        SecretString::new("wrong-secret-password".to_string()),
        None,
    );
    let bad_err = engine
        .discover(&bad_ctx)
        .await
        .expect_err("wrong password must fail");
    assert!(
        matches!(bad_err, EngineError::Authentication(ref m) if !m.contains("wrong-secret-password")),
        "{bad_err:?}"
    );

    // AC-7: valid read-only query returns real results.
    let caps = QueryCaps::new(10_000, 100, 1_048_576);
    guard(
        "SELECT count(*) AS cnt FROM orders",
        SqlDialect::Postgres,
        &persisted,
        false,
    )
    .expect("guard passes valid SELECT");
    let outcome = engine
        .execute(&ctx, "SELECT count(*) AS cnt FROM orders", &caps)
        .await
        .expect("execute SELECT");
    assert_eq!(outcome.row_count, 1);
    assert_eq!(outcome.rows[0][0], serde_json::json!(3));

    // AC-7 & AC-13: mutations, multi-stmt, EXPLAIN ANALYZE, pg_read_file, unparsable SQL rejected.
    for bad_sql in [
        "DROP TABLE public.orders",
        "SELECT 1; DELETE FROM public.orders",
        "EXPLAIN ANALYZE DELETE FROM public.orders",
        "SELECT pg_read_file('/etc/passwd')",
        "SELEC ??? FROM !!!",
    ] {
        let err = guard(bad_sql, SqlDialect::Postgres, &persisted, false)
            .expect_err(&format!("must reject {bad_sql}"));
        assert!(matches!(err, GuardError::NotReadOnly(_)), "{err:?}");
    }

    // FR-10a.3: defense-in-depth — even calling engine.execute directly fails inside BEGIN READ ONLY.
    let ro_err = engine
        .execute(&ctx, "DELETE FROM public.orders", &caps)
        .await
        .expect_err("BEGIN READ ONLY must reject DELETE");
    assert!(matches!(ro_err, EngineError::Upstream(_)), "{ro_err:?}");

    // Verify `orders` table and all 3 rows are completely intact.
    let after = engine
        .execute(&ctx, "SELECT count(*) AS cnt FROM public.orders", &caps)
        .await
        .expect("orders still intact");
    assert_eq!(after.rows[0][0], serde_json::json!(3));

    // EC-5: statement timeout cancels slow query cleanly.
    let tight_caps = QueryCaps::new(200, 100, 1_048_576);
    let timeout_err = engine
        .execute(&ctx, "SELECT pg_sleep(5)", &tight_caps)
        .await
        .expect_err("slow query must time out");
    assert_eq!(timeout_err, EngineError::Timeout);
}

#[tokio::test]
#[ignore = "requires Docker engine; executed by the CI container-tests job"]
async fn ac_5_ac_7_ac_13_real_clickhouse_24_8_discovery_and_guarded_queries() {
    let container = ClickHouse::default()
        .with_tag("24.8")
        .with_env_var("CLICKHOUSE_USER", "calma")
        .with_env_var("CLICKHOUSE_PASSWORD", "ch-real-secret-2026")
        .with_env_var("CLICKHOUSE_DB", "analytics")
        .with_env_var("CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT", "1")
        .start()
        .await
        .expect("start clickhouse/clickhouse-server:24.8 container");

    let host = container.get_host().await.expect("ch host").to_string();
    let port = container.get_host_port_ipv4(8123).await.expect("ch port");
    let base_url = format!("http://{host}:{port}/");

    // Seed real `analytics.events` table.
    let client = reqwest::Client::new();
    for ddl in [
        "CREATE DATABASE IF NOT EXISTS analytics",
        "CREATE TABLE analytics.events (id UInt64, kind String) ENGINE = MergeTree ORDER BY id",
        "INSERT INTO analytics.events VALUES (1, 'click'), (2, 'view')",
    ] {
        let resp = client
            .post(&base_url)
            .header("X-ClickHouse-User", "calma")
            .header("X-ClickHouse-Key", "ch-real-secret-2026")
            .body(ddl)
            .send()
            .await
            .expect("seed clickhouse");
        assert!(
            resp.status().is_success(),
            "seed failed: {}",
            resp.text().await.unwrap_or_default()
        );
    }

    let dir = TempDir::new().expect("tempdir");
    let store = SqliteStore::connect(&dir.path().join("calma.db"))
        .await
        .expect("sqlite store");
    seed_editor_user(&store).await;
    let cipher = SecretCipher::from_key_bytes(MASTER_KEY);

    let connector = make_connector_record(
        &cipher,
        "clickhouse",
        (&host, port),
        "analytics",
        None,
        "calma",
        "ch-real-secret-2026",
    );
    store
        .create_connector(&connector)
        .await
        .expect("persist ch connector");

    let engine = ClickHouseEngine::new();
    let secret = decrypt_secret(&cipher, &connector).expect("decrypt ch secret");
    let ctx = EngineContext::new(&connector, secret, None);

    // AC-5: real discovery finds `analytics.events`.
    let discovered = engine.discover(&ctx).await.expect("discover clickhouse");
    store
        .replace_discovered_tables(&connector.id, &discovered)
        .await
        .expect("persist discovered ch tables");
    let persisted = store
        .list_discovered_tables(&connector.id)
        .await
        .expect("list discovered ch");

    let events = persisted
        .iter()
        .find(|t| t.schema_name == "analytics" && t.name == "events")
        .expect("analytics.events discovered");
    assert!(events.is_queryable);
    assert_eq!(events.columns.len(), 2);

    // AC-7: guarded SELECT over ArrowStream returns real count.
    let caps = QueryCaps::new(10_000, 100, 1_048_576);
    guard(
        "SELECT count(*) AS cnt FROM analytics.events",
        SqlDialect::ClickHouse,
        &persisted,
        false,
    )
    .expect("guard passes valid CH SELECT");
    let outcome = engine
        .execute(&ctx, "SELECT count(*) AS cnt FROM analytics.events", &caps)
        .await
        .expect("execute CH SELECT");
    assert_eq!(outcome.row_count, 1);
    assert_eq!(outcome.rows[0][0], serde_json::json!(2));

    // EC-5: ClickHouse counts a result in memory, where it is larger than in the
    // response, and ends it at its own byte cap without a word. That cap must
    // not hide rows of a result that fits.
    let fits = QueryCaps::new(10_000, 50_000, 300_000);
    let numbers = engine
        .execute(
            &ctx,
            "SELECT number AS v FROM numbers(40000) SETTINGS max_block_size = 1000",
            &fits,
        )
        .await
        .expect("269 KB fit");
    assert_eq!((numbers.row_count, numbers.truncated), (40_000, false));
    let error = engine
        .execute(
            &ctx,
            "SELECT materialize(toUInt256(0)) AS v FROM numbers(50000) SETTINGS max_block_size = 1000",
            &QueryCaps::new(10_000, 50_000, 100_000),
        )
        .await
        .expect_err("more than 100 KB");
    assert!(matches!(error, EngineError::ByteLimitExceeded), "{error:?}");

    // AC-13: SSRF table function `url(...)` and unparsable SQL rejected before forwarding.
    for bad_sql in [
        "SELECT * FROM url('http://169.254.169.254/latest/meta-data', 'TSV', 'x String')",
        "DROP TABLE analytics.events",
        "SELEC ??? FROM !!!",
    ] {
        let err = guard(bad_sql, SqlDialect::ClickHouse, &persisted, false)
            .expect_err(&format!("must reject {bad_sql}"));
        assert!(matches!(err, GuardError::NotReadOnly(_)), "{err:?}");
    }

    // FR-10a.3: defense-in-depth — `readonly=2` rejects DDL even if invoked directly.
    let ro_err = engine
        .execute(&ctx, "DROP TABLE analytics.events", &caps)
        .await
        .expect_err("readonly=2 must reject DROP");
    assert!(matches!(ro_err, EngineError::Upstream(_)), "{ro_err:?}");
}

/// Wait for `running` to report zero before `deadline`.
async fn stops_before<F, Fut>(deadline: tokio::time::Instant, running: F)
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = i64>,
{
    while running().await > 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the source was still running the query after the timeout bound"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// Spec 04 AC-4 and NFR-2: the console's Cancel only drops the request, so the
/// source itself must end the query within `timeoutMs + 2000 ms`.
#[tokio::test]
#[ignore = "requires Docker engine; executed by the CI container-tests job"]
async fn spec04_ac_4_postgres_16_ends_an_abandoned_query_within_the_timeout() {
    let container = Postgres::default()
        .with_db_name("calma_test")
        .with_user("calma")
        .with_password("pg-real-secret-2026")
        .with_tag("16-alpine")
        .start()
        .await
        .expect("start postgres:16-alpine container");
    let host = container.get_host().await.expect("pg host").to_string();
    let port = container.get_host_port_ipv4(5432).await.expect("pg port");
    let dsn = format!("postgres://calma:pg-real-secret-2026@{host}:{port}/calma_test");

    let cipher = SecretCipher::from_key_bytes(MASTER_KEY);
    let connector = make_connector_record(
        &cipher,
        "postgres",
        (&host, port),
        "calma_test",
        Some("public"),
        "calma",
        "pg-real-secret-2026",
    );
    let engine = PostgresEngine::new();
    let secret = decrypt_secret(&cipher, &connector).expect("decrypt");
    let ctx = EngineContext::new(&connector, secret, None);
    let caps = QueryCaps::new(3_000, 100, 1_048_576);

    let running = || async {
        let mut conn = PgConnection::connect(&dsn).await.expect("observe connect");
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM pg_stat_activity
             WHERE state = 'active' AND query LIKE '%pg_sleep(30)%' AND pid <> pg_backend_pid()",
        )
        .fetch_one(&mut conn)
        .await
        .expect("read pg_stat_activity")
    };

    let started = tokio::time::Instant::now();
    tokio::select! {
        outcome = engine.execute(&ctx, "SELECT pg_sleep(30)", &caps) => {
            panic!("the slow query ended on its own: {outcome:?}")
        }
        () = async {
            tokio::time::sleep(std::time::Duration::from_millis(1_000)).await;
            assert_eq!(running().await, 1, "the query must be running when it is abandoned");
        } => {}
    }
    stops_before(started + std::time::Duration::from_millis(5_000), running).await;
}

#[tokio::test]
#[ignore = "requires Docker engine; executed by the CI container-tests job"]
async fn spec04_ac_4_clickhouse_24_8_ends_an_abandoned_query_within_the_timeout() {
    let container = ClickHouse::default()
        .with_tag("24.8")
        .with_env_var("CLICKHOUSE_USER", "calma")
        .with_env_var("CLICKHOUSE_PASSWORD", "ch-real-secret-2026")
        .with_env_var("CLICKHOUSE_DB", "analytics")
        .with_env_var("CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT", "1")
        .start()
        .await
        .expect("start clickhouse/clickhouse-server:24.8 container");
    let host = container.get_host().await.expect("ch host").to_string();
    let port = container.get_host_port_ipv4(8123).await.expect("ch port");
    let base_url = format!("http://{host}:{port}/");

    let cipher = SecretCipher::from_key_bytes(MASTER_KEY);
    let connector = make_connector_record(
        &cipher,
        "clickhouse",
        (&host, port),
        "analytics",
        None,
        "calma",
        "ch-real-secret-2026",
    );
    let engine = ClickHouseEngine::new();
    let secret = decrypt_secret(&cipher, &connector).expect("decrypt");
    let ctx = EngineContext::new(&connector, secret, None);
    let caps = QueryCaps::new(3_000, 100, 1_048_576);

    // FR-8: the console reads the position of a syntax error from this format.
    let error = engine
        .execute(&ctx, "SELECT 1 1 1", &caps)
        .await
        .expect_err("a syntax error");
    assert!(
        matches!(&error, EngineError::Upstream(message) if message.contains("(line 1, col ")),
        "{error:?}"
    );

    let client = reqwest::Client::new();
    let running = || async {
        client
            .post(&base_url)
            .header("X-ClickHouse-User", "calma")
            .header("X-ClickHouse-Key", "ch-real-secret-2026")
            .body(
                "SELECT count() FROM system.processes
                 WHERE query LIKE '%spec04_marker%' AND query NOT LIKE '%system.processes%'",
            )
            .send()
            .await
            .expect("read system.processes")
            .text()
            .await
            .expect("processes body")
            .trim()
            .parse::<i64>()
            .expect("a count")
    };

    let started = tokio::time::Instant::now();
    tokio::select! {
        outcome = engine.execute(
            &ctx,
            "SELECT count() AS spec04_marker FROM system.numbers WHERE sipHash64(number) = 1",
            &caps,
        ) => {
            panic!("the slow query ended on its own: {outcome:?}")
        }
        () = async {
            tokio::time::sleep(std::time::Duration::from_millis(1_000)).await;
            assert_eq!(running().await, 1, "the query must be running when it is abandoned");
        } => {}
    }
    stops_before(started + std::time::Duration::from_millis(5_000), running).await;
}
