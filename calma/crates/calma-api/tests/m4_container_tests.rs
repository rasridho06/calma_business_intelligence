//! Real-container end-to-end Acceptance Criteria tests for Milestone M4
//! (`FR-10a.5`, `FR-11`, `FR-14`, `FR-15`, `FR-17`, `FR-18`,
//!  `AC-4`, `AC-10`, `AC-12`, `AC-13`, `AC-15`, `NFR-9`).
//!
//! Uses the exact pinned server images from `calma/ci/versions.toml`:
//! - `postgres:16-alpine`
//! - `clickhouse/clickhouse-server:24.8`
//!
//! Zero mocks (`NFR-9`). Marked `#[ignore]` so `cargo test --workspace` stays
//! green on developer machines without Docker; executed in CI by the
//! `container-tests` job via:
//! `cargo test -p calma-api --test m4_container_tests -- --ignored --nocapture --test-threads=1`

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, HeaderValue, Request, StatusCode};
use axum::Router;
use calma_api::{build_api_router, hash_bootstrap_token, AppState};
use calma_auth::LoginRateLimiter;
use calma_core::{AppConfig, SecretCipher};
use calma_store::{SqliteStore, SyncRepo, SyncRunStatus};
use calma_sync::SyncExecutor;
use serde_json::{json, Value};
use sqlx::{Connection, PgConnection};
use tempfile::TempDir;
use testcontainers::runners::AsyncRunner;
use testcontainers::{ContainerAsync, ImageExt};
use testcontainers_modules::{clickhouse::ClickHouse, postgres::Postgres};
use tower::ServiceExt;

const BOOTSTRAP_TOKEN: &str = "m4-container-bootstrap-token";
const MASTER_KEY_HEX: &str = "11223344556677889900aabbccddeeff11223344556677889900aabbccddeeff";
const ORIGIN: &str = "http://localhost:8080";

const PG_USER: &str = "calma";
const PG_PASS: &str = "pg-m4-secret-2026";
const PG_DB: &str = "calma_m4_test";
const CH_USER: &str = "calma";
const CH_PASS: &str = "ch-m4-secret-2026";
const CH_DB: &str = "analytics";

struct TestEnv {
    _pg_container: ContainerAsync<Postgres>,
    _ch_container: ContainerAsync<ClickHouse>,
    _dir: TempDir,
    pg_host: String,
    pg_port: u16,
    ch_host: String,
    ch_port: u16,
    pg_dsn: String,
    ch_base_url: String,
    http: reqwest::Client,
    state: AppState,
    router: Router,
}

struct TestResponse {
    status: StatusCode,
    body: Vec<u8>,
    headers: axum::http::HeaderMap,
}

impl TestResponse {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|err| {
            panic!(
                "response body must be JSON ({err}): {}",
                String::from_utf8_lossy(&self.body)
            )
        })
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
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
    let db_path = dir.path().join("calma.db");
    let store = SqliteStore::connect(&db_path)
        .await
        .expect("sqlite store must open");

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

    let config = AppConfig::from_env_map(&env).expect("test config must be valid");
    let cipher = SecretCipher::from_key_bytes(config.master_key);
    let limiter = LoginRateLimiter::new(5, 900);
    let state = AppState::new(
        config,
        store,
        cipher,
        limiter,
        Some(hash_bootstrap_token(BOOTSTRAP_TOKEN)),
    );
    let router = build_api_router(state.clone());

    TestEnv {
        _pg_container: pg_container,
        _ch_container: ch_container,
        _dir: dir,
        pg_host,
        pg_port,
        ch_host,
        ch_port,
        pg_dsn,
        ch_base_url,
        http,
        state,
        router,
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

    async fn send(&self, request: Request<Body>) -> TestResponse {
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("router must answer");
        let status = response.status();
        let headers = response.headers().clone();
        let body = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .expect("body must be readable")
            .to_vec();
        TestResponse {
            status,
            body,
            headers,
        }
    }

    async fn bootstrap_admin(&self, email: &str, password: &str) {
        let res = self
            .send(json_req(
                "POST",
                "/api/v1/auth/bootstrap",
                json!({
                    "email": email,
                    "name": "Admin",
                    "password": password,
                    "bootstrapToken": BOOTSTRAP_TOKEN,
                }),
            ))
            .await;
        assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
    }

    async fn login(&self, email: &str, password: &str) -> String {
        let res = self
            .send(json_req(
                "POST",
                "/api/v1/auth/login",
                json!({ "email": email, "password": password }),
            ))
            .await;
        assert_eq!(res.status, StatusCode::OK, "{}", res.text());
        res.headers
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(|s| s.split(';').next().map(str::to_string))
            .expect("login must set session cookie")
    }

    async fn create_user(&self, admin_cookie: &str, email: &str, role: &str, password: &str) {
        let res = self
            .send(authed_json(
                "POST",
                "/api/v1/users",
                admin_cookie,
                json!({
                    "email": email,
                    "name": email,
                    "role": role,
                    "password": password,
                }),
            ))
            .await;
        assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
    }

    async fn commit(&self, cookie: &str, payload: Value) -> TestResponse {
        self.send(authed_json("POST", "/api/v1/commits", cookie, payload))
            .await
    }

    async fn workspace_asset(&self, cookie: &str, key: &str, asset_id: &str) -> Value {
        let res = self.send(authed_get("/api/v1/workspace", cookie)).await;
        assert_eq!(res.status, StatusCode::OK, "{}", res.text());
        res.json()[key]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == asset_id)
            .cloned()
            .unwrap_or_else(|| panic!("asset {key}/{asset_id} not found in workspace"))
    }
}

fn json_req(method: &str, uri: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap()
}

fn authed_json(method: &str, uri: &str, cookie: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, HeaderValue::from_str(cookie).unwrap())
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap()
}

fn authed_get(uri: &str, cookie: &str) -> Request<Body> {
    Request::builder()
        .method("GET")
        .uri(uri)
        .header(header::COOKIE, HeaderValue::from_str(cookie).unwrap())
        .body(Body::empty())
        .unwrap()
}

fn authed_empty_post(uri: &str, cookie: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, HeaderValue::from_str(cookie).unwrap())
        .body(Body::empty())
        .unwrap()
}

fn as_f64(value: &Value) -> f64 {
    match value {
        Value::Number(n) => n.as_f64().expect("finite JSON number"),
        Value::String(s) => s
            .parse::<f64>()
            .unwrap_or_else(|e| panic!("expected numeric string, got {s:?}: {e}")),
        other => panic!("expected numeric value, got {other:?}"),
    }
}

fn col_index(response: &Value, name: &str) -> usize {
    response["columns"]
        .as_array()
        .expect("columns array")
        .iter()
        .position(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("column {name:?} missing from {response}"))
}

fn sum_column(response: &Value, name: &str) -> f64 {
    let idx = col_index(response, name);
    response["rows"]
        .as_array()
        .expect("rows array")
        .iter()
        .map(|row| as_f64(&row[idx]))
        .sum()
}

#[tokio::test]
#[ignore = "requires Docker engine; executed by the CI container-tests job"]
async fn m4_real_pg16_and_ch24_8_vertical_slice_ac4_ac10_ac12_ac13_ac15() {
    let env = setup_env().await;
    let mut pg = env.pg_connect().await;

    // 1. Seed PostgreSQL `public.orders` exercising DATE, TIMESTAMPTZ, NUMERIC(12,2),
    //    UUID, BOOL, and TEXT columns.
    sqlx::query(
        "CREATE TABLE public.orders (
            id INT PRIMARY KEY,
            amount NUMERIC(12, 2) NOT NULL,
            net_amount NUMERIC(12, 2) NOT NULL,
            region TEXT NOT NULL,
            status TEXT NOT NULL,
            is_priority BOOL NOT NULL,
            ext_id UUID NOT NULL,
            order_date DATE NOT NULL,
            ordered_at TIMESTAMPTZ NOT NULL,
            updated_at TIMESTAMPTZ NOT NULL
         )",
    )
    .execute(&mut pg)
    .await
    .expect("create public.orders");

    sqlx::query(
        "INSERT INTO public.orders
            (id, amount, net_amount, region, status, is_priority, ext_id, order_date, ordered_at, updated_at)
         VALUES
            (1, 100.00, 80.00, 'APAC', 'paid',     true,  '11111111-2222-3333-4444-555555555555'::uuid, DATE '2026-12-01', TIMESTAMPTZ '2026-12-01T10:00:00Z', TIMESTAMPTZ '2026-12-01T10:00:00Z'),
            (2,  50.00, 40.00, 'EMEA', 'paid',     false, '22222222-2222-3333-4444-555555555555'::uuid, DATE '2026-12-01', TIMESTAMPTZ '2026-12-01T12:00:00Z', TIMESTAMPTZ '2026-12-01T12:00:00Z'),
            (3,  25.00, 20.00, 'APAC', 'refunded', true,  '33333333-2222-3333-4444-555555555555'::uuid, DATE '2026-12-02', TIMESTAMPTZ '2026-12-02T09:00:00Z', TIMESTAMPTZ '2026-12-02T09:00:00Z'),
            (4,  75.00, 60.00, 'AMER', 'paid',     false, '44444444-2222-3333-4444-555555555555'::uuid, DATE '2026-12-03', TIMESTAMPTZ '2026-12-03T15:00:00Z', TIMESTAMPTZ '2026-12-03T15:00:00Z')",
    )
    .execute(&mut pg)
    .await
    .expect("seed public.orders");

    // Seed native ClickHouse table to exercise HTTP `param_calma_pN` decoding
    // across Date, DateTime, DateTime64(6), Bool, UUID, and special-char String.
    env.ch_exec(
        "CREATE TABLE analytics.ch_typed_probe (
            id Int32,
            event_date Date,
            event_dt DateTime('UTC'),
            event_dt64 DateTime64(6, 'UTC'),
            is_active Bool,
            trace_id UUID,
            label String,
            amount Decimal(12, 2)
         ) ENGINE = MergeTree ORDER BY id",
    )
    .await;
    env.ch_exec(
        "INSERT INTO analytics.ch_typed_probe VALUES
            (1, '2026-12-01', '2026-12-01 10:00:00', '2026-12-01 10:00:00.123456', true,  'aaaaaaaa-bbbb-4ccc-8ddd-111111111111', 'O\\'Brien\\\\path\\nline2', 42.50),
            (2, '2026-12-02', '2026-12-02 12:00:00', '2026-12-02 12:00:00.654321', false, 'aaaaaaaa-bbbb-4ccc-8ddd-222222222222', 'plain', 10.00)",
    )
    .await;

    // Bootstrap users.
    env.bootstrap_admin("admin@calma.test", "StrongPass!123")
        .await;
    let admin_cookie = env.login("admin@calma.test", "StrongPass!123").await;
    env.create_user(
        &admin_cookie,
        "editor@calma.test",
        "editor",
        "EditorPass!123",
    )
    .await;
    env.create_user(
        &admin_cookie,
        "viewer@calma.test",
        "viewer",
        "ViewerPass!123",
    )
    .await;
    let editor_cookie = env.login("editor@calma.test", "EditorPass!123").await;
    let viewer_cookie = env.login("viewer@calma.test", "ViewerPass!123").await;

    // Create & test both PG and CH connectors via the API.
    let pg_conn_res = env
        .send(authed_json(
            "POST",
            "/api/v1/connectors",
            &editor_cookie,
            json!({
                "name": "Live PG16",
                "type": "postgres",
                "host": env.pg_host,
                "port": env.pg_port,
                "database": PG_DB,
                "schema": "public",
                "username": PG_USER,
                "password": PG_PASS,
                "tls": false,
            }),
        ))
        .await;
    assert_eq!(
        pg_conn_res.status,
        StatusCode::CREATED,
        "{}",
        pg_conn_res.text()
    );
    let pg_conn_id = pg_conn_res.json()["id"].as_str().unwrap().to_string();

    let ch_conn_res = env
        .send(authed_json(
            "POST",
            "/api/v1/connectors",
            &editor_cookie,
            json!({
                "name": "Live CH24.8",
                "type": "clickhouse",
                "host": env.ch_host,
                "port": env.ch_port,
                "database": CH_DB,
                "username": CH_USER,
                "password": CH_PASS,
                "tls": false,
            }),
        ))
        .await;
    assert_eq!(
        ch_conn_res.status,
        StatusCode::CREATED,
        "{}",
        ch_conn_res.text()
    );
    let ch_conn_id = ch_conn_res.json()["id"].as_str().unwrap().to_string();

    for (label, cid) in [("pg", &pg_conn_id), ("ch", &ch_conn_id)] {
        let test_res = env
            .send(authed_empty_post(
                &format!("/api/v1/connectors/{cid}/test"),
                &editor_cookie,
            ))
            .await;
        assert_eq!(
            test_res.status,
            StatusCode::OK,
            "{label}: {}",
            test_res.text()
        );
        assert_eq!(
            test_res.json()["success"],
            true,
            "{label}: {}",
            test_res.text()
        );
        assert_eq!(
            test_res.json()["status"],
            "connected",
            "{label}: {}",
            test_res.text()
        );
    }

    // Create & run incremental PG -> CH sync pipeline creating `analytics.raw_orders`
    // (`ReplacingMergeTree`).
    let pipe_res = env
        .send(authed_json(
            "POST",
            "/api/v1/sync-pipelines",
            &editor_cookie,
            json!({
                "name": "Orders PG to CH",
                "sourceConnectorId": pg_conn_id,
                "sourceSchema": "public",
                "sourceTable": "orders",
                "targetConnectorId": ch_conn_id,
                "targetDatabase": CH_DB,
                "targetTable": "raw_orders",
                "primaryKey": ["id"],
                "mode": "incremental",
                "cursorColumn": "updated_at",
                "cursorType": "timestamp",
                "schemaPolicy": "pause_and_warn",
                "batchSize": 1000,
                "cursorLookbackSeconds": 0,
            }),
        ))
        .await;
    assert_eq!(pipe_res.status, StatusCode::CREATED, "{}", pipe_res.text());
    let pipe_id = pipe_res.json()["id"].as_str().unwrap().to_string();

    let run_res = env
        .send(authed_empty_post(
            &format!("/api/v1/sync-pipelines/{pipe_id}/run"),
            &editor_cookie,
        ))
        .await;
    assert_eq!(run_res.status, StatusCode::ACCEPTED, "{}", run_res.text());

    let claimed = env
        .state
        .store()
        .claim_next_queued_run("worker-m4", "2026-12-22T00:00:00.000Z")
        .await
        .expect("claim run")
        .expect("queued run present");
    let executor = SyncExecutor::new(
        Arc::new(env.state.store().clone()),
        Arc::new(SecretCipher::from_key_bytes(env.state.config().master_key)),
        None,
    );
    executor
        .execute_run(&claimed)
        .await
        .expect("sync run succeeds");
    let done = env
        .state
        .store()
        .get_sync_run(&claimed.id)
        .await
        .expect("get run")
        .expect("run exists");
    assert_eq!(done.status, SyncRunStatus::Success);
    assert_eq!(done.rows_read, 4);
    assert_eq!(done.rows_written, 4);

    // Re-run CH connector discovery so `analytics.raw_orders` is recorded in `discovered_tables`.
    let ch_rediscover = env
        .send(authed_empty_post(
            &format!("/api/v1/connectors/{ch_conn_id}/test"),
            &editor_cookie,
        ))
        .await;
    assert_eq!(
        ch_rediscover.status,
        StatusCode::OK,
        "{}",
        ch_rediscover.text()
    );
    assert_eq!(ch_rediscover.json()["success"], true);

    // 2. FR-11: ClickHouse Dataset without `FINAL` emits warning; aliased `AS a FINAL`
    //    is rejected by sqlparser 0.63.0; unaliased `FINAL` clears the warning.
    let c0_res = env
        .commit(
            &editor_cookie,
            json!({
                "parentCommitId": null,
                "message": "create raw_orders dataset without FINAL",
                "mutations": [{
                    "assetType": "dataset",
                    "assetId": "ds-ch-orders",
                    "action": "create",
                    "baseBlobHash": null,
                    "payload": {
                        "name": "CH Raw Orders",
                        "connectorId": ch_conn_id,
                        "sql": "SELECT id, amount, net_amount, region, status, order_date, ordered_at FROM analytics.raw_orders",
                    }
                }]
            }),
        )
        .await;
    assert_eq!(c0_res.status, StatusCode::CREATED, "{}", c0_res.text());
    let c0_id = c0_res.json()["id"].as_str().unwrap().to_string();

    let ds_no_final = env
        .workspace_asset(&editor_cookie, "datasets", "ds-ch-orders")
        .await;
    let ds_no_final_hash = ds_no_final["blobHash"].as_str().unwrap().to_string();
    let ws_warnings = ds_no_final["warnings"].as_array().expect("FR-11 warnings");
    assert!(
        ws_warnings
            .iter()
            .any(|w| w.as_str().is_some_and(|s| s.contains("FINAL"))),
        "expected FR-11 missing-FINAL warning, got {ws_warnings:?}"
    );

    let preview_no_final = env
        .send(authed_json(
            "POST",
            "/api/v1/datasets/ds-ch-orders/preview",
            &editor_cookie,
            json!({}),
        ))
        .await;
    assert_eq!(
        preview_no_final.status,
        StatusCode::OK,
        "{}",
        preview_no_final.text()
    );
    assert!(
        preview_no_final.json()["warnings"]
            .as_array()
            .is_some_and(|arr| !arr.is_empty()),
        "preview without FINAL must include FR-11 warning"
    );

    // Caveat verification: `sqlparser 0.63.0` rejects aliased `FROM t AS a FINAL`.
    let aliased_final_res = env
        .commit(
            &editor_cookie,
            json!({
                "parentCommitId": c0_id,
                "message": "attempt aliased FINAL",
                "mutations": [{
                    "assetType": "dataset",
                    "assetId": "ds-ch-orders",
                    "action": "update",
                    "baseBlobHash": ds_no_final_hash,
                    "payload": {
                        "name": "CH Raw Orders",
                        "connectorId": ch_conn_id,
                        "sql": "SELECT id, amount, net_amount, region, status, order_date, ordered_at FROM analytics.raw_orders AS a FINAL",
                    }
                }]
            }),
        )
        .await;
    assert_eq!(
        aliased_final_res.status,
        StatusCode::BAD_REQUEST,
        "{}",
        aliased_final_res.text()
    );
    assert_eq!(
        aliased_final_res.json()["error"]["code"],
        "QUERY_NOT_READ_ONLY",
        "{}",
        aliased_final_res.text()
    );

    // 3. Commit C1: switch `ds-ch-orders` to unaliased `FINAL`, author Metrics
    //    (including ClickHouse `filterSql` -> `sumIf`/`countIf`), Charts,
    //    Dashboards `Sales` and `Ops` sharing `GMV`, direct PG16 dataset, and
    //    native CH typed-probe dataset.
    let c1_res = env
        .commit(
            &editor_cookie,
            json!({
                "parentCommitId": c0_id,
                "message": "C1 baseline BI workspace",
                "mutations": [
                    {
                        "assetType": "dataset",
                        "assetId": "ds-ch-orders",
                        "action": "update",
                        "baseBlobHash": ds_no_final_hash,
                        "payload": {
                            "name": "CH Raw Orders",
                            "connectorId": ch_conn_id,
                            "sql": "SELECT id, amount, net_amount, region, status, order_date, ordered_at FROM analytics.raw_orders FINAL",
                        }
                    },
                    {
                        "assetType": "dataset",
                        "assetId": "ds-pg-orders",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "PG Orders",
                            "connectorId": pg_conn_id,
                            "sql": "SELECT id, amount, net_amount, region, status, is_priority, ext_id, order_date, ordered_at FROM public.orders",
                        }
                    },
                    {
                        "assetType": "dataset",
                        "assetId": "ds-ch-probe",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "CH Typed Probe",
                            "connectorId": ch_conn_id,
                            "sql": "SELECT id, event_date, event_dt, event_dt64, is_active, trace_id, label, amount FROM analytics.ch_typed_probe",
                        }
                    },
                    {
                        "assetType": "metric",
                        "assetId": "m-gmv",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "GMV",
                            "datasetId": "ds-ch-orders",
                            "expression": "SUM(amount)",
                        }
                    },
                    {
                        "assetType": "metric",
                        "assetId": "m-paid-gmv",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Paid GMV",
                            "datasetId": "ds-ch-orders",
                            "expression": "SUM(amount)",
                            "filterSql": "status = 'paid'",
                        }
                    },
                    {
                        "assetType": "metric",
                        "assetId": "m-paid-orders",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Paid Orders",
                            "datasetId": "ds-ch-orders",
                            "expression": "COUNT(*)",
                            "filterSql": "status = 'paid'",
                        }
                    },
                    {
                        "assetType": "metric",
                        "assetId": "m-pg-gmv",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "PG GMV",
                            "datasetId": "ds-pg-orders",
                            "expression": "SUM(amount)",
                        }
                    },
                    {
                        "assetType": "metric",
                        "assetId": "m-probe-amount",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Probe Amount",
                            "datasetId": "ds-ch-probe",
                            "expression": "SUM(amount)",
                        }
                    },
                    {
                        "assetType": "chart",
                        "assetId": "c-ch-sales",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Sales GMV by Day and Region",
                            "datasetId": "ds-ch-orders",
                            "chartType": "bar",
                            "metricIds": ["m-gmv", "m-paid-gmv", "m-paid-orders"],
                            "dimensionColumns": ["region"],
                            "timeColumn": "order_date",
                            "timeGrain": "day",
                            "sort": [
                                { "column": "order_date", "direction": "asc" },
                                { "column": "region", "direction": "asc" }
                            ],
                        }
                    },
                    {
                        "assetType": "chart",
                        "assetId": "c-ch-ops",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Ops GMV by Region",
                            "datasetId": "ds-ch-orders",
                            "chartType": "bar",
                            "metricIds": ["m-gmv"],
                            "dimensionColumns": ["region"],
                            "sort": [{ "column": "region", "direction": "asc" }],
                        }
                    },
                    {
                        "assetType": "chart",
                        "assetId": "c-pg-orders",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "PG Orders by Region",
                            "datasetId": "ds-pg-orders",
                            "chartType": "bar",
                            "metricIds": ["m-pg-gmv"],
                            "dimensionColumns": ["region"],
                            "sort": [{ "column": "region", "direction": "asc" }],
                        }
                    },
                    {
                        "assetType": "chart",
                        "assetId": "c-ch-probe",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "CH Typed Probe Chart",
                            "datasetId": "ds-ch-probe",
                            "chartType": "table",
                            "metricIds": ["m-probe-amount"],
                            "dimensionColumns": ["label"],
                            "sort": [{ "column": "label", "direction": "asc" }],
                        }
                    },
                    {
                        "assetType": "dashboard",
                        "assetId": "d-sales",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "title": "Sales",
                            "layout": [{ "chartId": "c-ch-sales", "x": 0, "y": 0, "w": 6, "h": 4 }],
                            "filters": [
                                { "id": "f-region-eq", "column": "region", "operator": "eq" },
                                { "id": "f-region-in", "column": "region", "operator": "in" },
                                { "id": "f-date-between", "column": "order_date", "operator": "between" }
                            ],
                        }
                    },
                    {
                        "assetType": "dashboard",
                        "assetId": "d-ops",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "title": "Ops",
                            "layout": [{ "chartId": "c-ch-ops", "x": 0, "y": 0, "w": 6, "h": 4 }],
                            "filters": [],
                        }
                    },
                    {
                        "assetType": "dashboard",
                        "assetId": "d-pg",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "title": "PG Live",
                            "layout": [{ "chartId": "c-pg-orders", "x": 0, "y": 0, "w": 6, "h": 4 }],
                            "filters": [
                                { "id": "pf-region-eq", "column": "region", "operator": "eq" },
                                { "id": "pf-region-in", "column": "region", "operator": "in" },
                                { "id": "pf-date-between", "column": "order_date", "operator": "between" },
                                { "id": "pf-ts-gte", "column": "ordered_at", "operator": "gte" },
                                { "id": "pf-ts-lte", "column": "ordered_at", "operator": "lte" },
                                { "id": "pf-uuid-eq", "column": "ext_id", "operator": "eq" },
                                { "id": "pf-bool-eq", "column": "is_priority", "operator": "eq" },
                                { "id": "pf-amount-gte", "column": "amount", "operator": "gte" }
                            ],
                        }
                    },
                    {
                        "assetType": "dashboard",
                        "assetId": "d-ch-probe",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "title": "CH Typed Probe",
                            "layout": [{ "chartId": "c-ch-probe", "x": 0, "y": 0, "w": 6, "h": 4 }],
                            "filters": [
                                { "id": "chf-date-eq", "column": "event_date", "operator": "eq" },
                                { "id": "chf-dt-eq", "column": "event_dt", "operator": "eq" },
                                { "id": "chf-dt64-eq", "column": "event_dt64", "operator": "eq" },
                                { "id": "chf-bool-eq", "column": "is_active", "operator": "eq" },
                                { "id": "chf-uuid-eq", "column": "trace_id", "operator": "eq" },
                                { "id": "chf-label-eq", "column": "label", "operator": "eq" }
                            ],
                        }
                    }
                ]
            }),
        )
        .await;
    assert_eq!(c1_res.status, StatusCode::CREATED, "{}", c1_res.text());
    let c1_id = c1_res.json()["id"].as_str().unwrap().to_string();

    // FR-11 warning must be cleared after switching to unaliased `FINAL`.
    let ds_with_final = env
        .workspace_asset(&editor_cookie, "datasets", "ds-ch-orders")
        .await;
    assert!(
        ds_with_final
            .get("warnings")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty),
        "FR-11 warning must clear with FINAL: {ds_with_final}"
    );
    let preview_final = env
        .send(authed_json(
            "POST",
            "/api/v1/datasets/ds-ch-orders/preview",
            &editor_cookie,
            json!({}),
        ))
        .await;
    assert_eq!(
        preview_final.status,
        StatusCode::OK,
        "{}",
        preview_final.text()
    );
    assert!(
        preview_final.json()["warnings"]
            .as_array()
            .expect("warnings array")
            .is_empty(),
        "preview with FINAL must have zero FR-11 warnings"
    );

    // Publish all four dashboards at C1.
    for dash_id in ["d-sales", "d-ops", "d-pg", "d-ch-probe"] {
        let pub_res = env
            .send(authed_empty_post(
                &format!("/api/v1/dashboards/{dash_id}/publish"),
                &editor_cookie,
            ))
            .await;
        assert_eq!(
            pub_res.status,
            StatusCode::OK,
            "{dash_id}: {}",
            pub_res.text()
        );
    }

    // 4. AC-10 & AC-4: Viewer executes ClickHouse 24.8 & PostgreSQL 16 charts
    //    with typed parameterized filters (`eq`, `in`, `between`, `gte`, `lte`).
    let sales_all = env
        .send(authed_json(
            "POST",
            "/api/v1/dashboards/d-sales/charts/c-ch-sales/data",
            &viewer_cookie,
            json!({}),
        ))
        .await;
    assert_eq!(sales_all.status, StatusCode::OK, "{}", sales_all.text());
    let sales_all_json = sales_all.json();
    assert_eq!(sales_all_json["rowCount"], 4);
    assert!((sum_column(&sales_all_json, "GMV") - 250.0).abs() < 1e-6);
    assert!((sum_column(&sales_all_json, "Paid GMV") - 225.0).abs() < 1e-6);
    assert!((sum_column(&sales_all_json, "Paid Orders") - 3.0).abs() < 1e-6);

    let sales_eq = env
        .send(authed_json(
            "POST",
            "/api/v1/dashboards/d-sales/charts/c-ch-sales/data",
            &viewer_cookie,
            json!({ "filters": [{ "filterId": "f-region-eq", "value": "APAC" }] }),
        ))
        .await;
    assert_eq!(sales_eq.status, StatusCode::OK, "{}", sales_eq.text());
    let sales_eq_json = sales_eq.json();
    assert_eq!(sales_eq_json["rowCount"], 2);
    assert!((sum_column(&sales_eq_json, "GMV") - 125.0).abs() < 1e-6);
    assert!((sum_column(&sales_eq_json, "Paid GMV") - 100.0).abs() < 1e-6);
    assert!((sum_column(&sales_eq_json, "Paid Orders") - 1.0).abs() < 1e-6);

    let sales_in = env
        .send(authed_json(
            "POST",
            "/api/v1/dashboards/d-sales/charts/c-ch-sales/data",
            &viewer_cookie,
            json!({ "filters": [{ "filterId": "f-region-in", "value": ["APAC", "AMER"] }] }),
        ))
        .await;
    assert_eq!(sales_in.status, StatusCode::OK, "{}", sales_in.text());
    assert!((sum_column(&sales_in.json(), "GMV") - 200.0).abs() < 1e-6);

    let sales_between = env
        .send(authed_json(
            "POST",
            "/api/v1/dashboards/d-sales/charts/c-ch-sales/data",
            &viewer_cookie,
            json!({
                "filters": [{
                    "filterId": "f-date-between",
                    "value": ["2026-12-01", "2026-12-02"]
                }]
            }),
        ))
        .await;
    assert_eq!(
        sales_between.status,
        StatusCode::OK,
        "{}",
        sales_between.text()
    );
    assert!((sum_column(&sales_between.json(), "GMV") - 175.0).abs() < 1e-6);

    // SQL injection & escaping probes return 0 forged rows.
    for payload in [
        "APAC' OR 1=1 --",
        "APAC\\'\\nOR 1=1 --",
        "APAC\\\n' OR 1=1 --",
    ] {
        let inj_res = env
            .send(authed_json(
                "POST",
                "/api/v1/dashboards/d-sales/charts/c-ch-sales/data",
                &viewer_cookie,
                json!({ "filters": [{ "filterId": "f-region-eq", "value": payload }] }),
            ))
            .await;
        assert_eq!(
            inj_res.status,
            StatusCode::OK,
            "{payload:?}: {}",
            inj_res.text()
        );
        assert_eq!(
            inj_res.json()["rowCount"],
            0,
            "injection probe {payload:?} must return 0 rows"
        );
    }

    // PostgreSQL 16 wire-protocol OID coercion across DATE, TIMESTAMPTZ,
    // NUMERIC(12,2), UUID, BOOL, and TEXT.
    let pg_cases: Vec<(&str, Value, f64, usize)> = vec![
        (
            "date-between",
            json!([{ "filterId": "pf-date-between", "value": ["2026-12-01", "2026-12-02"] }]),
            175.0,
            2,
        ),
        (
            "timestamptz-range",
            json!([
                { "filterId": "pf-ts-gte", "value": "2026-12-02T00:00:00Z" },
                { "filterId": "pf-ts-lte", "value": "2026-12-03T23:59:59Z" }
            ]),
            100.0,
            2,
        ),
        (
            "uuid-eq",
            json!([{ "filterId": "pf-uuid-eq", "value": "11111111-2222-3333-4444-555555555555" }]),
            100.0,
            1,
        ),
        (
            "bool-eq",
            json!([{ "filterId": "pf-bool-eq", "value": true }]),
            125.0,
            1,
        ),
        (
            "numeric-gte",
            json!([{ "filterId": "pf-amount-gte", "value": "60.00" }]),
            175.0,
            2,
        ),
        (
            "text-in",
            json!([{ "filterId": "pf-region-in", "value": ["EMEA", "AMER"] }]),
            125.0,
            2,
        ),
        (
            "text-eq-injection",
            json!([{ "filterId": "pf-region-eq", "value": "APAC' OR 1=1 --" }]),
            0.0,
            0,
        ),
    ];
    for (label, filters, expected_gmv, expected_rows) in pg_cases {
        let res = env
            .send(authed_json(
                "POST",
                "/api/v1/dashboards/d-pg/charts/c-pg-orders/data",
                &viewer_cookie,
                json!({ "filters": filters }),
            ))
            .await;
        assert_eq!(res.status, StatusCode::OK, "pg {label}: {}", res.text());
        let body = res.json();
        assert_eq!(body["rowCount"], expected_rows, "pg {label}: {body}");
        assert!(
            (sum_column(&body, "PG GMV") - expected_gmv).abs() < 1e-6,
            "pg {label}: expected {expected_gmv}, got {body}"
        );
    }

    // ClickHouse 24.8 HTTP `param_calma_pN` decoding across Date, DateTime,
    // DateTime64(6), Bool, UUID, and special-char String.
    let ch_probe_cases: Vec<(&str, Value, f64, usize)> = vec![
        (
            "date-eq",
            json!([{ "filterId": "chf-date-eq", "value": "2026-12-01" }]),
            42.5,
            1,
        ),
        (
            "datetime-eq",
            json!([{ "filterId": "chf-dt-eq", "value": "2026-12-01T10:00:00Z" }]),
            42.5,
            1,
        ),
        (
            "datetime64-eq",
            json!([{ "filterId": "chf-dt64-eq", "value": "2026-12-01T10:00:00.123456Z" }]),
            42.5,
            1,
        ),
        (
            "bool-eq",
            json!([{ "filterId": "chf-bool-eq", "value": true }]),
            42.5,
            1,
        ),
        (
            "uuid-eq",
            json!([{ "filterId": "chf-uuid-eq", "value": "aaaaaaaa-bbbb-4ccc-8ddd-111111111111" }]),
            42.5,
            1,
        ),
        (
            "string-quote-backslash-newline",
            json!([{ "filterId": "chf-label-eq", "value": "O'Brien\\path\nline2" }]),
            42.5,
            1,
        ),
        (
            "string-injection-0-rows",
            json!([{ "filterId": "chf-label-eq", "value": "plain' OR 1=1 --" }]),
            0.0,
            0,
        ),
    ];
    for (label, filters, expected_amt, expected_rows) in ch_probe_cases {
        let res = env
            .send(authed_json(
                "POST",
                "/api/v1/dashboards/d-ch-probe/charts/c-ch-probe/data",
                &viewer_cookie,
                json!({ "filters": filters }),
            ))
            .await;
        assert_eq!(
            res.status,
            StatusCode::OK,
            "ch probe {label}: {}",
            res.text()
        );
        let body = res.json();
        assert_eq!(body["rowCount"], expected_rows, "ch probe {label}: {body}");
        assert!(
            (sum_column(&body, "Probe Amount") - expected_amt).abs() < 1e-6,
            "ch probe {label}: expected {expected_amt}, got {body}"
        );
    }

    // 5. AC-15: Editor commits C2 updating `Sales` title -> `Sales WIP` and
    //    shared Metric `GMV` -> `SUM(net_amount)`, and publishes ONLY `Sales`.
    let gmv_c1_hash = env
        .workspace_asset(&editor_cookie, "metrics", "m-gmv")
        .await["blobHash"]
        .as_str()
        .unwrap()
        .to_string();
    let sales_c1_hash = env
        .workspace_asset(&editor_cookie, "dashboards", "d-sales")
        .await["blobHash"]
        .as_str()
        .unwrap()
        .to_string();

    let c2_res = env
        .commit(
            &editor_cookie,
            json!({
                "parentCommitId": c1_id,
                "message": "C2 switch GMV to net_amount and rename Sales WIP",
                "mutations": [
                    {
                        "assetType": "metric",
                        "assetId": "m-gmv",
                        "action": "update",
                        "baseBlobHash": gmv_c1_hash,
                        "payload": {
                            "name": "GMV",
                            "datasetId": "ds-ch-orders",
                            "expression": "SUM(net_amount)",
                        }
                    },
                    {
                        "assetType": "dashboard",
                        "assetId": "d-sales",
                        "action": "update",
                        "baseBlobHash": sales_c1_hash,
                        "payload": {
                            "title": "Sales WIP",
                            "layout": [{ "chartId": "c-ch-sales", "x": 0, "y": 0, "w": 6, "h": 4 }],
                            "filters": [
                                { "id": "f-region-eq", "column": "region", "operator": "eq" },
                                { "id": "f-region-in", "column": "region", "operator": "in" },
                                { "id": "f-date-between", "column": "order_date", "operator": "between" }
                            ],
                        }
                    }
                ]
            }),
        )
        .await;
    assert_eq!(c2_res.status, StatusCode::CREATED, "{}", c2_res.text());
    let c2_id = c2_res.json()["id"].as_str().unwrap().to_string();

    let pub_sales_c2 = env
        .send(authed_empty_post(
            "/api/v1/dashboards/d-sales/publish",
            &editor_cookie,
        ))
        .await;
    assert_eq!(
        pub_sales_c2.status,
        StatusCode::OK,
        "{}",
        pub_sales_c2.text()
    );

    let viewer_dashes = env
        .send(authed_get("/api/v1/dashboards", &viewer_cookie))
        .await;
    assert_eq!(
        viewer_dashes.status,
        StatusCode::OK,
        "{}",
        viewer_dashes.text()
    );
    let dashes_arr = viewer_dashes.json();
    let find_dash = |id: &str| {
        dashes_arr
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == id)
            .cloned()
            .unwrap()
    };
    assert_eq!(find_dash("d-sales")["name"], "Sales WIP");
    assert_eq!(find_dash("d-ops")["name"], "Ops");

    let sales_c2_data = env
        .send(authed_json(
            "POST",
            "/api/v1/dashboards/d-sales/charts/c-ch-sales/data",
            &viewer_cookie,
            json!({}),
        ))
        .await;
    assert_eq!(
        sales_c2_data.status,
        StatusCode::OK,
        "{}",
        sales_c2_data.text()
    );
    assert!(
        (sum_column(&sales_c2_data.json(), "GMV") - 200.0).abs() < 1e-6,
        "Sales published at C2 must serve SUM(net_amount) = 200.0"
    );

    let ops_c1_data = env
        .send(authed_json(
            "POST",
            "/api/v1/dashboards/d-ops/charts/c-ch-ops/data",
            &viewer_cookie,
            json!({}),
        ))
        .await;
    assert_eq!(ops_c1_data.status, StatusCode::OK, "{}", ops_c1_data.text());
    assert!(
        (sum_column(&ops_c1_data.json(), "GMV") - 250.0).abs() < 1e-6,
        "Ops pinned at C1 must still serve SUM(amount) = 250.0"
    );

    // 6. AC-12: structural diff, field blame, and partial rollback.
    let diff_res = env
        .send(authed_get(
            &format!("/api/v1/commits/diff?from={c1_id}&to={c2_id}"),
            &editor_cookie,
        ))
        .await;
    assert_eq!(diff_res.status, StatusCode::OK, "{}", diff_res.text());
    let entries = diff_res.json()["entries"].as_array().cloned().unwrap();
    let gmv_diff = entries
        .iter()
        .find(|e| e["assetType"] == "metric" && e["assetId"] == "m-gmv")
        .expect("diff must include m-gmv");
    assert!(gmv_diff["fieldDiffs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|fd| fd["path"] == "/expression"
            && fd["before"] == "SUM(amount)"
            && fd["after"] == "SUM(net_amount)"));
    let sales_diff = entries
        .iter()
        .find(|e| e["assetType"] == "dashboard" && e["assetId"] == "d-sales")
        .expect("diff must include d-sales");
    assert!(sales_diff["fieldDiffs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|fd| fd["path"] == "/title" && fd["before"] == "Sales" && fd["after"] == "Sales WIP"));

    let blame_res = env
        .send(authed_get(
            "/api/v1/blame?assetType=metric&assetId=m-gmv",
            &editor_cookie,
        ))
        .await;
    assert_eq!(blame_res.status, StatusCode::OK, "{}", blame_res.text());
    let fields = blame_res.json()["fields"].as_array().cloned().unwrap();
    assert_eq!(
        fields.iter().find(|f| f["path"] == "/expression").unwrap()["commitId"],
        c2_id
    );
    assert_eq!(
        fields.iter().find(|f| f["path"] == "/name").unwrap()["commitId"],
        c1_id
    );

    let rollback_res = env
        .send(authed_json(
            "POST",
            &format!("/api/v1/commits/{c1_id}/rollback"),
            &editor_cookie,
            json!({
                "message": "rollback only GMV to C1",
                "assetTargets": [{ "assetType": "metric", "assetId": "m-gmv" }],
            }),
        ))
        .await;
    assert_eq!(
        rollback_res.status,
        StatusCode::CREATED,
        "{}",
        rollback_res.text()
    );
    let c3_id = rollback_res.json()["id"].as_str().unwrap().to_string();

    let gmv_head = env
        .workspace_asset(&editor_cookie, "metrics", "m-gmv")
        .await;
    assert_eq!(gmv_head["definition"]["expression"], "SUM(amount)");
    let sales_head = env
        .workspace_asset(&editor_cookie, "dashboards", "d-sales")
        .await;
    assert_eq!(sales_head["name"], "Sales WIP");

    // 7. AC-13: commit-time rejection (400 QUERY_NOT_READ_ONLY) for malicious
    //    ClickHouse & PostgreSQL expressions and multi-statement dataset SQL.
    let bad_ch_metric = env
        .commit(
            &editor_cookie,
            json!({
                "parentCommitId": c3_id,
                "message": "malicious CH metric",
                "mutations": [{
                    "assetType": "metric",
                    "assetId": "m-evil-ch",
                    "action": "create",
                    "baseBlobHash": null,
                    "payload": {
                        "name": "Evil CH",
                        "datasetId": "ds-ch-orders",
                        "expression": "url('http://127.0.0.1:9999/secret', 'Raw', 'x String')",
                    }
                }]
            }),
        )
        .await;
    assert_eq!(
        bad_ch_metric.status,
        StatusCode::BAD_REQUEST,
        "{}",
        bad_ch_metric.text()
    );
    assert_eq!(
        bad_ch_metric.json()["error"]["code"],
        "QUERY_NOT_READ_ONLY",
        "{}",
        bad_ch_metric.text()
    );

    let bad_pg_metric = env
        .commit(
            &editor_cookie,
            json!({
                "parentCommitId": c3_id,
                "message": "malicious PG metric",
                "mutations": [{
                    "assetType": "metric",
                    "assetId": "m-evil-pg",
                    "action": "create",
                    "baseBlobHash": null,
                    "payload": {
                        "name": "Evil PG",
                        "datasetId": "ds-pg-orders",
                        "expression": "pg_read_file('/etc/passwd')",
                    }
                }]
            }),
        )
        .await;
    assert_eq!(
        bad_pg_metric.status,
        StatusCode::BAD_REQUEST,
        "{}",
        bad_pg_metric.text()
    );
    assert_eq!(
        bad_pg_metric.json()["error"]["code"],
        "QUERY_NOT_READ_ONLY",
        "{}",
        bad_pg_metric.text()
    );

    let bad_pg_dataset = env
        .commit(
            &editor_cookie,
            json!({
                "parentCommitId": c3_id,
                "message": "malicious multi-statement PG dataset",
                "mutations": [{
                    "assetType": "dataset",
                    "assetId": "ds-evil-pg",
                    "action": "create",
                    "baseBlobHash": null,
                    "payload": {
                        "name": "Evil DS",
                        "connectorId": pg_conn_id,
                        "sql": "SELECT 1; DROP TABLE public.orders",
                    }
                }]
            }),
        )
        .await;
    assert_eq!(
        bad_pg_dataset.status,
        StatusCode::BAD_REQUEST,
        "{}",
        bad_pg_dataset.text()
    );
    assert_eq!(
        bad_pg_dataset.json()["error"]["code"],
        "QUERY_NOT_READ_ONLY",
        "{}",
        bad_pg_dataset.text()
    );

    // 8. Final fix wave C1: ClickHouse treats `\` as an escape inside quoted
    //    identifiers while sqlparser does not. A backslash in a quoted
    //    identifier must fail closed at commit time against real CH 24.8.
    let bs_dataset = env
        .commit(
            &editor_cookie,
            json!({
                "parentCommitId": c3_id,
                "message": "backslash identifier CH dataset",
                "mutations": [{
                    "assetType": "dataset",
                    "assetId": "ds-evil-ch-bs",
                    "action": "create",
                    "baseBlobHash": null,
                    "payload": {
                        "name": "Evil CH backslash",
                        "connectorId": ch_conn_id,
                        "sql": "SELECT id AS `x\\`, '` FROM system.one --' AS y FROM analytics.raw_orders",
                    }
                }]
            }),
        )
        .await;
    assert_eq!(
        bs_dataset.status,
        StatusCode::BAD_REQUEST,
        "{}",
        bs_dataset.text()
    );
    assert_eq!(
        bs_dataset.json()["error"]["code"],
        "QUERY_NOT_READ_ONLY",
        "{}",
        bs_dataset.text()
    );

    let bs_metric_chart = env
        .commit(
            &editor_cookie,
            json!({
                "parentCommitId": c3_id,
                "message": "backslash metric alias CH chart",
                "mutations": [
                    {
                        "assetType": "metric",
                        "assetId": "m-evil-bs",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "m\\",
                            "datasetId": "ds-ch-orders",
                            "expression": "SUM(amount)",
                        }
                    },
                    {
                        "assetType": "chart",
                        "assetId": "c-evil-bs",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Evil backslash chart",
                            "datasetId": "ds-ch-orders",
                            "chartType": "bar",
                            "metricIds": ["m-evil-bs"],
                            "dimensionColumns": ["region"],
                        }
                    }
                ]
            }),
        )
        .await;
    assert_eq!(
        bs_metric_chart.status,
        StatusCode::BAD_REQUEST,
        "{}",
        bs_metric_chart.text()
    );
    assert_eq!(
        bs_metric_chart.json()["error"]["code"],
        "VALIDATION_ERROR",
        "{}",
        bs_metric_chart.text()
    );

    let _ = pg.close().await;
    env.state.store().close().await;
}
