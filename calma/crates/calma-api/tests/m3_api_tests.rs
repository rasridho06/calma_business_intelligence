//! Calma Spec 01 — Milestone M3 Sync Pipeline API tests.
//!
//! Covers `FR-6` (audit logging & connector delete referential integrity),
//! `FR-11` (type & identifier validation, `excludeColumns`), `FR-12` (defaults,
//! `deletesPropagated`, `202 Accepted` / `409 SYNC_ALREADY_RUNNING`), and RBAC
//! (`401` anonymous, `403` viewer, `200`/`201`/`202`/`204` editor/admin).
//!
//! Drives the real router against a real SQLite store in a temp directory —
//! no mocked store (`NFR-9`).

use std::collections::HashMap;

use axum::body::Body;
use axum::http::{header, HeaderValue, Request, StatusCode};
use axum::Router;
use calma_api::{build_api_router, hash_bootstrap_token, AppState};
use calma_auth::LoginRateLimiter;
use calma_core::{AppConfig, SecretCipher};
use calma_store::{
    AuditRepo, ConnectorRepo, DiscoveredColumn, DiscoveredTable, SqliteStore, SyncRepo,
};
use serde_json::json;
use tempfile::TempDir;
use tower::ServiceExt;

const BOOTSTRAP_TOKEN: &str = "m3-test-bootstrap-token";
const MASTER_KEY_HEX: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
const ORIGIN: &str = "http://localhost:8080";

struct TestApp {
    _dir: TempDir,
    state: AppState,
    router: Router,
}

struct TestResponse {
    status: StatusCode,
    body: Vec<u8>,
    headers: axum::http::HeaderMap,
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

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }
}

impl TestApp {
    async fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("calma.db");
        let store = SqliteStore::connect(&db_path)
            .await
            .expect("store must open");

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

        Self {
            _dir: dir,
            state,
            router,
        }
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
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body must be readable")
            .to_vec();
        TestResponse {
            status,
            body,
            headers,
        }
    }

    async fn bootstrap_admin(&self) -> String {
        let resp = self
            .send(json_request(
                "POST",
                "/api/v1/auth/bootstrap",
                json!({
                    "email": "admin@example.com",
                    "name": "Admin User",
                    "password": "StrongPass!2026",
                    "bootstrapToken": BOOTSTRAP_TOKEN,
                }),
            ))
            .await;
        assert_eq!(resp.status, StatusCode::CREATED, "{}", resp.text());
        self.login("admin@example.com", "StrongPass!2026").await
    }

    async fn login(&self, email: &str, password: &str) -> String {
        let resp = self
            .send(json_request(
                "POST",
                "/api/v1/auth/login",
                json!({ "email": email, "password": password }),
            ))
            .await;
        assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
        resp.headers
            .get(header::SET_COOKIE)
            .expect("login must set cookie")
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .trim()
            .to_string()
    }

    async fn create_user(&self, admin_cookie: &str, email: &str, role: &str) -> String {
        let resp = self
            .send(authed_json(
                "POST",
                "/api/v1/users",
                admin_cookie,
                json!({
                    "email": email,
                    "name": format!("{role} user"),
                    "password": "RolePass!2026",
                    "role": role,
                }),
            ))
            .await;
        assert_eq!(resp.status, StatusCode::CREATED, "{}", resp.text());
        self.login(email, "RolePass!2026").await
    }

    async fn create_connector(
        &self,
        cookie: &str,
        name: &str,
        connector_type: &str,
        port: Option<u16>,
    ) -> String {
        let mut payload = json!({
            "name": name,
            "type": connector_type,
        });
        if connector_type != "local_file" {
            payload["host"] = json!("db.internal");
            payload["port"] = json!(port.unwrap_or(5432));
            payload["database"] = json!("appdb");
            payload["username"] = json!("calma");
            payload["password"] = json!("secret-pass");
        }
        let resp = self
            .send(authed_json("POST", "/api/v1/connectors", cookie, payload))
            .await;
        assert_eq!(resp.status, StatusCode::CREATED, "{}", resp.text());
        resp.json()["id"].as_str().unwrap().to_string()
    }

    async fn seed_cached_pg_table(
        &self,
        connector_id: &str,
        schema: &str,
        table: &str,
        columns: Vec<DiscoveredColumn>,
    ) {
        self.state
            .store()
            .replace_discovered_tables(
                connector_id,
                &[DiscoveredTable {
                    id: uuid::Uuid::new_v4().to_string(),
                    connector_id: connector_id.to_string(),
                    schema_name: schema.to_string(),
                    name: table.to_string(),
                    table_type: "table".to_string(),
                    file_path: None,
                    is_queryable: true,
                    row_count: Some(10),
                    columns,
                    updated_at: "2026-12-21T00:00:00.000Z".to_string(),
                }],
            )
            .await
            .expect("seed discovered table");
    }

    async fn create_pipeline(&self, cookie: &str, payload: serde_json::Value) -> TestResponse {
        self.send(authed_json(
            "POST",
            "/api/v1/sync-pipelines",
            cookie,
            payload,
        ))
        .await
    }
}

fn json_request(method: &str, uri: &str, body: serde_json::Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn empty_request(method: &str, uri: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .unwrap()
}

fn with_cookie(mut request: Request<Body>, cookie: &str) -> Request<Body> {
    request
        .headers_mut()
        .insert(header::COOKIE, HeaderValue::from_str(cookie).unwrap());
    request
}

fn authed_json(method: &str, uri: &str, cookie: &str, body: serde_json::Value) -> Request<Body> {
    let mut req = with_cookie(json_request(method, uri, body), cookie);
    req.headers_mut()
        .insert(header::ORIGIN, HeaderValue::from_static(ORIGIN));
    req
}

fn authed_empty(method: &str, uri: &str, cookie: &str) -> Request<Body> {
    let mut req = with_cookie(empty_request(method, uri), cookie);
    req.headers_mut()
        .insert(header::ORIGIN, HeaderValue::from_static(ORIGIN));
    req
}

fn incremental_payload(name: &str, pg_id: &str, ch_id: &str) -> serde_json::Value {
    json!({
        "name": name,
        "sourceConnectorId": pg_id,
        "sourceSchema": "public",
        "sourceTable": "orders",
        "targetConnectorId": ch_id,
        "targetDatabase": "analytics",
        "targetTable": "orders_sync",
        "primaryKey": ["id"],
        "mode": "incremental",
        "cursorColumn": "updated_at",
        "cursorType": "timestamp",
        "schemaPolicy": "auto_add_nullable",
    })
}

fn full_snapshot_payload(name: &str, pg_id: &str, ch_id: &str) -> serde_json::Value {
    json!({
        "name": name,
        "sourceConnectorId": pg_id,
        "sourceSchema": "public",
        "sourceTable": "orders",
        "targetConnectorId": ch_id,
        "targetDatabase": "analytics",
        "targetTable": "orders_full",
        "primaryKey": ["id"],
        "mode": "full_snapshot",
        "schemaPolicy": "pause_and_warn",
    })
}

fn col(name: &str, data_type: &str, nullable: bool, is_primary_key: bool) -> DiscoveredColumn {
    DiscoveredColumn {
        name: name.to_string(),
        data_type: data_type.to_string(),
        nullable,
        is_primary_key,
    }
}

#[tokio::test]
async fn rbac_enforces_401_anonymous_403_viewer_and_allows_editor_and_admin() {
    let app = TestApp::new().await;
    let admin_cookie = app.bootstrap_admin().await;
    let editor_cookie = app
        .create_user(&admin_cookie, "editor@example.com", "editor")
        .await;
    let viewer_cookie = app
        .create_user(&admin_cookie, "viewer@example.com", "viewer")
        .await;

    let pg_id = app
        .create_connector(&admin_cookie, "pg-src", "postgres", Some(5432))
        .await;
    let ch_id = app
        .create_connector(&admin_cookie, "ch-dst", "clickhouse", Some(8123))
        .await;

    let routes = [
        ("GET", "/api/v1/sync-pipelines"),
        ("POST", "/api/v1/sync-pipelines"),
        ("GET", "/api/v1/sync-pipelines/some-id"),
        ("PATCH", "/api/v1/sync-pipelines/some-id"),
        ("DELETE", "/api/v1/sync-pipelines/some-id"),
        ("POST", "/api/v1/sync-pipelines/some-id/run"),
        ("GET", "/api/v1/sync-pipelines/some-id/runs"),
    ];

    for (method, path) in routes {
        let anon = app.send(empty_request(method, path)).await;
        assert_eq!(
            anon.status,
            StatusCode::UNAUTHORIZED,
            "anonymous {method} {path}: {}",
            anon.text()
        );

        let viewer = if matches!(method, "POST" | "PATCH") {
            app.send(authed_json(method, path, &viewer_cookie, json!({})))
                .await
        } else {
            app.send(authed_empty(method, path, &viewer_cookie)).await
        };
        assert_eq!(
            viewer.status,
            StatusCode::FORBIDDEN,
            "viewer {method} {path}: {}",
            viewer.text()
        );
        assert_eq!(viewer.json()["error"]["code"], json!("FORBIDDEN"));
    }

    // Editor can create, list, get, update, run, list runs, and delete (wait: delete after no active run).
    let created = app
        .create_pipeline(
            &editor_cookie,
            incremental_payload("editor-orders", &pg_id, &ch_id),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let pipeline_id = created.json()["id"].as_str().unwrap().to_string();

    let listed = app
        .send(authed_empty(
            "GET",
            "/api/v1/sync-pipelines",
            &editor_cookie,
        ))
        .await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.text());
    assert_eq!(listed.json().as_array().unwrap().len(), 1);

    let detail = app
        .send(authed_empty(
            "GET",
            &format!("/api/v1/sync-pipelines/{pipeline_id}"),
            &editor_cookie,
        ))
        .await;
    assert_eq!(detail.status, StatusCode::OK, "{}", detail.text());

    let patched = app
        .send(authed_json(
            "PATCH",
            &format!("/api/v1/sync-pipelines/{pipeline_id}"),
            &editor_cookie,
            json!({ "batchSize": 5000 }),
        ))
        .await;
    assert_eq!(patched.status, StatusCode::OK, "{}", patched.text());
    assert_eq!(patched.json()["batchSize"], json!(5000));

    let runs = app
        .send(authed_empty(
            "GET",
            &format!("/api/v1/sync-pipelines/{pipeline_id}/runs"),
            &editor_cookie,
        ))
        .await;
    assert_eq!(runs.status, StatusCode::OK, "{}", runs.text());

    let deleted = app
        .send(authed_empty(
            "DELETE",
            &format!("/api/v1/sync-pipelines/{pipeline_id}"),
            &editor_cookie,
        ))
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.text());

    // Admin is also allowed.
    let admin_created = app
        .create_pipeline(
            &admin_cookie,
            full_snapshot_payload("admin-orders", &pg_id, &ch_id),
        )
        .await;
    assert_eq!(
        admin_created.status,
        StatusCode::CREATED,
        "{}",
        admin_created.text()
    );
}

#[tokio::test]
async fn validation_rejects_bad_connectors_keys_cursor_identifiers_batch_size_and_types() {
    let app = TestApp::new().await;
    let admin_cookie = app.bootstrap_admin().await;

    let pg_id = app
        .create_connector(&admin_cookie, "pg-src", "postgres", Some(5432))
        .await;
    let ch_id = app
        .create_connector(&admin_cookie, "ch-dst", "clickhouse", Some(8123))
        .await;
    let file_id = app
        .create_connector(&admin_cookie, "csv-src", "local_file", None)
        .await;

    // Non-postgres source.
    let mut bad = incremental_payload("bad-src", &ch_id, &ch_id);
    let resp = app.create_pipeline(&admin_cookie, bad.clone()).await;
    assert_eq!(resp.status, StatusCode::BAD_REQUEST, "{}", resp.text());
    assert_eq!(resp.json()["error"]["code"], json!("VALIDATION_ERROR"));

    // Non-clickhouse target.
    bad = incremental_payload("bad-dst", &pg_id, &file_id);
    let resp = app.create_pipeline(&admin_cookie, bad).await;
    assert_eq!(resp.status, StatusCode::BAD_REQUEST, "{}", resp.text());
    assert_eq!(resp.json()["error"]["code"], json!("VALIDATION_ERROR"));

    // Empty primaryKey.
    let mut empty_pk = incremental_payload("empty-pk", &pg_id, &ch_id);
    empty_pk["primaryKey"] = json!([]);
    let resp = app.create_pipeline(&admin_cookie, empty_pk).await;
    assert_eq!(resp.status, StatusCode::BAD_REQUEST, "{}", resp.text());
    assert_eq!(resp.json()["error"]["code"], json!("VALIDATION_ERROR"));

    // Incremental without cursorColumn.
    let mut no_cursor_col = incremental_payload("no-cursor-col", &pg_id, &ch_id);
    no_cursor_col
        .as_object_mut()
        .unwrap()
        .remove("cursorColumn");
    let resp = app.create_pipeline(&admin_cookie, no_cursor_col).await;
    assert_eq!(resp.status, StatusCode::BAD_REQUEST, "{}", resp.text());
    assert_eq!(resp.json()["error"]["code"], json!("VALIDATION_ERROR"));

    // Incremental without cursorType.
    let mut no_cursor_type = incremental_payload("no-cursor-type", &pg_id, &ch_id);
    no_cursor_type.as_object_mut().unwrap().remove("cursorType");
    let resp = app.create_pipeline(&admin_cookie, no_cursor_type).await;
    assert_eq!(resp.status, StatusCode::BAD_REQUEST, "{}", resp.text());
    assert_eq!(resp.json()["error"]["code"], json!("VALIDATION_ERROR"));

    // Malicious SQL identifiers across source/target/pk/cursor/excludeColumns (Review Focus #1).
    for (field, val) in [
        ("sourceSchema", json!("public; DROP TABLE x")),
        ("sourceTable", json!("orders; DROP TABLE x")),
        ("targetDatabase", json!("analytics; DROP DATABASE x")),
        ("targetTable", json!("orders--evil")),
        ("primaryKey", json!(["id; DROP TABLE x"])),
        ("cursorColumn", json!("updated_at; --")),
        ("excludeColumns", json!(["bad-col"])),
    ] {
        let mut p = incremental_payload(&format!("bad-{field}"), &pg_id, &ch_id);
        p[field] = val;
        let resp = app.create_pipeline(&admin_cookie, p).await;
        assert_eq!(
            resp.status,
            StatusCode::BAD_REQUEST,
            "field {field} must be rejected: {}",
            resp.text()
        );
        assert_eq!(resp.json()["error"]["code"], json!("VALIDATION_ERROR"));
    }

    // Invalid batchSize (<= 0).
    for size in [0, -100] {
        let mut p = incremental_payload(&format!("bad-batch-{size}"), &pg_id, &ch_id);
        p["batchSize"] = json!(size);
        let resp = app.create_pipeline(&admin_cookie, p).await;
        assert_eq!(resp.status, StatusCode::BAD_REQUEST, "{}", resp.text());
        assert_eq!(resp.json()["error"]["code"], json!("VALIDATION_ERROR"));
    }

    // Cached PG table with unsupported types fails unless listed in excludeColumns,
    // and unconstrained NUMERIC succeeds while emitting a warning in GET detail.
    app.seed_cached_pg_table(
        &pg_id,
        "public",
        "orders",
        vec![
            col("id", "bigint", false, true),
            col("updated_at", "timestamp with time zone", false, false),
            col("amount", "numeric", true, false),
            col("tags", "integer[]", true, false),
            col("payload_bin", "bytea", true, false),
        ],
    )
    .await;

    let rejected = app
        .create_pipeline(
            &admin_cookie,
            incremental_payload("unsupported-cols", &pg_id, &ch_id),
        )
        .await;
    assert_eq!(
        rejected.status,
        StatusCode::BAD_REQUEST,
        "{}",
        rejected.text()
    );
    assert_eq!(rejected.json()["error"]["code"], json!("VALIDATION_ERROR"));
    let msg = rejected.json()["error"]["message"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(msg.contains("tags"), "missing 'tags' in: {msg}");
    assert!(
        msg.contains("payload_bin"),
        "missing 'payload_bin' in: {msg}"
    );

    let mut allowed = incremental_payload("excluded-cols", &pg_id, &ch_id);
    allowed["excludeColumns"] = json!(["tags", "payload_bin"]);
    let ok = app.create_pipeline(&admin_cookie, allowed).await;
    assert_eq!(ok.status, StatusCode::CREATED, "{}", ok.text());
    let pipeline_id = ok.json()["id"].as_str().unwrap().to_string();

    let detail = app
        .send(authed_empty(
            "GET",
            &format!("/api/v1/sync-pipelines/{pipeline_id}"),
            &admin_cookie,
        ))
        .await;
    assert_eq!(detail.status, StatusCode::OK, "{}", detail.text());
    let detail_json = detail.json();
    assert_eq!(detail_json["deletesPropagated"], json!(false));
    let warnings = detail_json["warnings"]
        .as_array()
        .expect("detail must include warnings array");
    assert!(
        warnings
            .iter()
            .any(|w| w.as_str().unwrap_or_default().contains("amount")),
        "unconstrained numeric warning missing: {detail_json}"
    );
}

#[tokio::test]
async fn defaults_and_deletes_propagated_match_mode_and_cursor_type() {
    let app = TestApp::new().await;
    let admin_cookie = app.bootstrap_admin().await;
    let pg_id = app
        .create_connector(&admin_cookie, "pg-src", "postgres", Some(5432))
        .await;
    let ch_id = app
        .create_connector(&admin_cookie, "ch-dst", "clickhouse", Some(8123))
        .await;

    // timestamp cursor -> cursorLookbackSeconds = 300, deletesPropagated = false
    let ts_resp = app
        .create_pipeline(&admin_cookie, incremental_payload("inc-ts", &pg_id, &ch_id))
        .await;
    assert_eq!(ts_resp.status, StatusCode::CREATED, "{}", ts_resp.text());
    assert_eq!(ts_resp.json()["cursorLookbackSeconds"], json!(300));
    assert_eq!(ts_resp.json()["cursorSafetyLagSeconds"], json!(0));
    assert_eq!(ts_resp.json()["batchSize"], json!(10000));
    assert_eq!(ts_resp.json()["deletesPropagated"], json!(false));
    let ts_id = ts_resp.json()["id"].as_str().unwrap().to_string();

    let ts_detail = app
        .send(authed_empty(
            "GET",
            &format!("/api/v1/sync-pipelines/{ts_id}"),
            &admin_cookie,
        ))
        .await;
    assert_eq!(ts_detail.status, StatusCode::OK, "{}", ts_detail.text());
    assert_eq!(ts_detail.json()["deletesPropagated"], json!(false));

    // int64 cursor -> cursorLookbackSeconds = 0
    let mut int_payload = incremental_payload("inc-int", &pg_id, &ch_id);
    int_payload["cursorColumn"] = json!("id");
    int_payload["cursorType"] = json!("int64");
    let int_resp = app.create_pipeline(&admin_cookie, int_payload).await;
    assert_eq!(int_resp.status, StatusCode::CREATED, "{}", int_resp.text());
    assert_eq!(int_resp.json()["cursorLookbackSeconds"], json!(0));

    // text cursor -> cursorLookbackSeconds = 0
    let mut txt_payload = incremental_payload("inc-txt", &pg_id, &ch_id);
    txt_payload["cursorColumn"] = json!("cursor_key");
    txt_payload["cursorType"] = json!("text");
    let txt_resp = app.create_pipeline(&admin_cookie, txt_payload).await;
    assert_eq!(txt_resp.status, StatusCode::CREATED, "{}", txt_resp.text());
    assert_eq!(txt_resp.json()["cursorLookbackSeconds"], json!(0));

    // full_snapshot -> deletesPropagated = true
    let full_resp = app
        .create_pipeline(
            &admin_cookie,
            full_snapshot_payload("full-orders", &pg_id, &ch_id),
        )
        .await;
    assert_eq!(
        full_resp.status,
        StatusCode::CREATED,
        "{}",
        full_resp.text()
    );
    assert_eq!(full_resp.json()["cursorLookbackSeconds"], json!(0));
    assert_eq!(full_resp.json()["deletesPropagated"], json!(true));
    let full_id = full_resp.json()["id"].as_str().unwrap().to_string();

    let full_detail = app
        .send(authed_empty(
            "GET",
            &format!("/api/v1/sync-pipelines/{full_id}"),
            &admin_cookie,
        ))
        .await;
    assert_eq!(full_detail.status, StatusCode::OK, "{}", full_detail.text());
    assert_eq!(full_detail.json()["deletesPropagated"], json!(true));

    // PATCH full_snapshot -> incremental (timestamp) without cursorLookbackSeconds defaults to 300.
    let switched = app
        .send(authed_json(
            "PATCH",
            &format!("/api/v1/sync-pipelines/{full_id}"),
            &admin_cookie,
            json!({
                "mode": "incremental",
                "cursorColumn": "updated_at",
                "cursorType": "timestamp",
            }),
        ))
        .await;
    assert_eq!(switched.status, StatusCode::OK, "{}", switched.text());
    assert_eq!(switched.json()["mode"], json!("incremental"));
    assert_eq!(switched.json()["cursorLookbackSeconds"], json!(300));
    assert_eq!(switched.json()["deletesPropagated"], json!(false));
}

#[tokio::test]
async fn run_queue_enforces_202_and_409_guards_and_clamps_negative_limit() {
    let app = TestApp::new().await;
    let admin_cookie = app.bootstrap_admin().await;
    let pg_id = app
        .create_connector(&admin_cookie, "pg-src", "postgres", Some(5432))
        .await;
    let ch_id = app
        .create_connector(&admin_cookie, "ch-dst", "clickhouse", Some(8123))
        .await;

    let created = app
        .create_pipeline(
            &admin_cookie,
            incremental_payload("queued-orders", &pg_id, &ch_id),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let pipeline_id = created.json()["id"].as_str().unwrap().to_string();

    // POST /run without ?wait=true returns 202 immediately.
    let run1 = app
        .send(authed_empty(
            "POST",
            &format!("/api/v1/sync-pipelines/{pipeline_id}/run"),
            &admin_cookie,
        ))
        .await;
    assert_eq!(run1.status, StatusCode::ACCEPTED, "{}", run1.text());
    let run1_json = run1.json();
    assert_eq!(run1_json["status"], json!("queued"));
    assert_eq!(run1_json["runSeq"], json!(1));
    assert_eq!(run1_json["pipelineId"], json!(pipeline_id));
    assert_eq!(run1_json["rowsSkippedNullCursor"], json!(0));

    // Immediate second /run returns 409 SYNC_ALREADY_RUNNING.
    let run2 = app
        .send(authed_empty(
            "POST",
            &format!("/api/v1/sync-pipelines/{pipeline_id}/run"),
            &admin_cookie,
        ))
        .await;
    assert_eq!(run2.status, StatusCode::CONFLICT, "{}", run2.text());
    assert_eq!(run2.json()["error"]["code"], json!("SYNC_ALREADY_RUNNING"));

    // PATCH and DELETE while queued return 409 SYNC_ALREADY_RUNNING.
    let patch_while_queued = app
        .send(authed_json(
            "PATCH",
            &format!("/api/v1/sync-pipelines/{pipeline_id}"),
            &admin_cookie,
            json!({ "batchSize": 2500 }),
        ))
        .await;
    assert_eq!(
        patch_while_queued.status,
        StatusCode::CONFLICT,
        "{}",
        patch_while_queued.text()
    );
    assert_eq!(
        patch_while_queued.json()["error"]["code"],
        json!("SYNC_ALREADY_RUNNING")
    );

    let delete_while_queued = app
        .send(authed_empty(
            "DELETE",
            &format!("/api/v1/sync-pipelines/{pipeline_id}"),
            &admin_cookie,
        ))
        .await;
    assert_eq!(
        delete_while_queued.status,
        StatusCode::CONFLICT,
        "{}",
        delete_while_queued.text()
    );
    assert_eq!(
        delete_while_queued.json()["error"]["code"],
        json!("SYNC_ALREADY_RUNNING")
    );

    // Negative ?limit=-5 is clamped safely (never triggers SQLite LIMIT -1 unbounded dump).
    let runs_resp = app
        .send(authed_empty(
            "GET",
            &format!("/api/v1/sync-pipelines/{pipeline_id}/runs?limit=-5"),
            &admin_cookie,
        ))
        .await;
    assert_eq!(runs_resp.status, StatusCode::OK, "{}", runs_resp.text());
    let runs = runs_resp.json();
    assert_eq!(runs.as_array().unwrap().len(), 1);
    assert_eq!(runs[0]["runSeq"], json!(1));
}

#[tokio::test]
async fn delete_connector_returns_409_with_blocking_pipeline_ids_and_audit_events_emitted() {
    let app = TestApp::new().await;
    let admin_cookie = app.bootstrap_admin().await;
    let pg_id = app
        .create_connector(&admin_cookie, "pg-src", "postgres", Some(5432))
        .await;
    let ch_id = app
        .create_connector(&admin_cookie, "ch-dst", "clickhouse", Some(8123))
        .await;

    let created = app
        .create_pipeline(
            &admin_cookie,
            incremental_payload("audit-orders", &pg_id, &ch_id),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let pipeline_id = created.json()["id"].as_str().unwrap().to_string();

    // Deleting source or target connector while referenced returns 409 listing pipeline ID (Review Focus #5).
    for conn_id in [&pg_id, &ch_id] {
        let resp = app
            .send(authed_empty(
                "DELETE",
                &format!("/api/v1/connectors/{conn_id}"),
                &admin_cookie,
            ))
            .await;
        assert_eq!(resp.status, StatusCode::CONFLICT, "{}", resp.text());
        let body = resp.json();
        assert_eq!(body["error"]["code"], json!("CONFLICT"));
        let ids = body["error"]["details"]["syncPipelineIds"]
            .as_array()
            .expect("error.details.syncPipelineIds must be an array");
        assert!(
            ids.iter().any(|v| v.as_str() == Some(pipeline_id.as_str())),
            "missing blocking pipeline id in: {body}"
        );
    }

    // Update (also verify last_cursor_value preserved), trigger run, then complete run directly so we can delete.
    sqlx::query(
        "UPDATE sync_pipelines SET last_cursor_value = '2026-12-21T01:02:03.000Z' WHERE id = ?",
    )
    .bind(&pipeline_id)
    .execute(app.state.store().pool())
    .await
    .unwrap();

    let updated = app
        .send(authed_json(
            "PATCH",
            &format!("/api/v1/sync-pipelines/{pipeline_id}"),
            &admin_cookie,
            json!({ "batchSize": 4096 }),
        ))
        .await;
    assert_eq!(updated.status, StatusCode::OK, "{}", updated.text());
    assert_eq!(updated.json()["batchSize"], json!(4096));
    assert_eq!(
        updated.json()["lastCursorValue"],
        json!("2026-12-21T01:02:03.000Z")
    );

    let run_resp = app
        .send(authed_empty(
            "POST",
            &format!("/api/v1/sync-pipelines/{pipeline_id}/run"),
            &admin_cookie,
        ))
        .await;
    assert_eq!(run_resp.status, StatusCode::ACCEPTED, "{}", run_resp.text());
    let run_id = run_resp.json()["id"].as_str().unwrap().to_string();

    sqlx::query("UPDATE sync_runs SET status = 'success', finished_at = '2026-12-21T01:03:00.000Z' WHERE id = ?")
        .bind(&run_id)
        .execute(app.state.store().pool())
        .await
        .unwrap();

    let deleted = app
        .send(authed_empty(
            "DELETE",
            &format!("/api/v1/sync-pipelines/{pipeline_id}"),
            &admin_cookie,
        ))
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.text());

    // Now deleting the connectors succeeds with 204.
    for conn_id in [&pg_id, &ch_id] {
        let resp = app
            .send(authed_empty(
                "DELETE",
                &format!("/api/v1/connectors/{conn_id}"),
                &admin_cookie,
            ))
            .await;
        assert_eq!(resp.status, StatusCode::NO_CONTENT, "{}", resp.text());
    }

    // Audit events must exist for create/update/run/delete (`FR-6`).
    let events = app
        .state
        .store()
        .list_audit_events(None)
        .await
        .expect("list audit events");
    for expected_action in [
        "sync_pipeline.create",
        "sync_pipeline.update",
        "sync_pipeline.run",
        "sync_pipeline.delete",
    ] {
        assert!(
            events.iter().any(|e| {
                e.action == expected_action && e.target_id.as_deref() == Some(pipeline_id.as_str())
            }),
            "missing audit event '{expected_action}' for pipeline {pipeline_id}: {events:?}"
        );
    }
}

#[tokio::test]
async fn run_with_wait_true_returns_200_once_run_reaches_terminal_status() {
    let app = TestApp::new().await;
    let admin_cookie = app.bootstrap_admin().await;
    let pg_id = app
        .create_connector(&admin_cookie, "pg-src", "postgres", Some(5432))
        .await;
    let ch_id = app
        .create_connector(&admin_cookie, "ch-dst", "clickhouse", Some(8123))
        .await;

    let created = app
        .create_pipeline(
            &admin_cookie,
            incremental_payload("wait-orders", &pg_id, &ch_id),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let pipeline_id = created.json()["id"].as_str().unwrap().to_string();

    let pool = app.state.store().pool().clone();
    let pid = pipeline_id.clone();
    let finisher = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        sqlx::query(
            "UPDATE sync_runs SET status = 'success', rows_written = 42, finished_at = '2026-12-21T02:00:00.000Z' WHERE pipeline_id = ?",
        )
        .bind(&pid)
        .execute(&pool)
        .await
        .expect("complete run");
    });

    let resp = app
        .send(authed_empty(
            "POST",
            &format!("/api/v1/sync-pipelines/{pipeline_id}/run?wait=true"),
            &admin_cookie,
        ))
        .await;
    finisher.await.unwrap();

    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    let body = resp.json();
    assert_eq!(body["status"], json!("success"));
    assert_eq!(body["rowsWritten"], json!(42));
}

#[tokio::test]
async fn patch_preserves_state_on_non_structural_edits_and_resets_on_structural_edits() {
    let app = TestApp::new().await;
    let admin_cookie = app.bootstrap_admin().await;
    let pg_id = app
        .create_connector(&admin_cookie, "pg-src", "postgres", Some(5432))
        .await;
    let ch_id = app
        .create_connector(&admin_cookie, "ch-dst", "clickhouse", Some(8123))
        .await;

    let created = app
        .create_pipeline(
            &admin_cookie,
            incremental_payload("patch-state-orders", &pg_id, &ch_id),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let pipeline_id = created.json()["id"].as_str().unwrap().to_string();

    let cursor = "2026-12-21T01:02:03.000Z";
    let snapshot = r#"[{"name":"id","pgType":"bigint","clickhouseType":"Int64","nullable":false,"hasDefault":false,"isUnconstrainedNumeric":false}]"#;
    let pool = app.state.store().pool().clone();
    sqlx::query(
        "UPDATE sync_pipelines SET last_cursor_value = ?, target_schema_snapshot_json = ? WHERE id = ?",
    )
    .bind(cursor)
    .bind(snapshot)
    .bind(&pipeline_id)
    .execute(&pool)
    .await
    .unwrap();

    // Non-structural PATCH keeps both cursor watermark and schema snapshot.
    let non_struct = app
        .send(authed_json(
            "PATCH",
            &format!("/api/v1/sync-pipelines/{pipeline_id}"),
            &admin_cookie,
            json!({
                "name": "patch-state-renamed",
                "batchSize": 5000,
                "schemaPolicy": "pause_and_warn",
                "cursorLookbackSeconds": 60,
                "cursorSafetyLagSeconds": 10
            }),
        ))
        .await;
    assert_eq!(non_struct.status, StatusCode::OK, "{}", non_struct.text());
    assert_eq!(non_struct.json()["lastCursorValue"], json!(cursor));
    let row = app
        .state
        .store()
        .get_sync_pipeline(&pipeline_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.target_schema_snapshot_json.as_deref(), Some(snapshot));

    // Cursor-only PATCH resets last_cursor_value but preserves target_schema_snapshot_json.
    let cursor_edit = app
        .send(authed_json(
            "PATCH",
            &format!("/api/v1/sync-pipelines/{pipeline_id}"),
            &admin_cookie,
            json!({ "cursorColumn": "created_at", "cursorType": "int64" }),
        ))
        .await;
    assert_eq!(cursor_edit.status, StatusCode::OK, "{}", cursor_edit.text());
    assert!(cursor_edit.json()["lastCursorValue"].is_null());
    let row = app
        .state
        .store()
        .get_sync_pipeline(&pipeline_id)
        .await
        .unwrap()
        .unwrap();
    assert!(row.last_cursor_value.is_none());
    assert_eq!(row.target_schema_snapshot_json.as_deref(), Some(snapshot));

    // Re-seed cursor and snapshot, then change sourceTable -> both reset to None.
    sqlx::query(
        "UPDATE sync_pipelines SET last_cursor_value = ?, target_schema_snapshot_json = ? WHERE id = ?",
    )
    .bind("42")
    .bind(snapshot)
    .bind(&pipeline_id)
    .execute(&pool)
    .await
    .unwrap();
    let struct_edit = app
        .send(authed_json(
            "PATCH",
            &format!("/api/v1/sync-pipelines/{pipeline_id}"),
            &admin_cookie,
            json!({ "sourceTable": "invoices" }),
        ))
        .await;
    assert_eq!(struct_edit.status, StatusCode::OK, "{}", struct_edit.text());
    assert!(struct_edit.json()["lastCursorValue"].is_null());
    let row = app
        .state
        .store()
        .get_sync_pipeline(&pipeline_id)
        .await
        .unwrap()
        .unwrap();
    assert!(row.last_cursor_value.is_none());
    assert!(row.target_schema_snapshot_json.is_none());
}

#[tokio::test]
async fn run_with_wait_true_returns_404_when_run_row_disappears() {
    let app = TestApp::new().await;
    let admin_cookie = app.bootstrap_admin().await;
    let pg_id = app
        .create_connector(&admin_cookie, "pg-src", "postgres", Some(5432))
        .await;
    let ch_id = app
        .create_connector(&admin_cookie, "ch-dst", "clickhouse", Some(8123))
        .await;

    let created = app
        .create_pipeline(
            &admin_cookie,
            incremental_payload("vanishing-run", &pg_id, &ch_id),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let pipeline_id = created.json()["id"].as_str().unwrap().to_string();

    let pool = app.state.store().pool().clone();
    let pid = pipeline_id.clone();
    let deleter = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        sqlx::query("DELETE FROM sync_runs WHERE pipeline_id = ?")
            .bind(&pid)
            .execute(&pool)
            .await
            .expect("delete run");
    });

    let resp = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        app.send(authed_empty(
            "POST",
            &format!("/api/v1/sync-pipelines/{pipeline_id}/run?wait=true"),
            &admin_cookie,
        )),
    )
    .await
    .expect("wait=true must return 404 promptly instead of spinning 30s");
    deleter.await.unwrap();

    assert_eq!(resp.status, StatusCode::NOT_FOUND, "{}", resp.text());
    assert_eq!(resp.json()["error"]["code"], json!("NOT_FOUND"));
}
