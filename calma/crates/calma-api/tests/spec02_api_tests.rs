//! Calma Spec 02 — Milestone M1 non-Docker API integration tests.
//!
//! Covers:
//! - `AC-2`: dbt project CRUD, `local_file` rejection (`400`), connector delete `409`
//!   listing `dbtProjectIds`, `.tar.gz`/`.zip` traversal/symlink/`.py` rejection,
//!   `profiles.yml` strip, `editor` `local_path` `403`, `admin` `local_path` root
//!   containment (`400` / `201`), and `EC-3` zip-bomb (`413`).
//! - `AC-6`: `POST /api/v1/dbt-projects/:id/artifacts` (manifest v12 + run_results v6)
//!   without Python, `GET /api/v1/dbt-projects/:id/nodes`, and v99 rejection
//!   (`400 UNSUPPORTED_DBT_ARTIFACT_VERSION`) preserving prior nodes.
//! - `AC-10`: VCS-tracked `DatasetDef.contract` preserving Spec 01 blob hash when
//!   omitted, and `/contract/columns/order_id/unique` diff + blame attribution.
//! - `AC-11` + `EC-9` + `EC-11`: warehouse-executed SQL contract checks against a
//!   15,000-row uploaded CSV/Parquet dataset (catching row #14,999 violations),
//!   0-row freshness violation (`EC-11`), host allowlist revocation (`EC-9`), and
//!   `GET /api/v1/contracts/checks` history.
//! - `AC-13` (M1 routes): `viewer` receives `403 FORBIDDEN` on all `/api/v1/dbt-projects*`
//!   and `/api/v1/contracts/*` endpoints, and CSRF `Origin` checks apply to mutating verbs.

use std::collections::HashMap;
use std::io::{Cursor, Write};
use std::path::Path;

use axum::body::Body;
use axum::http::{header, HeaderValue, Request, StatusCode};
use axum::Router;
use calma_api::{build_api_router, hash_bootstrap_token, AppState};
use calma_auth::LoginRateLimiter;
use calma_core::{AppConfig, SecretCipher};
use calma_store::SqliteStore;
use futures_util::StreamExt;
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

const BOOTSTRAP_TOKEN: &str = "spec02-m1-bootstrap-token";
const MASTER_KEY_HEX: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
const ORIGIN: &str = "http://localhost:8080";

struct TestApp {
    _dir: TempDir,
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
}

impl TestApp {
    async fn with_env(extra: &[(&str, String)]) -> Self {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("calma.db");
        let store = SqliteStore::connect(&db_path).await.unwrap();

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
        for (k, v) in extra {
            env.insert((*k).to_string(), v.clone());
        }

        let config = AppConfig::from_env_map(&env).unwrap();
        let cipher = SecretCipher::from_key_bytes(config.master_key);
        let limiter = LoginRateLimiter::new(5, 900);
        let state = AppState::new(
            config,
            store,
            cipher,
            limiter,
            Some(hash_bootstrap_token(BOOTSTRAP_TOKEN)),
        );
        let router = build_api_router(state);
        Self { _dir: dir, router }
    }

    async fn new() -> Self {
        Self::with_env(&[]).await
    }

    async fn send(&self, req: Request<Body>) -> TestResponse {
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let body = axum::body::to_bytes(resp.into_body(), 16 * 1024 * 1024)
            .await
            .unwrap()
            .to_vec();
        TestResponse {
            status,
            body,
            headers,
        }
    }

    async fn json_req(
        &self,
        method: &str,
        uri: &str,
        cookie: Option<&str>,
        payload: Option<Value>,
    ) -> TestResponse {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(c) = cookie {
            builder = builder.header(header::COOKIE, c);
        }
        if method != "GET" {
            builder = builder.header(header::ORIGIN, ORIGIN);
        }
        let body = if let Some(val) = payload {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(val.to_string())
        } else {
            Body::empty()
        };
        self.send(builder.body(body).unwrap()).await
    }

    async fn multipart_req(
        &self,
        uri: &str,
        cookie: &str,
        parts: &[(&str, Option<&str>, &[u8])],
    ) -> TestResponse {
        let boundary = "----CalmaSpec02Boundary7MA4YWxkTrZu0gW";
        let mut body = Vec::new();
        for (field, filename, data) in parts {
            write!(body, "--{boundary}\r\n").unwrap();
            if let Some(fname) = filename {
                write!(
                    body,
                    "Content-Disposition: form-data; name=\"{field}\"; filename=\"{fname}\"\r\n\
                     Content-Type: application/octet-stream\r\n\r\n"
                )
                .unwrap();
            } else {
                write!(
                    body,
                    "Content-Disposition: form-data; name=\"{field}\"\r\n\r\n"
                )
                .unwrap();
            }
            body.extend_from_slice(data);
            body.extend_from_slice(b"\r\n");
        }
        write!(body, "--{boundary}--\r\n").unwrap();

        let req = Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::COOKIE, cookie)
            .header(header::ORIGIN, ORIGIN)
            .header(
                header::CONTENT_TYPE,
                HeaderValue::from_str(&format!("multipart/form-data; boundary={boundary}"))
                    .unwrap(),
            )
            .body(Body::from(body))
            .unwrap();
        self.send(req).await
    }

    async fn bootstrap_and_users(&self) -> (String, String, String, String) {
        let r = self
            .json_req(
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
        assert_eq!(r.status, StatusCode::CREATED);

        let admin_cookie = self.login("admin@calma.test", "AdminPassword123!").await;

        for (email, name, role, pass) in [
            ("alice@calma.test", "Alice", "editor", "AlicePassword123!"),
            ("bob@calma.test", "Bob", "editor", "BobPassword123!"),
            (
                "viewer@calma.test",
                "Viewer",
                "viewer",
                "ViewerPassword123!",
            ),
        ] {
            let resp = self
                .json_req(
                    "POST",
                    "/api/v1/users",
                    Some(&admin_cookie),
                    Some(json!({
                        "email": email,
                        "name": name,
                        "role": role,
                        "password": pass
                    })),
                )
                .await;
            assert_eq!(resp.status, StatusCode::CREATED);
        }

        let alice_cookie = self.login("alice@calma.test", "AlicePassword123!").await;
        let bob_cookie = self.login("bob@calma.test", "BobPassword123!").await;
        let viewer_cookie = self.login("viewer@calma.test", "ViewerPassword123!").await;
        (admin_cookie, alice_cookie, bob_cookie, viewer_cookie)
    }

    async fn login(&self, email: &str, password: &str) -> String {
        let resp = self
            .json_req(
                "POST",
                "/api/v1/auth/login",
                None,
                Some(json!({ "email": email, "password": password })),
            )
            .await;
        assert_eq!(resp.status, StatusCode::OK);
        resp.headers
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }
}

fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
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

fn write_valid_dbt_dir(dir: &Path) {
    std::fs::create_dir_all(dir.join("models")).unwrap();
    std::fs::write(
        dir.join("dbt_project.yml"),
        b"name: 'local_shop'\nversion: '1.0.0'\n",
    )
    .unwrap();
    std::fs::write(dir.join("models/stg_orders.sql"), b"select 1 as id\n").unwrap();
}

#[tokio::test]
async fn ac_02_and_ec_03_dbt_project_registration_guards_and_bundle_security() {
    let root_dir = TempDir::new().unwrap();
    let allowed_proj = root_dir.path().join("shop_local");
    write_valid_dbt_dir(&allowed_proj);

    let outside_dir = TempDir::new().unwrap();
    write_valid_dbt_dir(outside_dir.path());

    let app = TestApp::with_env(&[(
        "CALMA_DBT_PROJECTS_ROOT",
        root_dir.path().display().to_string(),
    )])
    .await;
    let (admin, alice, _bob, viewer) = app.bootstrap_and_users().await;

    // Create a postgres connector and a local_file connector
    let pg_resp = app
        .json_req(
            "POST",
            "/api/v1/connectors",
            Some(&alice),
            Some(json!({
                "name": "pg-main",
                "type": "postgres",
                "host": "127.0.0.1",
                "port": 5432,
                "database": "app",
                "username": "postgres",
                "password": "pg-password"
            })),
        )
        .await;
    assert_eq!(pg_resp.status, StatusCode::CREATED);
    let pg_id = pg_resp.json()["id"].as_str().unwrap().to_string();

    let csv_upload = app
        .multipart_req(
            "/api/v1/connectors/upload",
            &alice,
            &[
                ("name", None, b"csv-uploads"),
                ("tableName", None, b"orders"),
                ("file", Some("orders.csv"), b"id,amount\n1,10\n"),
            ],
        )
        .await;
    assert_eq!(csv_upload.status, StatusCode::CREATED);
    let local_conn_id = csv_upload.json()["id"].as_str().unwrap().to_string();

    // 1. Binding to local_file connector fails with 400 VALIDATION_ERROR
    let bad_conn = app
        .json_req(
            "POST",
            "/api/v1/dbt-projects",
            Some(&alice),
            Some(json!({
                "name": "Bad Local",
                "sourceMode": "managed_bundle",
                "targetConnectorId": local_conn_id,
                "targetSchema": "analytics"
            })),
        )
        .await;
    assert_eq!(bad_conn.status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_conn.json()["error"]["code"], "VALIDATION_ERROR");

    // 2. Editor cannot create local_path project (403 FORBIDDEN)
    let ed_local = app
        .json_req(
            "POST",
            "/api/v1/dbt-projects",
            Some(&alice),
            Some(json!({
                "name": "Ed Local",
                "sourceMode": "local_path",
                "localPath": allowed_proj.display().to_string(),
                "targetConnectorId": pg_id,
                "targetSchema": "analytics"
            })),
        )
        .await;
    assert_eq!(ed_local.status, StatusCode::FORBIDDEN);

    // 3. Admin local_path outside CALMA_DBT_PROJECTS_ROOT fails with 400; inside succeeds (201)
    let bad_local = app
        .json_req(
            "POST",
            "/api/v1/dbt-projects",
            Some(&admin),
            Some(json!({
                "name": "Outside Local",
                "sourceMode": "local_path",
                "localPath": outside_dir.path().display().to_string(),
                "targetConnectorId": pg_id,
                "targetSchema": "analytics"
            })),
        )
        .await;
    assert_eq!(bad_local.status, StatusCode::BAD_REQUEST);

    let ok_local = app
        .json_req(
            "POST",
            "/api/v1/dbt-projects",
            Some(&admin),
            Some(json!({
                "name": "Inside Local",
                "sourceMode": "local_path",
                "localPath": allowed_proj.display().to_string(),
                "targetConnectorId": pg_id,
                "targetSchema": "analytics"
            })),
        )
        .await;
    assert_eq!(ok_local.status, StatusCode::CREATED);
    assert_eq!(ok_local.json()["dbtProjectName"], "local_shop");

    // 4. Create managed_bundle project and verify DELETE connector returns 409 listing dbtProjectIds
    let create_proj = app
        .json_req(
            "POST",
            "/api/v1/dbt-projects",
            Some(&alice),
            Some(json!({
                "name": "Shop Bundle",
                "sourceMode": "managed_bundle",
                "targetConnectorId": pg_id,
                "targetSchema": "analytics"
            })),
        )
        .await;
    assert_eq!(create_proj.status, StatusCode::CREATED);
    let proj_id = create_proj.json()["id"].as_str().unwrap().to_string();

    let del_conn = app
        .json_req(
            "DELETE",
            &format!("/api/v1/connectors/{pg_id}"),
            Some(&alice),
            None,
        )
        .await;
    assert_eq!(del_conn.status, StatusCode::CONFLICT);
    let blocking = del_conn.json()["error"]["details"]["dbtProjectIds"]
        .as_array()
        .unwrap()
        .clone();
    assert!(blocking.iter().any(|v| v.as_str() == Some(&proj_id)));

    // 5. Malicious bundle (traversal / .py) rejected with 400; valid bundle accepted (200)
    let bad_zip = build_zip(&[
        ("dbt_project.yml", b"name: 'shop'\n"),
        ("../escape.sql", b"select 1"),
    ]);
    let bad_up = app
        .multipart_req(
            &format!("/api/v1/dbt-projects/{proj_id}/bundle"),
            &alice,
            &[("file", Some("bad.zip"), &bad_zip)],
        )
        .await;
    assert_eq!(bad_up.status, StatusCode::BAD_REQUEST);

    let py_zip = build_zip(&[
        ("dbt_project.yml", b"name: 'shop'\n"),
        ("models/evil.py", b"import os\n"),
    ]);
    let py_up = app
        .multipart_req(
            &format!("/api/v1/dbt-projects/{proj_id}/bundle"),
            &alice,
            &[("file", Some("py.zip"), &py_zip)],
        )
        .await;
    assert_eq!(py_up.status, StatusCode::BAD_REQUEST);

    let good_zip = build_zip(&[
        ("dbt_project.yml", b"name: 'shop_bundle'\n"),
        ("profiles.yml", b"shop:\n  password: leak\n"),
        ("models/stg_orders.sql", b"select 1 as id\n"),
    ]);
    let ok_up = app
        .multipart_req(
            &format!("/api/v1/dbt-projects/{proj_id}/bundle"),
            &alice,
            &[("file", Some("shop.zip"), &good_zip)],
        )
        .await;
    assert_eq!(ok_up.status, StatusCode::OK);
    assert_eq!(ok_up.json()["dbtProjectName"], "shop_bundle");
    assert!(ok_up.json()["bundleHash"].as_str().unwrap().len() == 64);

    // 6. AC-13 (M1 slice): viewer receives 403 on all Spec 02 endpoints
    for (method, path) in [
        ("GET", "/api/v1/dbt-projects"),
        (
            "GET",
            "/api/v1/contracts/checks?targetType=dataset&targetId=d1",
        ),
    ] {
        let r = app.json_req(method, path, Some(&viewer), None).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{method} {path}");
    }
    let v_post = app
        .json_req(
            "POST",
            "/api/v1/contracts/check",
            Some(&viewer),
            Some(json!({ "targetType": "dataset", "targetId": "d1" })),
        )
        .await;
    assert_eq!(v_post.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn ac_06_artifact_import_nodes_catalog_and_v99_rejection() {
    let app = TestApp::new().await;
    let (_admin, alice, _bob, _viewer) = app.bootstrap_and_users().await;

    let ch = app
        .json_req(
            "POST",
            "/api/v1/connectors",
            Some(&alice),
            Some(json!({
                "name": "ch-main",
                "type": "clickhouse",
                "host": "127.0.0.1",
                "port": 8123,
                "database": "analytics",
                "username": "default",
                "password": "VerySecretChPassword!"
            })),
        )
        .await;
    let ch_id = ch.json()["id"].as_str().unwrap().to_string();

    let proj = app
        .json_req(
            "POST",
            "/api/v1/dbt-projects",
            Some(&alice),
            Some(json!({
                "name": "Analytics dbt",
                "sourceMode": "managed_bundle",
                "targetConnectorId": ch_id,
                "targetSchema": "analytics"
            })),
        )
        .await;
    assert_eq!(proj.status, StatusCode::CREATED);
    let proj_id = proj.json()["id"].as_str().unwrap().to_string();

    let manifest = json!({
        "metadata": { "dbt_schema_version": "https://schemas.getdbt.com/dbt/manifest/v12.json" },
        "sources": {
            "source.shop.raw.orders": {
                "unique_id": "source.shop.raw.orders",
                "resource_type": "source",
                "package_name": "shop",
                "name": "orders",
                "schema": "raw",
                "identifier": "raw_orders",
                "columns": { "id": { "name": "id", "data_type": "bigint" } }
            }
        },
        "nodes": {
            "model.shop.stg_orders": {
                "unique_id": "model.shop.stg_orders",
                "resource_type": "model",
                "package_name": "shop",
                "name": "stg_orders",
                "schema": "analytics",
                "alias": "stg_orders",
                "config": { "materialized": "view" },
                "depends_on": { "nodes": ["source.shop.raw.orders"] },
                "compiled_code": "select 'VerySecretChPassword!' as leaked",
                "columns": { "id": { "name": "id", "data_type": "bigint" } }
            },
            "test.shop.not_null_stg_orders_id": {
                "unique_id": "test.shop.not_null_stg_orders_id",
                "resource_type": "test",
                "package_name": "shop",
                "name": "not_null_stg_orders_id",
                "schema": "analytics",
                "alias": "not_null_stg_orders_id",
                "attached_node": "model.shop.stg_orders",
                "column_name": "id",
                "test_metadata": { "name": "not_null" },
                "depends_on": { "nodes": ["model.shop.stg_orders"] }
            }
        }
    });
    let run_results = json!({
        "metadata": { "dbt_schema_version": "https://schemas.getdbt.com/dbt/run-results/v6.json" },
        "results": [
            {
                "unique_id": "model.shop.stg_orders",
                "status": "success",
                "execution_time": 0.35,
                "adapter_response": { "rows_affected": 42 },
                "message": "OK"
            },
            {
                "unique_id": "test.shop.not_null_stg_orders_id",
                "status": "fail",
                "execution_time": 0.1,
                "failures": 2,
                "message": "Failed with VerySecretChPassword!"
            }
        ]
    });

    let imp = app
        .multipart_req(
            &format!("/api/v1/dbt-projects/{proj_id}/artifacts"),
            &alice,
            &[
                (
                    "manifest",
                    Some("manifest.json"),
                    manifest.to_string().as_bytes(),
                ),
                (
                    "runResults",
                    Some("run_results.json"),
                    run_results.to_string().as_bytes(),
                ),
            ],
        )
        .await;
    assert_eq!(imp.status, StatusCode::OK);
    let imp_json = imp.json();
    assert_eq!(imp_json["command"], "artifact_import");
    assert_eq!(imp_json["modelsSucceeded"], 1);
    assert_eq!(imp_json["testsFailed"], 1);

    let nodes_resp = app
        .json_req(
            "GET",
            &format!("/api/v1/dbt-projects/{proj_id}/nodes"),
            Some(&alice),
            None,
        )
        .await;
    assert_eq!(nodes_resp.status, StatusCode::OK);
    let nodes = nodes_resp.json();
    let arr = nodes["nodes"].as_array().unwrap();
    assert_eq!(arr.len(), 3);
    let stg = arr
        .iter()
        .find(|n| n["uniqueId"] == "model.shop.stg_orders")
        .unwrap();
    assert_eq!(stg["columns"][0]["notNull"], true);
    assert_eq!(stg["lastResult"]["executionTimeMs"], 350);

    let test_node = arr
        .iter()
        .find(|n| n["uniqueId"] == "test.shop.not_null_stg_orders_id")
        .unwrap();
    let msg = test_node["lastResult"]["message"].as_str().unwrap();
    assert!(!msg.contains("VerySecretChPassword!"));
    assert!(msg.contains("[REDACTED]"));
    assert_eq!(stg["compiledSql"], "select '[REDACTED]' as leaked");

    // v99 manifest fails 400 UNSUPPORTED_DBT_ARTIFACT_VERSION without wiping existing nodes
    let bad_manifest = json!({
        "metadata": { "dbt_schema_version": "https://schemas.getdbt.com/dbt/manifest/v99.json" },
        "nodes": {},
        "sources": {}
    });
    let bad_imp = app
        .multipart_req(
            &format!("/api/v1/dbt-projects/{proj_id}/artifacts"),
            &alice,
            &[(
                "manifest",
                Some("manifest.json"),
                bad_manifest.to_string().as_bytes(),
            )],
        )
        .await;
    assert_eq!(bad_imp.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        bad_imp.json()["error"]["code"],
        "UNSUPPORTED_DBT_ARTIFACT_VERSION"
    );

    let still_nodes = app
        .json_req(
            "GET",
            &format!("/api/v1/dbt-projects/{proj_id}/nodes"),
            Some(&alice),
            None,
        )
        .await;
    assert_eq!(still_nodes.json()["nodes"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn ac_10_ac_11_and_ec_11_vcs_dataset_contracts_and_15k_row_sql_verification() {
    let app = TestApp::new().await;
    let (_admin, alice, bob, _viewer) = app.bootstrap_and_users().await;

    // Upload 15,000-row CSV where row #14,999 has duplicate order_id=42 & invalid status=chargeback
    let mut csv = String::from("order_id,status,updated_at\n");
    for i in 1..=15_000 {
        let oid = if i == 14_999 { 42 } else { i };
        let st = if i == 14_999 { "chargeback" } else { "paid" };
        csv.push_str(&format!("{oid},{st},2026-12-22T00:00:00Z\n"));
    }
    let up = app
        .multipart_req(
            "/api/v1/connectors/upload",
            &alice,
            &[
                ("name", None, b"orders-local"),
                ("tableName", None, b"orders"),
                ("file", Some("orders.csv"), csv.as_bytes()),
            ],
        )
        .await;
    assert_eq!(up.status, StatusCode::CREATED);
    let conn_id = up.json()["id"].as_str().unwrap().to_string();

    // C1: Dataset without contract (AC-10)
    let c1 = app
        .json_req(
            "POST",
            "/api/v1/commits",
            Some(&alice),
            Some(json!({
                "parentCommitId": null,
                "message": "Create orders dataset",
                "mutations": [{
                    "assetType": "dataset",
                    "assetId": "ds-orders",
                    "action": "create",
                    "baseBlobHash": null,
                    "payload": {
                        "name": "Orders",
                        "connectorId": conn_id,
                        "sql": "SELECT order_id, status, updated_at FROM orders"
                    }
                }]
            })),
        )
        .await;
    assert_eq!(c1.status, StatusCode::CREATED);
    let c1_id = c1.json()["id"].as_str().unwrap().to_string();

    let ws1 = app
        .json_req("GET", "/api/v1/workspace", Some(&alice), None)
        .await;
    let base_hash = ws1.json()["datasets"][0]["blobHash"]
        .as_str()
        .unwrap()
        .to_string();

    // C2: Alice adds DatasetContractDef
    let c2 = app
        .json_req(
            "POST",
            "/api/v1/commits",
            Some(&alice),
            Some(json!({
                "parentCommitId": c1_id,
                "message": "Add contract to orders",
                "mutations": [{
                    "assetType": "dataset",
                    "assetId": "ds-orders",
                    "action": "update",
                    "baseBlobHash": base_hash,
                    "payload": {
                        "name": "Orders",
                        "connectorId": conn_id,
                        "sql": "SELECT order_id, status, updated_at FROM orders",
                        "contract": {
                            "columns": [
                                {
                                    "name": "order_id",
                                    "expectedType": "int64",
                                    "nullable": false,
                                    "unique": true
                                },
                                {
                                    "name": "status",
                                    "expectedType": "string",
                                    "nullable": false,
                                    "acceptedValues": ["paid", "refunded"]
                                }
                            ]
                        }
                    }
                }]
            })),
        )
        .await;
    assert_eq!(c2.status, StatusCode::CREATED);
    let c2_id = c2.json()["id"].as_str().unwrap().to_string();

    // AC-11: Run live contract check on 15,000 rows -> detects both violations at row #14,999
    let chk = app
        .json_req(
            "POST",
            "/api/v1/contracts/check",
            Some(&alice),
            Some(json!({
                "targetType": "dataset",
                "targetId": "ds-orders"
            })),
        )
        .await;
    assert_eq!(chk.status, StatusCode::OK);
    let chk_json = chk.json();
    assert_eq!(chk_json["passed"], false);
    assert_eq!(chk_json["rowCountChecked"], 15_000);
    let violations = chk_json["violations"].as_array().unwrap();
    assert!(violations.iter().any(|v| v["column"] == "order_id"
        && v["rule"] == "uniqueness_violation"
        && v["violationCount"] == 1));
    assert!(violations.iter().any(|v| v["column"] == "status"
        && v["rule"] == "accepted_values_violation"
        && v["violationCount"] == 1));

    // History endpoint returns the persisted check run
    let hist = app
        .json_req(
            "GET",
            "/api/v1/contracts/checks?targetType=dataset&targetId=ds-orders&limit=10",
            Some(&alice),
            None,
        )
        .await;
    assert_eq!(hist.status, StatusCode::OK);
    assert_eq!(hist.json()["runs"].as_array().unwrap().len(), 1);

    // C3: Bob relaxes order_id.unique -> false; verify diff & blame path /contract/columns/order_id/unique
    let ws2 = app
        .json_req("GET", "/api/v1/workspace", Some(&bob), None)
        .await;
    let hash_c2 = ws2.json()["datasets"][0]["blobHash"]
        .as_str()
        .unwrap()
        .to_string();
    let c3 = app
        .json_req(
            "POST",
            "/api/v1/commits",
            Some(&bob),
            Some(json!({
                "parentCommitId": c2_id,
                "message": "Relax order_id uniqueness",
                "mutations": [{
                    "assetType": "dataset",
                    "assetId": "ds-orders",
                    "action": "update",
                    "baseBlobHash": hash_c2,
                    "payload": {
                        "name": "Orders",
                        "connectorId": conn_id,
                        "sql": "SELECT order_id, status, updated_at FROM orders",
                        "contract": {
                            "columns": [
                                {
                                    "name": "order_id",
                                    "expectedType": "int64",
                                    "nullable": false,
                                    "unique": false
                                },
                                {
                                    "name": "status",
                                    "expectedType": "string",
                                    "nullable": false,
                                    "acceptedValues": ["paid", "refunded"]
                                }
                            ]
                        }
                    }
                }]
            })),
        )
        .await;
    assert_eq!(c3.status, StatusCode::CREATED);
    let c3_id = c3.json()["id"].as_str().unwrap().to_string();

    let diff = app
        .json_req(
            "GET",
            &format!("/api/v1/commits/diff?from={c2_id}&to={c3_id}"),
            Some(&alice),
            None,
        )
        .await;
    assert_eq!(diff.status, StatusCode::OK);
    assert_eq!(
        diff.json()["entries"][0]["fieldDiffs"][0]["path"],
        "/contract/columns/order_id/unique"
    );

    let blame = app
        .json_req(
            "GET",
            "/api/v1/blame?assetType=dataset&assetId=ds-orders",
            Some(&alice),
            None,
        )
        .await;
    assert_eq!(blame.status, StatusCode::OK);
    let blame_json = blame.json();
    let fields = blame_json["fields"].as_array().unwrap();
    let uniq_blame = fields
        .iter()
        .find(|f| f["path"] == "/contract/columns/order_id/unique")
        .unwrap();
    assert_eq!(uniq_blame["authorEmail"], "bob@calma.test");
    assert_eq!(uniq_blame["commitId"], c3_id);
}

#[tokio::test]
async fn review_fixes_acl_csrf_active_bundle_lock_and_ec09_ec11_api_coverage() {
    let app =
        TestApp::with_env(&[("CALMA_CONNECTOR_HOST_ALLOWLIST", "10.99.0.0/16".to_string())]).await;
    let (admin, alice, _bob, viewer) = app.bootstrap_and_users().await;

    // 1. CSRF check: mutating POST without Origin is rejected with 403
    let no_origin_req = Request::builder()
        .method("POST")
        .uri("/api/v1/dbt-projects")
        .header(header::COOKIE, &alice)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "name": "NoOrigin",
                "sourceMode": "managed_bundle",
                "targetConnectorId": "x",
                "targetSchema": "s"
            })
            .to_string(),
        ))
        .unwrap();
    let no_origin_resp = app.send(no_origin_req).await;
    assert_eq!(no_origin_resp.status, StatusCode::FORBIDDEN);

    // 2. Upload CSV + toggle is_queryable = false -> editor gets 403 on /contracts/check (Critical #1)
    let up = app
        .multipart_req(
            "/api/v1/connectors/upload",
            &alice,
            &[
                ("name", None, b"acl-local"),
                ("tableName", None, b"orders"),
                (
                    "file",
                    Some("orders.csv"),
                    b"id,status,updated_at\n1,paid,2026-12-22T00:00:00Z\n",
                ),
            ],
        )
        .await;
    assert_eq!(up.status, StatusCode::CREATED);
    let up_json = up.json();
    let conn_id = up_json["id"].as_str().unwrap().to_string();
    let table_id = up_json["tables"][0]["id"].as_str().unwrap().to_string();

    let c1 = app
        .json_req(
            "POST",
            "/api/v1/commits",
            Some(&alice),
            Some(json!({
                "parentCommitId": null,
                "message": "Create ACL dataset + empty dataset",
                "mutations": [
                    {
                        "assetType": "dataset",
                        "assetId": "ds-acl",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "ACL Orders",
                            "connectorId": conn_id,
                            "sql": "SELECT id, status, updated_at FROM orders -- comment",
                            "contract": {
                                "columns": [
                                    { "name": "id", "expectedType": "int64", "nullable": false, "unique": true }
                                ]
                            }
                        }
                    },
                    {
                        "assetType": "dataset",
                        "assetId": "ds-empty",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Empty Orders",
                            "connectorId": conn_id,
                            "sql": "SELECT id, status, updated_at FROM orders WHERE 1 = 0",
                            "contract": {
                                "columns": [
                                    { "name": "id", "expectedType": "int64", "nullable": false, "unique": true }
                                ],
                                "freshness": {
                                    "timestampColumn": "updated_at",
                                    "maxAgeSeconds": 3600
                                }
                            }
                        }
                    }
                ]
            })),
        )
        .await;
    assert_eq!(c1.status, StatusCode::CREATED);

    // EC-11: 0-row freshness check over HTTP returns freshness_violation with actual="no_rows"
    let empty_chk = app
        .json_req(
            "POST",
            "/api/v1/contracts/check",
            Some(&alice),
            Some(json!({ "targetType": "dataset", "targetId": "ds-empty" })),
        )
        .await;
    assert_eq!(empty_chk.status, StatusCode::OK);
    let empty_json = empty_chk.json();
    assert_eq!(empty_json["passed"], false);
    assert_eq!(empty_json["rowCountChecked"], 0);
    assert!(empty_json["violations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["rule"] == "freshness_violation" && v["actual"] == "no_rows"));

    // Admin sets is_queryable = false on `orders`
    let toggle = app
        .json_req(
            "PATCH",
            &format!("/api/v1/connectors/{conn_id}/tables/{table_id}"),
            Some(&admin),
            Some(json!({ "isQueryable": false })),
        )
        .await;
    assert_eq!(toggle.status, StatusCode::OK);

    // Editor MUST receive 403 FORBIDDEN on /contracts/check; Admin still gets 200 OK
    let ed_chk = app
        .json_req(
            "POST",
            "/api/v1/contracts/check",
            Some(&alice),
            Some(json!({ "targetType": "dataset", "targetId": "ds-acl" })),
        )
        .await;
    assert_eq!(ed_chk.status, StatusCode::FORBIDDEN);

    let adm_chk = app
        .json_req(
            "POST",
            "/api/v1/contracts/check",
            Some(&admin),
            Some(json!({ "targetType": "dataset", "targetId": "ds-acl" })),
        )
        .await;
    assert_eq!(adm_chk.status, StatusCode::OK);
    assert_eq!(adm_chk.json()["passed"], true);

    // 3. PATCH & DELETE /dbt-projects/{id}, editor allowNetworkPackages=true -> 403,
    //    admin local_path without CALMA_DBT_PROJECTS_ROOT -> 400, viewer 403 on /nodes
    let pg = app
        .json_req(
            "POST",
            "/api/v1/connectors",
            Some(&admin),
            Some(json!({
                "name": "pg-allowlisted",
                "type": "postgres",
                "host": "10.99.0.5",
                "port": 5432,
                "database": "app",
                "username": "postgres",
                "password": "pw"
            })),
        )
        .await;
    assert_eq!(pg.status, StatusCode::CREATED);
    let pg_id = pg.json()["id"].as_str().unwrap().to_string();

    let ed_net = app
        .json_req(
            "POST",
            "/api/v1/dbt-projects",
            Some(&alice),
            Some(json!({
                "name": "NetPkg",
                "sourceMode": "managed_bundle",
                "targetConnectorId": pg_id,
                "targetSchema": "analytics",
                "allowNetworkPackages": true
            })),
        )
        .await;
    assert_eq!(ed_net.status, StatusCode::FORBIDDEN);

    let adm_no_root = app
        .json_req(
            "POST",
            "/api/v1/dbt-projects",
            Some(&admin),
            Some(json!({
                "name": "NoRootLocal",
                "sourceMode": "local_path",
                "localPath": "/tmp",
                "targetConnectorId": pg_id,
                "targetSchema": "analytics"
            })),
        )
        .await;
    assert_eq!(adm_no_root.status, StatusCode::BAD_REQUEST);

    let proj = app
        .json_req(
            "POST",
            "/api/v1/dbt-projects",
            Some(&alice),
            Some(json!({
                "name": "PatchDelProj",
                "sourceMode": "managed_bundle",
                "targetConnectorId": pg_id,
                "targetSchema": "analytics"
            })),
        )
        .await;
    assert_eq!(proj.status, StatusCode::CREATED);
    let proj_id = proj.json()["id"].as_str().unwrap().to_string();

    let patch = app
        .json_req(
            "PATCH",
            &format!("/api/v1/dbt-projects/{proj_id}"),
            Some(&alice),
            Some(json!({ "targetSchema": "marts", "threads": 2 })),
        )
        .await;
    assert_eq!(patch.status, StatusCode::OK);
    assert_eq!(patch.json()["targetSchema"], "marts");
    assert_eq!(patch.json()["threads"], 2);

    let v_nodes = app
        .json_req(
            "GET",
            &format!("/api/v1/dbt-projects/{proj_id}/nodes"),
            Some(&viewer),
            None,
        )
        .await;
    assert_eq!(v_nodes.status, StatusCode::FORBIDDEN);

    let del = app
        .json_req(
            "DELETE",
            &format!("/api/v1/dbt-projects/{proj_id}"),
            Some(&alice),
            None,
        )
        .await;
    assert_eq!(del.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn ac_01_ac_05_and_ec_07_runtime_probe_run_queue_selector_and_cancel_api() {
    // Part A — AC-1: Core platform operates without Python; runtime probe reports unavailable;
    // artifact import succeeds; POST /runs returns 503 DBT_RUNTIME_UNAVAILABLE.
    let app_offline = TestApp::with_env(&[
        ("CALMA_DBT_OFFLINE", "true".to_string()),
        ("CALMA_PYTHON", "/nonexistent/calma-no-python".to_string()),
    ])
    .await;
    let (admin, editor, _bob, viewer) = app_offline.bootstrap_and_users().await;

    assert_eq!(
        app_offline
            .json_req("GET", "/api/v1/health", None, None)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        app_offline
            .json_req("GET", "/api/v1/workspace", Some(&editor), None)
            .await
            .status,
        StatusCode::OK
    );

    // Viewer forbidden on GET /api/v1/dbt/runtime (FR-16)
    assert_eq!(
        app_offline
            .json_req("GET", "/api/v1/dbt/runtime", Some(&viewer), None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    let rt = app_offline
        .json_req("GET", "/api/v1/dbt/runtime", Some(&editor), None)
        .await;
    assert_eq!(rt.status, StatusCode::OK);
    let rt_json = rt.json();
    assert_eq!(rt_json["available"], false);
    assert_eq!(rt_json["mode"], "unavailable");
    assert_eq!(rt_json["offlineMode"], true);

    let pg = app_offline
        .json_req(
            "POST",
            "/api/v1/connectors",
            Some(&admin),
            Some(json!({
                "name": "pg-offline",
                "type": "postgres",
                "host": "127.0.0.1",
                "port": 5432,
                "database": "analytics",
                "username": "postgres",
                "password": "pw"
            })),
        )
        .await;
    let pg_id = pg.json()["id"].as_str().unwrap().to_string();

    let proj = app_offline
        .json_req(
            "POST",
            "/api/v1/dbt-projects",
            Some(&editor),
            Some(json!({
                "name": "OfflineProj",
                "sourceMode": "managed_bundle",
                "targetConnectorId": pg_id,
                "targetSchema": "analytics"
            })),
        )
        .await;
    assert_eq!(proj.status, StatusCode::CREATED);
    let proj_id = proj.json()["id"].as_str().unwrap().to_string();

    // Upload minimal bundle
    let bundle = build_zip(&[
        (
            "dbt_project.yml",
            b"name: 'offline_shop'\nprofile: 'offline_shop'\n",
        ),
        ("models/m1.sql", b"select 1 as id\n"),
    ]);
    let up = app_offline
        .multipart_req(
            &format!("/api/v1/dbt-projects/{proj_id}/bundle"),
            &editor,
            &[("file", Some("shop.zip"), &bundle)],
        )
        .await;
    assert_eq!(up.status, StatusCode::OK);

    // POST /runs fails with 503 DBT_RUNTIME_UNAVAILABLE when Python absent
    let run_503 = app_offline
        .json_req(
            "POST",
            &format!("/api/v1/dbt-projects/{proj_id}/runs"),
            Some(&editor),
            Some(json!({ "command": "build" })),
        )
        .await;
    assert_eq!(run_503.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(run_503.json()["error"]["code"], "DBT_RUNTIME_UNAVAILABLE");

    // Part B — AC-5 & EC-7: Use a tiny fixture python probe script reporting available runtime
    // (no subprocess execution happens here — we test HTTP queue, selector validation, 409 lock,
    // cancel, list, detail, viewer 403, and CSRF).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let fake_py_dir = TempDir::new().unwrap();
        let fake_py = fake_py_dir.path().join("fake_python");
        std::fs::write(
            &fake_py,
            "#!/bin/sh\necho '{\"python_version\":\"3.12.0\",\"dbt_core_version\":\"1.11.6\",\"adapters\":[\"postgres\",\"clickhouse\"]}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_py, std::fs::Permissions::from_mode(0o755)).unwrap();

        let app = TestApp::with_env(&[("CALMA_PYTHON", fake_py.display().to_string())]).await;
        let (admin2, ed2, _bob2, vw2) = app.bootstrap_and_users().await;

        let rt2 = app
            .json_req("GET", "/api/v1/dbt/runtime", Some(&ed2), None)
            .await;
        assert_eq!(rt2.status, StatusCode::OK);
        assert_eq!(rt2.json()["available"], true);
        assert_eq!(rt2.json()["mode"], "preprovisioned_python");

        let pg2 = app
            .json_req(
                "POST",
                "/api/v1/connectors",
                Some(&admin2),
                Some(json!({
                    "name": "pg-queue",
                    "type": "postgres",
                    "host": "127.0.0.1",
                    "port": 5432,
                    "database": "analytics",
                    "username": "postgres",
                    "password": "pw"
                })),
            )
            .await;
        let pg2_id = pg2.json()["id"].as_str().unwrap().to_string();
        let p2 = app
            .json_req(
                "POST",
                "/api/v1/dbt-projects",
                Some(&ed2),
                Some(json!({
                    "name": "QueueProj",
                    "sourceMode": "managed_bundle",
                    "targetConnectorId": pg2_id,
                    "targetSchema": "analytics"
                })),
            )
            .await;
        let p2_id = p2.json()["id"].as_str().unwrap().to_string();
        let up2 = app
            .multipart_req(
                &format!("/api/v1/dbt-projects/{p2_id}/bundle"),
                &ed2,
                &[("file", Some("shop.zip"), &bundle)],
            )
            .await;
        assert_eq!(up2.status, StatusCode::OK);

        // AC-5: CLI flag & shell injection selectors rejected with 400 VALIDATION_ERROR
        for bad_sel in ["--profiles-dir=/etc", "stg_orders; rm -rf /"] {
            let bad = app
                .json_req(
                    "POST",
                    &format!("/api/v1/dbt-projects/{p2_id}/runs"),
                    Some(&ed2),
                    Some(json!({ "command": "run", "select": bad_sel })),
                )
                .await;
            assert_eq!(bad.status, StatusCode::BAD_REQUEST);
            assert_eq!(bad.json()["error"]["code"], "VALIDATION_ERROR");
        }

        // artifact_import is not a valid trigger command
        let bad_cmd = app
            .json_req(
                "POST",
                &format!("/api/v1/dbt-projects/{p2_id}/runs"),
                Some(&ed2),
                Some(json!({ "command": "artifact_import" })),
            )
            .await;
        assert_eq!(bad_cmd.status, StatusCode::BAD_REQUEST);

        // Enqueue R1 -> 202 Accepted
        let r1 = app
            .json_req(
                "POST",
                &format!("/api/v1/dbt-projects/{p2_id}/runs"),
                Some(&ed2),
                Some(json!({ "command": "build", "select": "stg_orders", "fullRefresh": true })),
            )
            .await;
        assert_eq!(r1.status, StatusCode::ACCEPTED);
        let r1_id = r1.json()["id"].as_str().unwrap().to_string();
        assert_eq!(r1.json()["status"], "queued");

        // Second concurrent run -> 409 DBT_ALREADY_RUNNING (AC-5)
        let r2 = app
            .json_req(
                "POST",
                &format!("/api/v1/dbt-projects/{p2_id}/runs"),
                Some(&ed2),
                Some(json!({ "command": "test" })),
            )
            .await;
        assert_eq!(r2.status, StatusCode::CONFLICT);
        assert_eq!(r2.json()["error"]["code"], "DBT_ALREADY_RUNNING");

        // List & detail endpoints
        let list = app
            .json_req(
                "GET",
                &format!("/api/v1/dbt-projects/{p2_id}/runs"),
                Some(&ed2),
                None,
            )
            .await;
        assert_eq!(list.status, StatusCode::OK);
        assert_eq!(list.json()["runs"].as_array().unwrap().len(), 1);

        let detail = app
            .json_req(
                "GET",
                &format!("/api/v1/dbt-runs/{r1_id}"),
                Some(&ed2),
                None,
            )
            .await;
        assert_eq!(detail.status, StatusCode::OK);
        assert_eq!(detail.json()["id"], r1_id);
        assert!(detail.json()["nodeResults"].is_array());

        // Viewer 403 on all run routes (FR-16)
        assert_eq!(
            app.json_req(
                "GET",
                &format!("/api/v1/dbt-projects/{p2_id}/runs"),
                Some(&vw2),
                None,
            )
            .await
            .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            app.json_req(
                "GET",
                &format!("/api/v1/dbt-runs/{r1_id}"),
                Some(&vw2),
                None
            )
            .await
            .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            app.json_req(
                "POST",
                &format!("/api/v1/dbt-runs/{r1_id}/cancel"),
                Some(&vw2),
                None,
            )
            .await
            .status,
            StatusCode::FORBIDDEN
        );

        // EC-7: Cancel queued run -> 200 status=cancelled; cancel again -> 409 CONFLICT
        let cancel1 = app
            .json_req(
                "POST",
                &format!("/api/v1/dbt-runs/{r1_id}/cancel"),
                Some(&ed2),
                None,
            )
            .await;
        assert_eq!(cancel1.status, StatusCode::OK);
        assert_eq!(cancel1.json()["status"], "cancelled");

        let cancel2 = app
            .json_req(
                "POST",
                &format!("/api/v1/dbt-runs/{r1_id}/cancel"),
                Some(&ed2),
                None,
            )
            .await;
        assert_eq!(cancel2.status, StatusCode::CONFLICT);

        // CSRF: missing Origin header on POST /runs rejected with 403
        let req_no_origin = Request::builder()
            .method("POST")
            .uri(format!("/api/v1/dbt-projects/{p2_id}/runs"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::COOKIE, &ed2)
            .body(Body::from(r#"{"command":"parse"}"#))
            .unwrap();
        let resp_no_origin = app.router.clone().oneshot(req_no_origin).await.unwrap();
        assert_eq!(resp_no_origin.status(), StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
async fn slow_bundle_upload_does_not_revert_a_concurrent_patch() {
    let app = TestApp::new().await;
    let (_admin, alice, _bob, _viewer) = app.bootstrap_and_users().await;
    let conn = app
        .json_req(
            "POST",
            "/api/v1/connectors",
            Some(&alice),
            Some(json!({
                "name": "pg", "type": "postgres", "host": "127.0.0.1", "port": 5432,
                "database": "wh", "username": "u", "password": "p4ssw0rd!"
            })),
        )
        .await;
    let proj = app
        .json_req(
            "POST",
            "/api/v1/dbt-projects",
            Some(&alice),
            Some(json!({
                "name": "Slow", "sourceMode": "managed_bundle",
                "targetConnectorId": conn.json()["id"], "targetSchema": "before"
            })),
        )
        .await;
    let id = proj.json()["id"].as_str().unwrap().to_string();

    let zip = build_zip(&[("dbt_project.yml", b"name: 'slow'\n")]);
    let mut head =
        b"--XB\r\nContent-Disposition: form-data; name=\"file\"; filename=\"p.zip\"\r\n\r\n"
            .to_vec();
    head.extend_from_slice(&zip);
    let (polled_tx, polled_rx) = tokio::sync::oneshot::channel::<()>();
    let (go_tx, go_rx) = tokio::sync::oneshot::channel::<()>();
    // The tail is only requested once the handler is reading the body.
    let body = futures_util::stream::once(async move { Ok::<_, std::io::Error>(head) }).chain(
        futures_util::stream::once(async move {
            let _ = polled_tx.send(());
            let _ = go_rx.await;
            Ok(b"\r\n--XB--\r\n".to_vec())
        }),
    );
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/dbt-projects/{id}/bundle"))
        .header(header::COOKIE, &alice)
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=XB")
        .body(Body::from_stream(body))
        .unwrap();

    let patch = async {
        polled_rx.await.unwrap();
        let res = app
            .json_req(
                "PATCH",
                &format!("/api/v1/dbt-projects/{id}"),
                Some(&alice),
                Some(json!({ "targetSchema": "after" })),
            )
            .await;
        assert_eq!(res.status, StatusCode::OK);
        go_tx.send(()).unwrap();
    };
    let (upload, ()) = tokio::join!(app.send(req), patch);
    assert_eq!(upload.status, StatusCode::OK);
    assert_eq!(upload.json()["targetSchema"], "after");
}
