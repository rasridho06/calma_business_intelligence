//! Calma Spec 02 — Milestone M1 real-container AC tests (`AC-6`, `AC-11`, `NFR-7`).
//!
//! Runs against pinned `postgres:16-alpine` and `clickhouse/clickhouse-server:24.8`
//! from `calma/ci/versions.toml`. Execute with:
//!   `cargo test -p calma-api --test spec02_container_tests -- --ignored --nocapture --test-threads=1`

use std::collections::HashMap;
use std::io::Write;

use axum::body::Body;
use axum::http::{header, HeaderValue, Request, StatusCode};
use axum::Router;
use calma_api::{build_api_router, hash_bootstrap_token, AppState};
use calma_auth::LoginRateLimiter;
use calma_core::{AppConfig, SecretCipher};
use calma_store::SqliteStore;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use tempfile::TempDir;
use testcontainers::core::{IntoContainerPort, WaitFor};
use testcontainers::runners::AsyncRunner;
use testcontainers::{GenericImage, ImageExt};
use testcontainers_modules::clickhouse::ClickHouse;
use tower::ServiceExt;

const BOOTSTRAP_TOKEN: &str = "spec02-container-bootstrap";
const MASTER_KEY_HEX: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
const ORIGIN: &str = "http://localhost:8080";

async fn build_test_router() -> (TempDir, Router) {
    let dir = TempDir::new().unwrap();
    let store = SqliteStore::connect(&dir.path().join("calma.db"))
        .await
        .unwrap();
    let mut env = HashMap::new();
    env.insert("CALMA_ENV".to_string(), "development".to_string());
    env.insert(
        "CALMA_DATA_DIR".to_string(),
        dir.path().display().to_string(),
    );
    env.insert("CALMA_MASTER_KEY".to_string(), MASTER_KEY_HEX.to_string());
    env.insert("CALMA_PORT".to_string(), "8080".to_string());
    env.insert(
        "CALMA_BOOTSTRAP_TOKEN".to_string(),
        BOOTSTRAP_TOKEN.to_string(),
    );
    let config = AppConfig::from_env_map(&env).unwrap();
    let cipher = SecretCipher::from_key_bytes(config.master_key);
    let state = AppState::new(
        config,
        store,
        cipher,
        LoginRateLimiter::new(5, 900),
        Some(hash_bootstrap_token(BOOTSTRAP_TOKEN)),
    );
    (dir, build_api_router(state))
}

async fn json_req(
    router: &Router,
    method: &str,
    uri: &str,
    cookie: Option<&str>,
    payload: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    if method != "GET" {
        b = b.header(header::ORIGIN, ORIGIN);
    }
    let body = if let Some(val) = payload {
        b = b.header(header::CONTENT_TYPE, "application/json");
        Body::from(val.to_string())
    } else {
        Body::empty()
    };
    let resp = router.clone().oneshot(b.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, headers, val)
}

async fn bootstrap_admin_cookie(router: &Router) -> String {
    let (st, _, _) = json_req(
        router,
        "POST",
        "/api/v1/auth/bootstrap",
        None,
        Some(json!({
            "bootstrapToken": BOOTSTRAP_TOKEN,
            "email": "admin@calma.test",
            "name": "Admin",
            "password": "AdminPassword123!"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, headers, _) = json_req(
        router,
        "POST",
        "/api/v1/auth/login",
        None,
        Some(json!({
            "email": "admin@calma.test",
            "password": "AdminPassword123!"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    headers
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

#[tokio::test]
#[ignore = "requires Docker (ClickHouse 24.8 LTS)"]
async fn ac_11_clickhouse_15000_row_dataset_contract_verification() {
    let ch = ClickHouse::default()
        .with_tag("24.8")
        .with_env_var("CLICKHOUSE_DB", "analytics")
        .with_env_var("CLICKHOUSE_USER", "default")
        .with_env_var("CLICKHOUSE_PASSWORD", "ch_test_pass")
        .with_env_var("CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT", "1")
        .start()
        .await
        .expect("start ClickHouse 24.8 container");
    let ch_port = ch.get_host_port_ipv4(8123).await.unwrap();
    let http = reqwest::Client::new();
    let ch_url = format!("http://127.0.0.1:{ch_port}");

    for ddl in [
        "CREATE DATABASE IF NOT EXISTS analytics",
        "CREATE TABLE analytics.orders_15k (
            order_id Int64,
            status LowCardinality(String),
            amount Decimal(12, 2)
         ) ENGINE = MergeTree() ORDER BY order_id",
        "INSERT INTO analytics.orders_15k
         SELECT
            if(number = 14998, toInt64(42), toInt64(number + 1)) AS order_id,
            if(number = 14998, 'chargeback', 'paid') AS status,
            toDecimal64(19.99, 2) AS amount
         FROM numbers(15000)",
    ] {
        let resp = http
            .post(&ch_url)
            .basic_auth("default", Some("ch_test_pass"))
            .body(ddl)
            .send()
            .await
            .unwrap();
        assert!(
            resp.status().is_success(),
            "DDL failed: {}",
            resp.text().await.unwrap()
        );
    }

    let (_dir, router) = build_test_router().await;
    let admin = bootstrap_admin_cookie(&router).await;

    let (st, _, conn) = json_req(
        &router,
        "POST",
        "/api/v1/connectors",
        Some(&admin),
        Some(json!({
            "name": "ch-24-8",
            "type": "clickhouse",
            "host": "127.0.0.1",
            "port": ch_port,
            "database": "analytics",
            "username": "default",
            "password": "ch_test_pass"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let conn_id = conn["id"].as_str().unwrap().to_string();

    let (st, _, test_res) = json_req(
        &router,
        "POST",
        &format!("/api/v1/connectors/{conn_id}/test"),
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(test_res["success"], true);

    let (st, _, created) = json_req(
        &router,
        "POST",
        "/api/v1/commits",
        Some(&admin),
        Some(json!({
            "parentCommitId": null,
            "message": "Create ClickHouse contracted dataset",
            "mutations": [{
                "assetType": "dataset",
                "assetId": "ds-ch-orders",
                "action": "create",
                "baseBlobHash": null,
                "payload": {
                    "name": "CH Orders",
                    "connectorId": conn_id,
                    "sql": "SELECT order_id, status, amount FROM analytics.orders_15k",
                    "contract": {
                        "columns": [
                            { "name": "order_id", "expectedType": "int64", "nullable": false, "unique": true },
                            { "name": "status", "expectedType": "string", "nullable": false, "acceptedValues": ["paid", "refunded"] },
                            { "name": "amount", "expectedType": "decimal", "nullable": false }
                        ]
                    }
                }
            }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let head_commit = created["id"].clone();

    let (st, _, chk) = json_req(
        &router,
        "POST",
        "/api/v1/contracts/check",
        Some(&admin),
        Some(json!({ "targetType": "dataset", "targetId": "ds-ch-orders" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(chk["passed"], false);
    assert_eq!(chk["rowCountChecked"], 15_000);
    let violations = chk["violations"].as_array().unwrap();
    assert!(violations.iter().any(|v| v["column"] == "order_id"
        && v["rule"] == "uniqueness_violation"
        && v["violationCount"] == 1));
    assert!(violations.iter().any(|v| v["column"] == "status"
        && v["rule"] == "accepted_values_violation"
        && v["violationCount"] == 1));
    // LowCardinality(String) & Decimal(12,2) must NOT trigger incompatible_type (Review Focus #4)
    assert!(!violations.iter().any(|v| v["rule"] == "incompatible_type"));

    // ClickHouse 24.8 exports Date/DateTime to Arrow as UInt16/UInt32.
    let (st, _, commits) = json_req(
        &router,
        "POST",
        "/api/v1/commits",
        Some(&admin),
        Some(json!({
            "parentCommitId": head_commit,
            "message": "Contracted temporal columns",
            "mutations": [{
                "assetType": "dataset",
                "assetId": "ds-ch-time",
                "action": "create",
                "baseBlobHash": null,
                "payload": {
                    "name": "CH Time",
                    "connectorId": conn_id,
                    "sql": "SELECT today() AS d, now() AS ts, toNullable(now64(3)) AS ts64",
                    "contract": {
                        "columns": [
                            { "name": "d", "expectedType": "date", "nullable": false },
                            { "name": "ts", "expectedType": "timestamp", "nullable": false },
                            { "name": "ts64", "expectedType": "timestamp", "nullable": true }
                        ],
                        "freshness": { "timestampColumn": "ts", "maxAgeSeconds": 3600 }
                    }
                }
            }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{commits}");
    let (st, _, chk) = json_req(
        &router,
        "POST",
        "/api/v1/contracts/check",
        Some(&admin),
        Some(json!({ "targetType": "dataset", "targetId": "ds-ch-time" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{chk}");
    assert_eq!(chk["passed"], true, "{chk}");
}

#[tokio::test]
#[ignore = "requires Docker (PostgreSQL 16)"]
async fn ac_06_and_ac_11_postgres_dbt_model_contract_check() {
    let pg = GenericImage::new("postgres", "16-alpine")
        .with_exposed_port(5432.tcp())
        .with_wait_for(WaitFor::message_on_stderr(
            "database system is ready to accept connections",
        ))
        .with_env_var("POSTGRES_DB", "warehouse")
        .with_env_var("POSTGRES_USER", "postgres")
        .with_env_var("POSTGRES_PASSWORD", "pg_test_pass")
        .start()
        .await
        .expect("start PostgreSQL 16 container");
    let pg_port = pg.get_host_port_ipv4(5432).await.unwrap();

    let dsn = format!("postgres://postgres:pg_test_pass@127.0.0.1:{pg_port}/warehouse");
    let mut pool = None;
    for _ in 0..20 {
        if let Ok(p) = PgPoolOptions::new().max_connections(2).connect(&dsn).await {
            pool = Some(p);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    let pool = pool.expect("connect to postgres container");
    sqlx::query("CREATE TABLE public.fct_orders (id BIGINT NOT NULL, status TEXT NOT NULL)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO public.fct_orders (id, status) VALUES (1, 'paid'), (2, 'refunded')")
        .execute(&pool)
        .await
        .unwrap();

    let (_dir, router) = build_test_router().await;
    let admin = bootstrap_admin_cookie(&router).await;

    let (st, _, conn) = json_req(
        &router,
        "POST",
        "/api/v1/connectors",
        Some(&admin),
        Some(json!({
            "name": "pg-16",
            "type": "postgres",
            "host": "127.0.0.1",
            "port": pg_port,
            "database": "warehouse",
            "schema": "public",
            "username": "postgres",
            "password": "pg_test_pass"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let conn_id = conn["id"].as_str().unwrap().to_string();

    let (st, _, _) = json_req(
        &router,
        "POST",
        &format!("/api/v1/connectors/{conn_id}/test"),
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, proj) = json_req(
        &router,
        "POST",
        "/api/v1/dbt-projects",
        Some(&admin),
        Some(json!({
            "name": "PG Shop",
            "sourceMode": "managed_bundle",
            "targetConnectorId": conn_id,
            "targetSchema": "public"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let proj_id = proj["id"].as_str().unwrap().to_string();

    let manifest = json!({
        "metadata": { "dbt_schema_version": "https://schemas.getdbt.com/dbt/manifest/v12.json" },
        "sources": {},
        "nodes": {
            "model.shop.fct_orders": {
                "unique_id": "model.shop.fct_orders",
                "resource_type": "model",
                "package_name": "shop",
                "name": "fct_orders",
                "schema": "public",
                "alias": "fct_orders",
                "config": { "materialized": "table", "contract": { "enforced": true } },
                "columns": {
                    "id": { "name": "id", "data_type": "bigint", "constraints": [{ "type": "not_null" }, { "type": "unique" }] },
                    "status": { "name": "status", "data_type": "text" }
                }
            },
            "test.shop.accepted_values_fct_orders_status": {
                "unique_id": "test.shop.accepted_values_fct_orders_status",
                "resource_type": "test",
                "package_name": "shop",
                "name": "accepted_values_fct_orders_status",
                "schema": "public",
                "alias": "accepted_values_fct_orders_status",
                "attached_node": "model.shop.fct_orders",
                "column_name": "status",
                "test_metadata": {
                    "name": "accepted_values",
                    "kwargs": { "values": ["paid", "refunded"] }
                },
                "depends_on": { "nodes": ["model.shop.fct_orders"] }
            }
        }
    });

    let boundary = "----CalmaPgManifestBoundary";
    let mut body = Vec::new();
    write!(
        body,
        "--{boundary}\r\nContent-Disposition: form-data; name=\"manifest\"; filename=\"manifest.json\"\r\nContent-Type: application/json\r\n\r\n"
    )
    .unwrap();
    body.extend_from_slice(manifest.to_string().as_bytes());
    write!(body, "\r\n--{boundary}--\r\n").unwrap();
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/dbt-projects/{proj_id}/artifacts"))
        .header(header::COOKIE, &admin)
        .header(header::ORIGIN, ORIGIN)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_str(&format!("multipart/form-data; boundary={boundary}")).unwrap(),
        )
        .body(Body::from(body))
        .unwrap();
    let imp_resp = router.clone().oneshot(req).await.unwrap();
    assert_eq!(imp_resp.status(), StatusCode::OK);

    let (st, _, chk) = json_req(
        &router,
        "POST",
        "/api/v1/contracts/check",
        Some(&admin),
        Some(json!({
            "targetType": "dbt_model",
            "targetId": format!("{proj_id}:model.shop.fct_orders")
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(chk["passed"], true);
    assert_eq!(chk["rowCountChecked"], 2);
}

fn build_zip_bundle(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (path, data) in entries {
            writer.start_file(*path, opts).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }
    buf.into_inner()
}

async fn upload_bundle_zip(router: &Router, proj_id: &str, cookie: &str, zip_bytes: &[u8]) {
    let boundary = "----CalmaM2BundleBoundary";
    let mut body = Vec::new();
    write!(
        body,
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"project.zip\"\r\nContent-Type: application/zip\r\n\r\n"
    )
    .unwrap();
    body.extend_from_slice(zip_bytes);
    write!(body, "\r\n--{boundary}--\r\n").unwrap();
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/dbt-projects/{proj_id}/bundle"))
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, ORIGIN)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_str(&format!("multipart/form-data; boundary={boundary}")).unwrap(),
        )
        .body(Body::from(body))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

async fn build_test_router_with_worker() -> (
    TempDir,
    Router,
    tokio::sync::watch::Sender<bool>,
    tokio::task::JoinHandle<()>,
) {
    let dir = TempDir::new().unwrap();
    let store = SqliteStore::connect(&dir.path().join("calma.db"))
        .await
        .unwrap();
    let mut env = HashMap::new();
    env.insert("CALMA_ENV".to_string(), "development".to_string());
    env.insert(
        "CALMA_DATA_DIR".to_string(),
        dir.path().display().to_string(),
    );
    env.insert("CALMA_MASTER_KEY".to_string(), MASTER_KEY_HEX.to_string());
    env.insert("CALMA_PORT".to_string(), "8080".to_string());
    env.insert(
        "CALMA_BOOTSTRAP_TOKEN".to_string(),
        BOOTSTRAP_TOKEN.to_string(),
    );
    if let Ok(py) = std::env::var("CALMA_PYTHON") {
        if !py.trim().is_empty() {
            env.insert("CALMA_PYTHON".to_string(), py);
        }
    }
    let config = AppConfig::from_env_map(&env).unwrap();
    let cipher = SecretCipher::from_key_bytes(config.master_key);
    let worker = calma_dbt::DbtWorker::new(
        std::sync::Arc::new(store.clone()),
        config.clone(),
        std::sync::Arc::new(SecretCipher::from_key_bytes(config.master_key)),
        calma_dbt::DbtWorkerConfig {
            worker_id: "ci-dbt-worker".into(),
            poll_interval: std::time::Duration::from_millis(100),
            heartbeat_interval: std::time::Duration::from_secs(5),
            stale_threshold: std::time::Duration::from_secs(30),
        },
    );
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let worker_handle = tokio::spawn(async move {
        let _ = worker.run(shutdown_rx).await;
    });

    let state = AppState::new(
        config,
        store,
        cipher,
        LoginRateLimiter::new(5, 900),
        Some(hash_bootstrap_token(BOOTSTRAP_TOKEN)),
    );
    (dir, build_api_router(state), shutdown_tx, worker_handle)
}

async fn wait_for_run_terminal(router: &Router, run_id: &str, cookie: &str) -> Value {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(180);
    loop {
        let (st, _, detail) = json_req(
            router,
            "GET",
            &format!("/api/v1/dbt-runs/{run_id}"),
            Some(cookie),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let status = detail["status"].as_str().unwrap_or("");
        if matches!(status, "success" | "failed" | "cancelled") {
            return detail;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for dbt run {run_id}, last state: {detail}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

#[tokio::test]
#[ignore = "requires Docker (Postgres 16 + ClickHouse 24.8) and dbt-core runtime"]
async fn ac_03_and_ac_04_real_dbt_postgres_and_clickhouse_build_with_secret_isolation() {
    let pg_secret = "SuperS3cretDbtPass!99";
    std::env::set_var("CALMA_MASTER_KEY", MASTER_KEY_HEX);
    std::env::set_var("CALMA_BOOTSTRAP_TOKEN", BOOTSTRAP_TOKEN);

    let pg_container = GenericImage::new("postgres", "16-alpine")
        .with_exposed_port(5432.tcp())
        .with_wait_for(WaitFor::message_on_stderr(
            "database system is ready to accept connections",
        ))
        .with_env_var("POSTGRES_USER", "postgres")
        .with_env_var("POSTGRES_PASSWORD", pg_secret)
        .with_env_var("POSTGRES_DB", "analytics")
        .start()
        .await
        .expect("start postgres:16-alpine");
    let pg_port = pg_container.get_host_port_ipv4(5432).await.unwrap();

    // Seed public.raw_orders in Postgres 16
    let mut pool_opt = None;
    for _ in 0..30 {
        if let Ok(p) = PgPoolOptions::new()
            .max_connections(2)
            .connect(&format!(
                "postgres://postgres:{pg_secret}@127.0.0.1:{pg_port}/analytics"
            ))
            .await
        {
            pool_opt = Some(p);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    let pool = pool_opt.expect("connect postgres");
    sqlx::query(
        "CREATE TABLE public.raw_orders (id BIGINT PRIMARY KEY, order_day DATE NOT NULL, amount BIGINT NOT NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO public.raw_orders (id, order_day, amount) VALUES \
         (1, '2026-12-01', 100), (2, '2026-12-01', 250), (3, '2026-12-02', 400)",
    )
    .execute(&pool)
    .await
    .unwrap();

    // Start ClickHouse 24.8 and seed analytics.raw_orders
    let ch_container = ClickHouse::default()
        .with_tag("24.8")
        .with_env_var("CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT", "1")
        .start()
        .await
        .expect("start clickhouse:24.8");
    let ch_port = ch_container.get_host_port_ipv4(8123).await.unwrap();
    let http = reqwest::Client::new();
    let ch_url = format!("http://127.0.0.1:{ch_port}/");
    for _ in 0..30 {
        if http
            .post(&ch_url)
            .body("SELECT 1")
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
    for ddl in [
        "CREATE DATABASE IF NOT EXISTS analytics",
        "CREATE TABLE analytics.raw_orders (id Int64, order_day Date, amount Int64) ENGINE = MergeTree() ORDER BY id",
        "INSERT INTO analytics.raw_orders VALUES (1, '2026-12-01', 100), (2, '2026-12-01', 250), (3, '2026-12-02', 400)",
    ] {
        let r = http.post(&ch_url).body(ddl).send().await.unwrap();
        assert!(r.status().is_success(), "CH DDL failed: {}", r.text().await.unwrap());
    }

    let (dir, router, shutdown_tx, worker_handle) = build_test_router_with_worker().await;
    let admin = bootstrap_admin_cookie(&router).await;

    // 1. Register Postgres connector & dbt project
    let (st, _, pg_conn) = json_req(
        &router,
        "POST",
        "/api/v1/connectors",
        Some(&admin),
        Some(json!({
            "name": "pg-dbt-ci",
            "type": "postgres",
            "host": "127.0.0.1",
            "port": pg_port,
            "database": "analytics",
            "username": "postgres",
            "password": pg_secret
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{pg_conn}");
    let pg_conn_id = pg_conn["id"].as_str().unwrap().to_string();
    let (st, _, tested) = json_req(
        &router,
        "POST",
        &format!("/api/v1/connectors/{pg_conn_id}/test"),
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{tested}");
    assert_eq!(tested["success"], true, "{tested}");

    let (st, _, pg_proj) = json_req(
        &router,
        "POST",
        "/api/v1/dbt-projects",
        Some(&admin),
        Some(json!({
            "name": "PG M2 Build",
            "sourceMode": "managed_bundle",
            "targetConnectorId": pg_conn_id,
            "targetSchema": "public"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{pg_proj}");
    let pg_proj_id = pg_proj["id"].as_str().unwrap().to_string();

    let pg_bundle = build_zip_bundle(&[
        (
            "dbt_project.yml",
            b"name: 'pg_shop'\nversion: '1.0.0'\nprofile: 'pg_shop'\nmodel-paths: ['models']\n",
        ),
        (
            "models/stg_orders.sql",
            b"{{ config(materialized='view') }}\nselect id, order_day, amount from public.raw_orders\n",
        ),
        (
            "models/fct_daily_revenue.sql",
            b"{{ config(materialized='table') }}\nselect order_day, sum(amount) as total_amount from {{ ref('stg_orders') }} group by order_day\n",
        ),
        (
            "models/schema.yml",
            b"version: 2\nmodels:\n  - name: fct_daily_revenue\n    columns:\n      - name: order_day\n        tests:\n          - not_null\n          - unique\n",
        ),
    ]);
    upload_bundle_zip(&router, &pg_proj_id, &admin, &pg_bundle).await;

    let (st, _, enq_pg) = json_req(
        &router,
        "POST",
        &format!("/api/v1/dbt-projects/{pg_proj_id}/runs"),
        Some(&admin),
        Some(json!({ "command": "build" })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{enq_pg}");
    let pg_run_id = enq_pg["id"].as_str().unwrap().to_string();
    let pg_done = wait_for_run_terminal(&router, &pg_run_id, &admin).await;
    assert_eq!(
        pg_done["status"], "success",
        "PG dbt build failed: {pg_done}"
    );
    assert!(pg_done["modelsSucceeded"].as_i64().unwrap() >= 2);
    assert!(pg_done["testsPassed"].as_i64().unwrap() >= 2);

    // AC-4: Ephemeral profiles/ dir deleted & secret never appears in logTail, API, or calma.db
    assert!(
        !dir.path()
            .join("dbt")
            .join("runs")
            .join(&pg_run_id)
            .join("profiles")
            .exists(),
        "ephemeral profiles/ dir must be deleted after run"
    );
    assert!(!pg_done.to_string().contains(pg_secret));
    for db_file in ["calma.db", "calma.db-wal"] {
        let p = dir.path().join(db_file);
        if p.is_file() {
            let db_bytes = std::fs::read(&p).unwrap();
            assert!(
                !db_bytes
                    .windows(pg_secret.len())
                    .any(|w| w == pg_secret.as_bytes()),
                "connector password leaked into {db_file}"
            );
        }
    }

    // AC-3: Verify auto-refreshed data_source_tables & live query on fct_daily_revenue
    let (st, _, conn_list) =
        json_req(&router, "GET", "/api/v1/connectors", Some(&admin), None).await;
    assert_eq!(st, StatusCode::OK, "{conn_list}");
    let pg_tables = conn_list
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"].as_str() == Some(pg_conn_id.as_str()))
        .expect("pg connector present in list")["tables"]
        .as_array()
        .unwrap();
    let names: Vec<&str> = pg_tables
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"stg_orders"), "tables={names:?}");
    assert!(names.contains(&"fct_daily_revenue"), "tables={names:?}");

    let (st, _, qres) = json_req(
        &router,
        "POST",
        "/api/v1/query/execute",
        Some(&admin),
        Some(json!({
            "connectorId": pg_conn_id,
            "sql": "SELECT SUM(total_amount) AS grand_total FROM public.fct_daily_revenue"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{qres}");
    assert_eq!(qres["rows"][0][0].to_string().trim_matches('"'), "750");

    // 2. Register ClickHouse connector & dbt project
    let (st, _, ch_conn) = json_req(
        &router,
        "POST",
        "/api/v1/connectors",
        Some(&admin),
        Some(json!({
            "name": "ch-dbt-ci",
            "type": "clickhouse",
            "host": "127.0.0.1",
            "port": ch_port,
            "database": "analytics",
            "username": "default",
            "password": ""
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{ch_conn}");
    let ch_conn_id = ch_conn["id"].as_str().unwrap().to_string();
    let (st, _, tested) = json_req(
        &router,
        "POST",
        &format!("/api/v1/connectors/{ch_conn_id}/test"),
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{tested}");
    assert_eq!(tested["success"], true, "{tested}");

    let (st, _, ch_proj) = json_req(
        &router,
        "POST",
        "/api/v1/dbt-projects",
        Some(&admin),
        Some(json!({
            "name": "CH M2 Build",
            "sourceMode": "managed_bundle",
            "targetConnectorId": ch_conn_id,
            "targetSchema": "analytics"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{ch_proj}");
    let ch_proj_id = ch_proj["id"].as_str().unwrap().to_string();

    let ch_bundle = build_zip_bundle(&[
        (
            "dbt_project.yml",
            b"name: 'ch_shop'\nversion: '1.0.0'\nprofile: 'ch_shop'\nmodel-paths: ['models']\n",
        ),
        (
            "models/stg_orders.sql",
            b"{{ config(materialized='view') }}\nselect id, order_day, amount from analytics.raw_orders\n",
        ),
        (
            "models/fct_daily_revenue.sql",
            b"{{ config(materialized='table', order_by='order_day') }}\nselect order_day, sum(amount) as total_amount from {{ ref('stg_orders') }} group by order_day\n",
        ),
        (
            "models/schema.yml",
            b"version: 2\nmodels:\n  - name: fct_daily_revenue\n    columns:\n      - name: order_day\n        tests:\n          - not_null\n          - unique\n",
        ),
    ]);
    upload_bundle_zip(&router, &ch_proj_id, &admin, &ch_bundle).await;

    let (st, _, enq_ch) = json_req(
        &router,
        "POST",
        &format!("/api/v1/dbt-projects/{ch_proj_id}/runs"),
        Some(&admin),
        Some(json!({ "command": "build" })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{enq_ch}");
    let ch_run_id = enq_ch["id"].as_str().unwrap().to_string();
    let ch_done = wait_for_run_terminal(&router, &ch_run_id, &admin).await;
    assert_eq!(
        ch_done["status"], "success",
        "CH dbt build failed: {ch_done}"
    );

    let (st, _, conn_list_ch) =
        json_req(&router, "GET", "/api/v1/connectors", Some(&admin), None).await;
    assert_eq!(st, StatusCode::OK, "{conn_list_ch}");
    let ch_tables = conn_list_ch
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"].as_str() == Some(ch_conn_id.as_str()))
        .expect("ch connector present in list")["tables"]
        .as_array()
        .unwrap();
    let ch_names: Vec<&str> = ch_tables
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(ch_names.contains(&"stg_orders"), "ch_tables={ch_names:?}");
    assert!(
        ch_names.contains(&"fct_daily_revenue"),
        "ch_tables={ch_names:?}"
    );

    let (st, _, ch_q) = json_req(
        &router,
        "POST",
        "/api/v1/query/execute",
        Some(&admin),
        Some(json!({
            "connectorId": ch_conn_id,
            "sql": "SELECT sum(total_amount) AS grand_total FROM analytics.fct_daily_revenue"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{ch_q}");
    assert_eq!(ch_q["rows"][0][0].to_string().trim_matches('"'), "750");

    let _ = shutdown_tx.send(true);
    let _ = worker_handle.await;
}

#[tokio::test]
#[ignore = "requires Docker (Postgres 16) and dbt-core runtime"]
async fn ac_07_and_ec_04_real_dbt_postgres_timeout_and_failing_test_artifacts() {
    let pg_container = GenericImage::new("postgres", "16-alpine")
        .with_exposed_port(5432.tcp())
        .with_wait_for(WaitFor::message_on_stderr(
            "database system is ready to accept connections",
        ))
        .with_env_var("POSTGRES_USER", "postgres")
        .with_env_var("POSTGRES_PASSWORD", "postgres")
        .with_env_var("POSTGRES_DB", "analytics")
        .start()
        .await
        .expect("start postgres:16-alpine");
    let pg_port = pg_container.get_host_port_ipv4(5432).await.unwrap();

    let (_dir, router, shutdown_tx, worker_handle) = build_test_router_with_worker().await;
    let admin = bootstrap_admin_cookie(&router).await;

    let (st, _, pg_conn) = json_req(
        &router,
        "POST",
        "/api/v1/connectors",
        Some(&admin),
        Some(json!({
            "name": "pg-timeout-ci",
            "type": "postgres",
            "host": "127.0.0.1",
            "port": pg_port,
            "database": "analytics",
            "username": "postgres",
            "password": "postgres"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let conn_id = pg_conn["id"].as_str().unwrap().to_string();

    let (st, _, proj) = json_req(
        &router,
        "POST",
        "/api/v1/dbt-projects",
        Some(&admin),
        Some(json!({
            "name": "PG Edge Cases",
            "sourceMode": "managed_bundle",
            "targetConnectorId": conn_id,
            "targetSchema": "public"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let proj_id = proj["id"].as_str().unwrap().to_string();

    let bundle = build_zip_bundle(&[
        (
            "dbt_project.yml",
            b"name: 'edge_shop'\nversion: '1.0.0'\nprofile: 'edge_shop'\nmodel-paths: ['models']\n",
        ),
        (
            "models/slow_model.sql",
            b"{{ config(materialized='table') }}\nselect 1 as slept from pg_sleep(60)\n",
        ),
        (
            "models/null_model.sql",
            b"{{ config(materialized='table') }}\nselect cast(null as bigint) as id\n",
        ),
        (
            "models/schema.yml",
            b"version: 2\nmodels:\n  - name: null_model\n    columns:\n      - name: id\n        tests:\n          - not_null\n",
        ),
    ]);
    upload_bundle_zip(&router, &proj_id, &admin, &bundle).await;

    // 1. AC-7: Timeout kills pg_sleep(60) within 3 seconds
    let (st, _, enq_to) = json_req(
        &router,
        "POST",
        &format!("/api/v1/dbt-projects/{proj_id}/runs"),
        Some(&admin),
        Some(json!({ "command": "run", "select": "slow_model", "timeoutSecs": 3 })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let to_id = enq_to["id"].as_str().unwrap().to_string();
    let to_done = wait_for_run_terminal(&router, &to_id, &admin).await;
    assert_eq!(to_done["status"], "failed");
    assert!(
        to_done["errorSummary"]
            .as_str()
            .unwrap_or("")
            .contains("DBT_RUN_TIMEOUT"),
        "expected DBT_RUN_TIMEOUT, got: {to_done}"
    );

    // 2. EC-4: dbt build on null_model fails test, but STILL parses & persists manifest + run_results
    let (st, _, enq_fail) = json_req(
        &router,
        "POST",
        &format!("/api/v1/dbt-projects/{proj_id}/runs"),
        Some(&admin),
        Some(json!({ "command": "build", "select": "null_model" })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let fail_id = enq_fail["id"].as_str().unwrap().to_string();
    let fail_done = wait_for_run_terminal(&router, &fail_id, &admin).await;
    assert_eq!(
        fail_done["status"], "failed",
        "expected test fail: {fail_done}"
    );
    assert!(fail_done["modelsSucceeded"].as_i64().unwrap() >= 1);
    assert!(fail_done["testsFailed"].as_i64().unwrap() >= 1);
    assert!(!fail_done["nodeResults"].as_array().unwrap().is_empty());

    let (st, _, nodes) = json_req(
        &router,
        "GET",
        &format!("/api/v1/dbt-projects/{proj_id}/nodes"),
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!nodes["nodes"].as_array().unwrap().is_empty());

    let _ = shutdown_tx.send(true);
    let _ = worker_handle.await;
}

/// Spec 03 AC-3 / NFR-1: a schedule with the real clock runs two syncs from
/// PostgreSQL to ClickHouse and then `dbt build` on both target tables.
#[tokio::test]
#[ignore = "requires Docker (Postgres 16 + ClickHouse 24.8) and dbt-core runtime"]
async fn spec03_ac_03_schedule_runs_syncs_and_then_dbt() {
    let secret = "SchedulePgPass!7";
    let pg = GenericImage::new("postgres", "16-alpine")
        .with_exposed_port(5432.tcp())
        .with_wait_for(WaitFor::message_on_stderr(
            "database system is ready to accept connections",
        ))
        .with_env_var("POSTGRES_USER", "postgres")
        .with_env_var("POSTGRES_PASSWORD", secret)
        .with_env_var("POSTGRES_DB", "shop")
        .start()
        .await
        .expect("start postgres:16-alpine");
    let pg_port = pg.get_host_port_ipv4(5432).await.unwrap();
    let dsn = format!("postgres://postgres:{secret}@127.0.0.1:{pg_port}/shop");
    let mut pool = None;
    for _ in 0..40 {
        if let Ok(p) = PgPoolOptions::new().max_connections(2).connect(&dsn).await {
            pool = Some(p);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    let pool = pool.expect("connect postgres");
    sqlx::raw_sql(
        "CREATE TABLE customers (id BIGINT PRIMARY KEY, city TEXT NOT NULL);
         CREATE TABLE orders (id BIGINT PRIMARY KEY, customer_id BIGINT NOT NULL, amount BIGINT NOT NULL);
         INSERT INTO customers VALUES (1, 'Jakarta'), (2, 'Bandung');
         INSERT INTO orders VALUES (1, 1, 100), (2, 1, 250), (3, 2, 400);",
    )
    .execute(&pool)
    .await
    .unwrap();

    let ch = ClickHouse::default()
        .with_tag("24.8")
        .with_env_var("CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT", "1")
        .start()
        .await
        .expect("start clickhouse:24.8");
    let ch_port = ch.get_host_port_ipv4(8123).await.unwrap();
    let ch_url = format!("http://127.0.0.1:{ch_port}/");
    let http = reqwest::Client::new();
    let mut created = false;
    for _ in 0..40 {
        created = http
            .post(&ch_url)
            .body("CREATE DATABASE IF NOT EXISTS analytics")
            .send()
            .await
            .is_ok_and(|r| r.status().is_success());
        if created {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
    assert!(created, "ClickHouse must create the target database");

    let (dir, router, shutdown_tx, dbt_worker) = build_test_router_with_worker().await;
    let store = std::sync::Arc::new(
        SqliteStore::connect(&dir.path().join("calma.db"))
            .await
            .unwrap(),
    );
    let mut key = [0; 32];
    hex::decode_to_slice(MASTER_KEY_HEX, &mut key).unwrap();
    let sync_worker = calma_sync::SyncWorker::new(
        store.clone(),
        std::sync::Arc::new(SecretCipher::from_key_bytes(key)),
        None,
        calma_sync::WorkerConfig::default(),
    );
    let (sync_stop, scheduler_stop) = (shutdown_tx.subscribe(), shutdown_tx.subscribe());
    let sync_worker = tokio::spawn(async move { sync_worker.run(sync_stop).await });
    let scheduler = calma_scheduler::Scheduler::new(store.clone());
    let scheduler = tokio::spawn(scheduler.run(scheduler_stop));

    let admin = bootstrap_admin_cookie(&router).await;
    let post = |uri: &'static str, body: Value| {
        let (router, admin) = (router.clone(), admin.clone());
        async move {
            let (st, _, body) = json_req(&router, "POST", uri, Some(&admin), Some(body)).await;
            assert!(st.is_success(), "{uri}: {st} {body}");
            body["id"].as_str().unwrap().to_string()
        }
    };
    let source = post(
        "/api/v1/connectors",
        json!({
            "name": "shop", "type": "postgres", "host": "127.0.0.1", "port": pg_port,
            "database": "shop", "username": "postgres", "password": secret,
        }),
    )
    .await;
    let target = post(
        "/api/v1/connectors",
        json!({
            "name": "warehouse", "type": "clickhouse", "host": "127.0.0.1", "port": ch_port,
            "database": "analytics", "username": "default", "password": "",
        }),
    )
    .await;
    let mut pipelines = Vec::new();
    for table in ["customers", "orders"] {
        pipelines.push(
            post(
                "/api/v1/sync-pipelines",
                json!({
                    "name": table, "sourceConnectorId": source, "sourceSchema": "public",
                    "sourceTable": table, "targetConnectorId": target,
                    "targetDatabase": "analytics", "targetTable": table, "primaryKey": ["id"],
                    "mode": "full_snapshot", "schemaPolicy": "pause_and_warn",
                }),
            )
            .await,
        );
    }
    let project = post(
        "/api/v1/dbt-projects",
        json!({
            "name": "shop", "sourceMode": "managed_bundle", "targetConnectorId": target,
            "targetSchema": "analytics",
        }),
    )
    .await;
    let bundle = build_zip_bundle(&[
        (
            "dbt_project.yml",
            b"name: 'shop'\nversion: '1.0.0'\nprofile: 'shop'\nmodel-paths: ['models']\n",
        ),
        (
            "models/revenue_by_city.sql",
            b"{{ config(materialized='table', order_by='city') }}\nselect c.city as city, sum(o.amount) as revenue from analytics.orders o join analytics.customers c on c.id = o.customer_id group by c.city\n",
        ),
    ]);
    upload_bundle_zip(&router, &project, &admin, &bundle).await;
    let schedule = post(
        "/api/v1/schedules",
        json!({
            "name": "every minute", "cron": "* * * * *", "timezone": "Asia/Jakarta",
            "syncPipelineIds": pipelines,
            "dbt": { "projectId": project, "command": "build" },
        }),
    )
    .await;

    let fires_uri = format!("/api/v1/activity/fires?scheduleId={schedule}");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(300);
    let fire = loop {
        let (_, _, page) = json_req(&router, "GET", &fires_uri, Some(&admin), None).await;
        // The oldest fire. A slow run makes the next minute an overlap.
        if let Some(fire) = page["items"].as_array().unwrap().last() {
            if fire["status"] != "open" {
                break fire.clone();
            }
        }
        assert!(tokio::time::Instant::now() < deadline, "no result: {page}");
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    };
    assert_eq!(fire["status"], "success", "{fire}");
    assert_eq!(fire["trigger"], "cron");
    let kinds: Vec<_> = fire["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|run| run["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["sync", "sync", "dbt"], "{fire}");

    let (_, _, runs) = json_req(&router, "GET", "/api/v1/activity/runs", Some(&admin), None).await;
    let runs: Vec<_> = runs["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|run| run["schedule"]["fireId"] == fire["id"])
        .collect();
    assert_eq!(runs.len(), 3);
    let time = |value: &Value| value.as_str().unwrap().parse::<jiff::Timestamp>().unwrap();
    let dbt = runs.iter().find(|run| run["kind"] == "dbt").unwrap();
    for run in &runs {
        assert_eq!(run["startedBy"]["name"], "Admin", "{run}");
        if run["kind"] == "sync" {
            assert!(time(&run["finishedAt"]) <= time(&dbt["createdAt"]), "{run}");
            let delay = time(&run["createdAt"]).duration_since(time(&fire["scheduledFor"]));
            assert!(delay.as_secs() < 10, "NFR-1: {delay:?}");
        }
    }
    let revenue = http
        .post(&ch_url)
        .body("SELECT city, revenue FROM analytics.revenue_by_city ORDER BY city FORMAT CSV")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(revenue, "\"Bandung\",400\n\"Jakarta\",350\n");

    shutdown_tx.send(true).unwrap();
    scheduler.await.unwrap();
    sync_worker.await.unwrap().unwrap();
    dbt_worker.await.unwrap();
}
