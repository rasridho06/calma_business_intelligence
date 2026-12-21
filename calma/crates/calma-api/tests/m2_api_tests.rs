//! Calma Spec 01 — Milestone M2 API tests (no container required).
//!
//! Covers `AC-6` (multi-table streaming CSV/Parquet ingestion via DataFusion),
//! `EC-4` (oversized and malformed CSV uploads, path-traversal safety), and
//! (added in Task 6) the guarded SQL query plane, RBAC, caps, and table toggle.

use std::collections::HashMap;
use std::path::PathBuf;

use axum::body::Body;
use axum::http::{header, HeaderValue, Request, StatusCode};
use axum::Router;
use calma_api::{build_api_router, hash_bootstrap_token, AppState};
use calma_auth::LoginRateLimiter;
use calma_core::{AppConfig, SecretCipher};
use calma_store::SqliteStore;
use tempfile::TempDir;
use tower::ServiceExt;

const BOOTSTRAP_TOKEN: &str = "m2-test-bootstrap-token";
const MASTER_KEY_HEX: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
const ORIGIN: &str = "http://localhost:8080";

struct TestApp {
    dir: TempDir,
    router: Router,
}

struct TestResponse {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

impl TestResponse {
    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|err| {
            panic!(
                "response body must be JSON ({err}): {}",
                String::from_utf8_lossy(&self.body)
            )
        })
    }
}

impl TestApp {
    async fn with_env(extra: &[(&str, &str)]) -> Self {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("calma.db");
        let store = SqliteStore::connect(&db_path).await.expect("store");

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
            env.insert((*k).to_string(), (*v).to_string());
        }

        let config = AppConfig::from_env_map(&env).expect("config");
        let cipher = SecretCipher::from_key_bytes(config.master_key);
        let rate_limiter = LoginRateLimiter::new(5, 900);
        let token_hash = Some(hash_bootstrap_token(BOOTSTRAP_TOKEN));
        let state = AppState::new(config, store, cipher, rate_limiter, token_hash);
        let router = build_api_router(state);

        Self { dir, router }
    }

    fn data_dir(&self) -> PathBuf {
        self.dir.path().to_path_buf()
    }

    async fn send(&self, req: Request<Body>) -> TestResponse {
        let resp = self.router.clone().oneshot(req).await.expect("oneshot");
        let status = resp.status();
        let headers = resp.headers().clone();
        let body = axum::body::to_bytes(resp.into_body(), 16 * 1024 * 1024)
            .await
            .expect("body bytes")
            .to_vec();
        TestResponse {
            status,
            headers,
            body,
        }
    }

    async fn post_json(
        &self,
        path: &str,
        body: serde_json::Value,
        cookie: Option<&str>,
    ) -> TestResponse {
        let mut builder = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, ORIGIN);
        if let Some(c) = cookie {
            builder = builder.header(header::COOKIE, c);
        }
        let req = builder
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        self.send(req).await
    }

    async fn patch_json(
        &self,
        path: &str,
        body: serde_json::Value,
        cookie: Option<&str>,
    ) -> TestResponse {
        let mut builder = Request::builder()
            .method("PATCH")
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, ORIGIN);
        if let Some(c) = cookie {
            builder = builder.header(header::COOKIE, c);
        }
        let req = builder
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        self.send(req).await
    }

    async fn get(&self, path: &str, cookie: Option<&str>) -> TestResponse {
        let mut builder = Request::builder().method("GET").uri(path);
        if let Some(c) = cookie {
            builder = builder.header(header::COOKIE, c);
        }
        let req = builder.body(Body::empty()).unwrap();
        self.send(req).await
    }

    async fn post_multipart(
        &self,
        path: &str,
        boundary: &str,
        payload: Vec<u8>,
        cookie: &str,
    ) -> TestResponse {
        let content_type = format!("multipart/form-data; boundary={boundary}");
        let req = Request::builder()
            .method("POST")
            .uri(path)
            .header(
                header::CONTENT_TYPE,
                HeaderValue::from_str(&content_type).unwrap(),
            )
            .header(header::ORIGIN, ORIGIN)
            .header(header::COOKIE, cookie)
            .body(Body::from(payload))
            .unwrap();
        self.send(req).await
    }

    async fn bootstrap_admin_cookie(&self) -> String {
        let boot = self
            .post_json(
                "/api/v1/auth/bootstrap",
                serde_json::json!({
                    "bootstrapToken": BOOTSTRAP_TOKEN,
                    "email": "admin@example.com",
                    "name": "Admin",
                    "password": "very-strong-admin-password-123"
                }),
                None,
            )
            .await;
        assert_eq!(boot.status, StatusCode::CREATED);

        let login = self
            .post_json(
                "/api/v1/auth/login",
                serde_json::json!({
                    "email": "admin@example.com",
                    "password": "very-strong-admin-password-123"
                }),
                None,
            )
            .await;
        assert_eq!(login.status, StatusCode::OK);
        extract_session_cookie(&login.headers)
    }

    async fn create_user_cookie(&self, admin_cookie: &str, email: &str, role: &str) -> String {
        let create = self
            .post_json(
                "/api/v1/users",
                serde_json::json!({
                    "email": email,
                    "name": role,
                    "password": "very-strong-user-password-123",
                    "role": role
                }),
                Some(admin_cookie),
            )
            .await;
        assert_eq!(create.status, StatusCode::CREATED);

        let login = self
            .post_json(
                "/api/v1/auth/login",
                serde_json::json!({
                    "email": email,
                    "password": "very-strong-user-password-123"
                }),
                None,
            )
            .await;
        assert_eq!(login.status, StatusCode::OK);
        extract_session_cookie(&login.headers)
    }
}

fn extract_session_cookie(headers: &axum::http::HeaderMap) -> String {
    let raw = headers
        .get(header::SET_COOKIE)
        .expect("Set-Cookie header")
        .to_str()
        .unwrap();
    raw.split(';').next().unwrap().to_string()
}

fn build_multipart_body(
    boundary: &str,
    fields: &[(&str, &str)],
    file: (&str, &str, &[u8]),
) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, value) in fields {
        out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        out.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
        );
        out.extend_from_slice(value.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    let (field_name, filename, bytes) = file;
    out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    out.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"{field_name}\"; filename=\"{filename}\"\r\nContent-Type: text/csv\r\n\r\n"
        )
        .as_bytes(),
    );
    out.extend_from_slice(bytes);
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    out
}

#[tokio::test]
async fn ac_6_multi_table_streaming_csv_ingestion_materializes_parquet_and_counts_10000_rows() {
    let app = TestApp::with_env(&[]).await;
    let admin_cookie = app.bootstrap_admin_cookie().await;
    let editor_cookie = app
        .create_user_cookie(&admin_cookie, "editor@example.com", "editor")
        .await;

    // Generate a 10,000-row CSV for the first table (`AC-6`).
    let mut csv1 = String::from("id,amount,region\n");
    for i in 1..=10_000 {
        let region = if i % 2 == 0 { "north" } else { "south" };
        csv1.push_str(&format!("{i},{},{region}\n", i * 10));
    }

    let boundary = "----calma-m2-boundary-1";
    let body1 = build_multipart_body(
        boundary,
        &[("name", "Sales CSV Bundle"), ("tableName", "orders")],
        ("file", "../../traversal/orders.csv", csv1.as_bytes()),
    );

    let resp1 = app
        .post_multipart("/api/v1/connectors/upload", boundary, body1, &editor_cookie)
        .await;
    assert_eq!(resp1.status, StatusCode::CREATED, "{:?}", resp1.json());
    let dto1 = resp1.json();
    let connector_id = dto1["id"].as_str().expect("connector id").to_string();
    assert_eq!(dto1["type"], "local_file");
    assert_eq!(dto1["status"], "connected");
    let tables1 = dto1["tables"].as_array().expect("tables array");
    assert_eq!(tables1.len(), 1);
    assert_eq!(tables1[0]["name"], "orders");
    assert_eq!(tables1[0]["tableType"], "parquet");
    assert_eq!(tables1[0]["rowCount"], 10_000);
    assert_eq!(tables1[0]["isQueryable"], true);

    // Upload a second CSV into the SAME `local_file` connector (`connectorId`).
    let csv2 = b"customer_id,country\n1,ID\n2,SG\n3,MY\n";
    let body2 = build_multipart_body(
        boundary,
        &[("connectorId", &connector_id), ("tableName", "customers")],
        ("file", "customers.csv", csv2),
    );
    let resp2 = app
        .post_multipart("/api/v1/connectors/upload", boundary, body2, &editor_cookie)
        .await;
    assert_eq!(resp2.status, StatusCode::CREATED, "{:?}", resp2.json());
    let dto2 = resp2.json();
    assert_eq!(dto2["id"], connector_id);
    let tables2 = dto2["tables"].as_array().expect("tables array");
    assert_eq!(tables2.len(), 2);

    // Verify both Parquet files exist under `CALMA_DATA_DIR/parquet/<connector_id>/`.
    let parquet_dir = app.data_dir().join("parquet").join(&connector_id);
    let parquet_files: Vec<_> = std::fs::read_dir(&parquet_dir)
        .expect("parquet dir")
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("parquet"))
        .collect();
    assert_eq!(parquet_files.len(), 2);

    // Client-supplied traversal name MUST NOT exist anywhere under uploads/.
    let uploads_dir = app.data_dir().join("uploads");
    let leftover_uploads: Vec<_> = std::fs::read_dir(&uploads_dir)
        .expect("uploads dir")
        .filter_map(Result::ok)
        .collect();
    assert!(
        leftover_uploads.is_empty(),
        "temp upload files must be cleaned up"
    );

    // GET /api/v1/connectors returns the connector with both tables populated.
    let list = app.get("/api/v1/connectors", Some(&editor_cookie)).await;
    assert_eq!(list.status, StatusCode::OK);
    let list_json = list.json();
    assert_eq!(list_json.as_array().unwrap().len(), 1);
    assert_eq!(list_json[0]["tables"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn ec_4_oversized_upload_aborts_with_413_and_deletes_partial_file() {
    let app = TestApp::with_env(&[("CALMA_MAX_UPLOAD_BYTES", "256")]).await;
    let admin_cookie = app.bootstrap_admin_cookie().await;

    let big_csv = format!("id,val\n{}", "1,abcdefghij\n".repeat(40));
    let boundary = "----calma-m2-boundary-2";
    let body = build_multipart_body(
        boundary,
        &[("name", "Too Big"), ("tableName", "big")],
        ("file", "big.csv", big_csv.as_bytes()),
    );

    let resp = app
        .post_multipart("/api/v1/connectors/upload", boundary, body, &admin_cookie)
        .await;
    assert_eq!(resp.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(resp.json()["error"]["code"], "BYTE_LIMIT_EXCEEDED");

    let uploads_dir = app.data_dir().join("uploads");
    let remaining: Vec<_> = std::fs::read_dir(&uploads_dir)
        .expect("uploads dir")
        .filter_map(Result::ok)
        .collect();
    assert!(
        remaining.is_empty(),
        "partial temp file must be deleted on 413"
    );
}

#[tokio::test]
async fn ec_4_malformed_utf8_csv_returns_400_with_line_details() {
    let app = TestApp::with_env(&[]).await;
    let admin_cookie = app.bootstrap_admin_cookie().await;

    let boundary = "----calma-m2-boundary-3";
    let bad_csv = b"id,name\n1,alice\n2,\xff\xfe\n";
    let body = build_multipart_body(
        boundary,
        &[("name", "Bad CSV"), ("tableName", "bad")],
        ("file", "bad.csv", bad_csv),
    );

    let resp = app
        .post_multipart("/api/v1/connectors/upload", boundary, body, &admin_cookie)
        .await;
    assert_eq!(resp.status, StatusCode::BAD_REQUEST);
    let json = resp.json();
    assert_eq!(json["error"]["code"], "VALIDATION_ERROR");
    let msg = json["error"]["message"].as_str().unwrap_or_default();
    assert!(msg.contains("line 3"), "expected line number in '{msg}'");
}

#[tokio::test]
async fn ac_7_guarded_query_plane_and_table_queryability_toggle() {
    let app = TestApp::with_env(&[]).await;
    let admin_cookie = app.bootstrap_admin_cookie().await;
    let editor_cookie = app
        .create_user_cookie(&admin_cookie, "editor@example.com", "editor")
        .await;
    let viewer_cookie = app
        .create_user_cookie(&admin_cookie, "viewer@example.com", "viewer")
        .await;

    let csv = b"id,amount\n1,10\n2,20\n3,30\n4,40\n";
    let boundary = "----calma-m2-query-boundary";
    let upload_body = build_multipart_body(
        boundary,
        &[("name", "Local Sales"), ("tableName", "orders")],
        ("file", "orders.csv", csv),
    );
    let uploaded = app
        .post_multipart(
            "/api/v1/connectors/upload",
            boundary,
            upload_body,
            &editor_cookie,
        )
        .await;
    assert_eq!(uploaded.status, StatusCode::CREATED);
    let dto = uploaded.json();
    let connector_id = dto["id"].as_str().unwrap().to_string();
    let table_id = dto["tables"][0]["id"].as_str().unwrap().to_string();

    // Editor executes a real read-only SELECT (`AC-7`).
    let ok = app
        .post_json(
            "/api/v1/query/execute",
            serde_json::json!({
                "connectorId": connector_id,
                "sql": "SELECT count(*) AS cnt FROM orders"
            }),
            Some(&editor_cookie),
        )
        .await;
    assert_eq!(ok.status, StatusCode::OK, "{:?}", ok.json());
    let ok_json = ok.json();
    assert_eq!(ok_json["rowCount"], 1);
    assert_eq!(ok_json["rows"][0][0], 4);
    assert_eq!(ok_json["columns"][0]["name"], "cnt");
    assert!(ok_json["elapsedMs"].is_u64());

    // Viewer gets 403 Forbidden (`FR-9`, `AC-4`).
    let viewer_resp = app
        .post_json(
            "/api/v1/query/execute",
            serde_json::json!({
                "connectorId": connector_id,
                "sql": "SELECT count(*) FROM orders"
            }),
            Some(&viewer_cookie),
        )
        .await;
    assert_eq!(viewer_resp.status, StatusCode::FORBIDDEN);

    // Mutations, multi-statement, EXPLAIN ANALYZE, and unparsable SQL -> 400 QUERY_NOT_READ_ONLY (`AC-7`, `AC-13`).
    for bad_sql in [
        "DROP TABLE orders",
        "SELECT 1; DELETE FROM orders",
        "EXPLAIN ANALYZE DELETE FROM orders",
        "SELEC ??? FROM !!!",
    ] {
        let resp = app
            .post_json(
                "/api/v1/query/execute",
                serde_json::json!({
                    "connectorId": connector_id,
                    "sql": bad_sql
                }),
                Some(&editor_cookie),
            )
            .await;
        assert_eq!(resp.status, StatusCode::BAD_REQUEST, "sql={bad_sql}");
        assert_eq!(
            resp.json()["error"]["code"],
            "QUERY_NOT_READ_ONLY",
            "sql={bad_sql}"
        );
    }

    // Unknown table fails closed with 403 for non-admin (`FR-10a.4`).
    let unknown_resp = app
        .post_json(
            "/api/v1/query/execute",
            serde_json::json!({
                "connectorId": connector_id,
                "sql": "SELECT * FROM ghost_table"
            }),
            Some(&editor_cookie),
        )
        .await;
    assert_eq!(unknown_resp.status, StatusCode::FORBIDDEN);

    // Editor cannot toggle is_queryable (admin only).
    let editor_toggle = app
        .patch_json(
            &format!("/api/v1/connectors/{connector_id}/tables/{table_id}"),
            serde_json::json!({ "isQueryable": false }),
            Some(&editor_cookie),
        )
        .await;
    assert_eq!(editor_toggle.status, StatusCode::FORBIDDEN);

    // Admin disables `orders` -> editor gets 403 (`AC-7`).
    let admin_toggle = app
        .patch_json(
            &format!("/api/v1/connectors/{connector_id}/tables/{table_id}"),
            serde_json::json!({ "isQueryable": false }),
            Some(&admin_cookie),
        )
        .await;
    assert_eq!(admin_toggle.status, StatusCode::OK);
    assert_eq!(admin_toggle.json()["isQueryable"], false);

    let blocked = app
        .post_json(
            "/api/v1/query/execute",
            serde_json::json!({
                "connectorId": connector_id,
                "sql": "SELECT * FROM orders"
            }),
            Some(&editor_cookie),
        )
        .await;
    assert_eq!(blocked.status, StatusCode::FORBIDDEN);

    // Admin can still query the disabled table.
    let admin_ok = app
        .post_json(
            "/api/v1/query/execute",
            serde_json::json!({
                "connectorId": connector_id,
                "sql": "SELECT count(*) AS cnt FROM orders"
            }),
            Some(&admin_cookie),
        )
        .await;
    assert_eq!(admin_ok.status, StatusCode::OK);
}

#[tokio::test]
async fn ec_5_query_row_truncation_and_byte_cap_are_enforced() {
    let app = TestApp::with_env(&[]).await;
    let admin_cookie = app.bootstrap_admin_cookie().await;

    let csv = b"id,note\n1,aaaaaaaaaa\n2,bbbbbbbbbb\n3,cccccccccc\n4,dddddddddd\n";
    let boundary = "----calma-m2-caps-boundary";
    let upload_body = build_multipart_body(
        boundary,
        &[("name", "Caps Data"), ("tableName", "items")],
        ("file", "items.csv", csv),
    );
    let uploaded = app
        .post_multipart(
            "/api/v1/connectors/upload",
            boundary,
            upload_body,
            &admin_cookie,
        )
        .await;
    assert_eq!(uploaded.status, StatusCode::CREATED);
    let connector_id = uploaded.json()["id"].as_str().unwrap().to_string();

    let truncated = app
        .post_json(
            "/api/v1/query/execute",
            serde_json::json!({
                "connectorId": connector_id,
                "sql": "SELECT id, note FROM items ORDER BY id",
                "maxRows": 2
            }),
            Some(&admin_cookie),
        )
        .await;
    assert_eq!(truncated.status, StatusCode::OK);
    let tj = truncated.json();
    assert_eq!(tj["rowCount"], 2);
    assert_eq!(tj["truncated"], true);

    let byte_limited = app
        .post_json(
            "/api/v1/query/execute",
            serde_json::json!({
                "connectorId": connector_id,
                "sql": "SELECT id, note FROM items ORDER BY id",
                "maxBytes": 10
            }),
            Some(&admin_cookie),
        )
        .await;
    assert_eq!(byte_limited.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(byte_limited.json()["error"]["code"], "BYTE_LIMIT_EXCEEDED");
}

#[tokio::test]
async fn ac_5_unreachable_connector_test_returns_200_error_and_zero_mock_tables() {
    let app = TestApp::with_env(&[]).await;
    let admin_cookie = app.bootstrap_admin_cookie().await;

    let created = app
        .post_json(
            "/api/v1/connectors",
            serde_json::json!({
                "name": "Unreachable PG",
                "type": "postgres",
                "host": "127.0.0.1",
                "port": 1,
                "database": "postgres",
                "username": "postgres",
                "password": "super-secret-password-never-leaked"
            }),
            Some(&admin_cookie),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED);
    let connector_id = created.json()["id"].as_str().unwrap().to_string();

    let tested = app
        .post_json(
            &format!("/api/v1/connectors/{connector_id}/test"),
            serde_json::json!({}),
            Some(&admin_cookie),
        )
        .await;
    assert_eq!(tested.status, StatusCode::OK);
    let body = tested.json();
    assert_eq!(body["success"], false);
    assert_eq!(body["status"], "error");
    assert_eq!(body["tables"].as_array().unwrap().len(), 0);
    let err_msg = body["error"].as_str().unwrap_or_default();
    assert!(!err_msg.is_empty(), "must include real connection error");
    assert!(
        !err_msg.contains("super-secret-password-never-leaked"),
        "secret must never leak into error message"
    );
}
