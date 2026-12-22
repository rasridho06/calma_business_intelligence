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
    let ch = GenericImage::new("clickhouse/clickhouse-server", "24.8")
        .with_exposed_port(8123.tcp())
        .with_wait_for(WaitFor::message_on_stderr("Ready for connections"))
        .with_env_var("CLICKHOUSE_DB", "analytics")
        .with_env_var("CLICKHOUSE_USER", "default")
        .with_env_var("CLICKHOUSE_PASSWORD", "ch_test_pass")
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

    let (st, _, _) = json_req(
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
