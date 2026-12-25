//! Calma Spec 01 — Milestone M4 BI Authoring, Publish Isolation & VCS API tests.
//!
//! Covers:
//! - `AC-4` (full): viewer allowed only published reads/data; 403 on all HEAD/authoring/VCS routes
//! - `AC-10` & Review Focus #1: real uploaded CSV, publish pin, runtime parameterized filters,
//!   SQL injection blocked as 0 rows, unattached chart 404, draft HEAD rename & updatedAt hidden
//!   from viewer
//! - `AC-12`: structural JSON-pointer diff (stable-ID layout addressing), field blame, partial
//!   rollback keeping history immutable
//! - `AC-13` (`FR-10a.5`): malicious Metric SQL expression rejected with `400 QUERY_NOT_READ_ONLY`
//! - `AC-15` & `EC-3`: shared Metric dashboard-pinned isolation, disjoint fast-forward, and
//!   overlapping `409 HEAD_MOVED`
//! - `EC-7`, `FR-6` & `FR-11` (Review Focus #2): delete referenced Dataset/Metric/Chart, partial
//!   rollback breaking a reference, delete published Dashboard, delete Connector referenced by a
//!   Dataset (including via pinned published commit only), and ClickHouse `ReplacingMergeTree`
//!   missing-`FINAL` warning.
//!
//! Uses real SQLite WAL and real DataFusion CSV/Parquet ingestion — zero mocks (`NFR-9`).

use std::collections::HashMap;

use axum::body::Body;
use axum::http::{header, HeaderValue, Request, StatusCode};
use axum::Router;
use calma_api::{build_api_router, hash_bootstrap_token, AppState};
use calma_auth::LoginRateLimiter;
use calma_core::{AppConfig, SecretCipher};
use calma_store::{
    AuditRepo, ConnectorRepo, SchemaPolicy, SqliteStore, SyncMode, SyncPipeline, SyncRepo, UserRepo,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

const BOOTSTRAP_TOKEN: &str = "m4-test-bootstrap-token";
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

    async fn upload_csv(&self, cookie: &str, name: &str, table_name: &str, csv: &str) -> Value {
        let boundary = "----calma-m4-boundary";
        let mut body = Vec::new();
        for (k, v) in [("name", name), ("tableName", table_name)] {
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n"
                )
                .as_bytes(),
            );
        }
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{table_name}.csv\"\r\nContent-Type: text/csv\r\n\r\n{csv}\r\n--{boundary}--\r\n"
            )
            .as_bytes(),
        );

        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/connectors/upload")
            .header(header::ORIGIN, ORIGIN)
            .header(header::COOKIE, cookie)
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(body))
            .unwrap();
        let res = self.send(req).await;
        assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
        res.json()
    }

    async fn commit(&self, cookie: &str, payload: Value) -> TestResponse {
        self.send(authed_json("POST", "/api/v1/commits", cookie, payload))
            .await
    }

    async fn workspace_head_hash(&self, cookie: &str, key: &str, asset_id: &str) -> String {
        let res = self.send(authed_get("/api/v1/workspace", cookie)).await;
        assert_eq!(res.status, StatusCode::OK, "{}", res.text());
        res.json()[key]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == asset_id)
            .unwrap_or_else(|| panic!("asset {key}/{asset_id} not found in workspace"))["blobHash"]
            .as_str()
            .unwrap()
            .to_string()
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

fn authed_empty(method: &str, uri: &str, cookie: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, HeaderValue::from_str(cookie).unwrap())
        .body(Body::empty())
        .unwrap()
}

const SALES_CSV: &str = "\
order_date,region,amount,price,net_price
2026-12-01,APAC,100,200,150
2026-12-02,APAC,200,300,250
2026-12-03,EMEA,50,100,80
2026-12-05,AMER,75,120,90
";

#[tokio::test]
async fn ac4_viewer_rbac_across_all_m4_endpoints() {
    let app = TestApp::new().await;
    app.bootstrap_admin("admin@example.com", "StrongPass!2026")
        .await;
    let admin = app.login("admin@example.com", "StrongPass!2026").await;
    app.create_user(&admin, "editor@example.com", "editor", "EditorPass!2026")
        .await;
    app.create_user(&admin, "viewer@example.com", "viewer", "ViewerPass!2026")
        .await;
    let editor = app.login("editor@example.com", "EditorPass!2026").await;
    let viewer = app.login("viewer@example.com", "ViewerPass!2026").await;

    let conn = app
        .upload_csv(&editor, "Sales CSV", "sales", SALES_CSV)
        .await;
    let conn_id = conn["id"].as_str().unwrap();

    let c1 = app
        .commit(
            &editor,
            json!({
                "parentCommitId": null,
                "message": "initial BI assets",
                "mutations": [
                    {
                        "assetType": "dataset",
                        "assetId": "ds-sales",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Sales",
                            "connectorId": conn_id,
                            "sql": "SELECT order_date, region, amount, price, net_price FROM sales"
                        }
                    },
                    {
                        "assetType": "metric",
                        "assetId": "m-amount",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "total_amount",
                            "datasetId": "ds-sales",
                            "expression": "SUM(amount)"
                        }
                    },
                    {
                        "assetType": "chart",
                        "assetId": "ch-sales",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Sales by Region",
                            "datasetId": "ds-sales",
                            "chartType": "bar",
                            "metricIds": ["m-amount"],
                            "dimensionColumns": ["region"]
                        }
                    },
                    {
                        "assetType": "dashboard",
                        "assetId": "dash-sales",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "title": "Sales",
                            "layout": [{ "chartId": "ch-sales", "x": 0, "y": 0, "w": 6, "h": 4 }],
                            "filters": []
                        }
                    }
                ]
            }),
        )
        .await;
    assert_eq!(c1.status, StatusCode::CREATED, "{}", c1.text());
    let c1_id = c1.json()["id"].as_str().unwrap().to_string();

    let pub_res = app
        .send(authed_empty(
            "POST",
            "/api/v1/dashboards/dash-sales/publish",
            &editor,
        ))
        .await;
    assert_eq!(pub_res.status, StatusCode::OK, "{}", pub_res.text());

    // Viewer gets 200 on published list, published workspace, and published chart data.
    assert_eq!(
        app.send(authed_get("/api/v1/dashboards", &viewer))
            .await
            .status,
        StatusCode::OK
    );
    let ws_viewer = app.send(authed_get("/api/v1/workspace", &viewer)).await;
    assert_eq!(ws_viewer.status, StatusCode::OK, "{}", ws_viewer.text());
    let ws_json = ws_viewer.json();
    assert_eq!(ws_json["mode"], "published");
    assert!(ws_json.get("headCommitId").is_none());
    assert_eq!(ws_json["dashboards"].as_array().unwrap().len(), 1);
    assert_eq!(ws_json["charts"].as_array().unwrap().len(), 1);
    assert_eq!(ws_json["datasets"].as_array().unwrap().len(), 0);
    assert_eq!(ws_json["metrics"].as_array().unwrap().len(), 0);

    let data_res = app
        .send(authed_json(
            "POST",
            "/api/v1/dashboards/dash-sales/charts/ch-sales/data",
            &viewer,
            json!({ "filters": [] }),
        ))
        .await;
    assert_eq!(data_res.status, StatusCode::OK, "{}", data_res.text());

    // Viewer gets 403 on all HEAD / authoring / publish / VCS endpoints.
    for (method, path) in [
        ("GET", "/api/v1/workspace?mode=head"),
        ("POST", "/api/v1/datasets/ds-sales/preview"),
        ("POST", "/api/v1/charts/ch-sales/data"),
        ("POST", "/api/v1/dashboards/dash-sales/publish"),
        ("DELETE", "/api/v1/dashboards/dash-sales/publish"),
        ("GET", "/api/v1/commits"),
        ("POST", "/api/v1/commits"),
        (
            "GET",
            &format!("/api/v1/commits/diff?from={c1_id}&to={c1_id}"),
        ),
        (
            "GET",
            "/api/v1/blame?assetType=dashboard&assetId=dash-sales",
        ),
        ("POST", &format!("/api/v1/commits/{c1_id}/rollback")),
    ] {
        let res = app
            .send(authed_json(method, path, &viewer, json!({})))
            .await;
        assert_eq!(
            res.status,
            StatusCode::FORBIDDEN,
            "{method} {path} must return 403 for viewer, got {}: {}",
            res.status,
            res.text()
        );
        assert_eq!(res.json()["error"]["code"], "FORBIDDEN");
    }
}

#[tokio::test]
async fn ac10_publish_isolation_runtime_filters_injection_and_unattached_chart_404() {
    let app = TestApp::new().await;
    app.bootstrap_admin("admin@example.com", "StrongPass!2026")
        .await;
    let admin = app.login("admin@example.com", "StrongPass!2026").await;
    app.create_user(&admin, "editor@example.com", "editor", "EditorPass!2026")
        .await;
    app.create_user(&admin, "viewer@example.com", "viewer", "ViewerPass!2026")
        .await;
    let editor = app.login("editor@example.com", "EditorPass!2026").await;
    let viewer = app.login("viewer@example.com", "ViewerPass!2026").await;

    let conn = app
        .upload_csv(&editor, "Sales CSV", "sales", SALES_CSV)
        .await;
    let conn_id = conn["id"].as_str().unwrap();

    let c1 = app
        .commit(
            &editor,
            json!({
                "parentCommitId": null,
                "message": "C1 sales + unattached chart",
                "mutations": [
                    {
                        "assetType": "dataset",
                        "assetId": "ds-sales",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Sales",
                            "connectorId": conn_id,
                            "sql": "SELECT order_date, region, amount FROM sales"
                        }
                    },
                    {
                        "assetType": "metric",
                        "assetId": "m-sum",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "total_amount",
                            "datasetId": "ds-sales",
                            "expression": "SUM(amount)"
                        }
                    },
                    {
                        "assetType": "chart",
                        "assetId": "ch-sales",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Sales Bar",
                            "datasetId": "ds-sales",
                            "chartType": "bar",
                            "metricIds": ["m-sum"],
                            "dimensionColumns": ["region"],
                            "sort": [{ "column": "region", "direction": "asc" }]
                        }
                    },
                    {
                        "assetType": "chart",
                        "assetId": "secret-chart",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Secret",
                            "datasetId": "ds-sales",
                            "chartType": "kpi",
                            "metricIds": ["m-sum"],
                            "dimensionColumns": []
                        }
                    },
                    {
                        "assetType": "dashboard",
                        "assetId": "dash-sales",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "title": "Sales",
                            "layout": [{ "chartId": "ch-sales", "x": 0, "y": 0, "w": 6, "h": 4 }],
                            "filters": [
                                { "id": "f-region-eq", "column": "region", "operator": "eq" },
                                { "id": "f-region-in", "column": "region", "operator": "in" },
                                { "id": "f-date-between", "column": "order_date", "operator": "between" }
                            ]
                        }
                    }
                ]
            }),
        )
        .await;
    assert_eq!(c1.status, StatusCode::CREATED, "{}", c1.text());
    let c1_json = c1.json();
    let c1_id = c1_json["id"].as_str().unwrap().to_string();
    let c1_created_at = c1_json["createdAt"].as_str().unwrap().to_string();

    // Unpublished dashboard data request returns 404.
    let unpub_data = app
        .send(authed_json(
            "POST",
            "/api/v1/dashboards/dash-sales/charts/ch-sales/data",
            &viewer,
            json!({ "filters": [] }),
        ))
        .await;
    assert_eq!(unpub_data.status, StatusCode::NOT_FOUND);

    // Editor previews dataset and HEAD chart.
    let preview = app
        .send(authed_json(
            "POST",
            "/api/v1/datasets/ds-sales/preview",
            &editor,
            json!({ "maxRows": 2 }),
        ))
        .await;
    assert_eq!(preview.status, StatusCode::OK, "{}", preview.text());
    assert_eq!(preview.json()["rowCount"], 2);
    assert_eq!(preview.json()["truncated"], true);

    let head_chart = app
        .send(authed_json(
            "POST",
            "/api/v1/charts/ch-sales/data",
            &editor,
            json!({}),
        ))
        .await;
    assert_eq!(head_chart.status, StatusCode::OK, "{}", head_chart.text());
    assert_eq!(head_chart.json()["rowCount"], 3);

    // Publish C1.
    let pub_res = app
        .send(authed_empty(
            "POST",
            "/api/v1/dashboards/dash-sales/publish",
            &editor,
        ))
        .await;
    assert_eq!(pub_res.status, StatusCode::OK, "{}", pub_res.text());

    // Viewer queries eq filter -> APAC = 300.
    let eq_res = app
        .send(authed_json(
            "POST",
            "/api/v1/dashboards/dash-sales/charts/ch-sales/data",
            &viewer,
            json!({ "filters": [{ "filterId": "f-region-eq", "value": "APAC" }] }),
        ))
        .await;
    assert_eq!(eq_res.status, StatusCode::OK, "{}", eq_res.text());
    assert_eq!(eq_res.json()["rows"], json!([["APAC", 300]]));

    // Viewer queries in filter -> APAC + EMEA.
    let in_res = app
        .send(authed_json(
            "POST",
            "/api/v1/dashboards/dash-sales/charts/ch-sales/data",
            &viewer,
            json!({ "filters": [{ "filterId": "f-region-in", "value": ["APAC", "EMEA"] }] }),
        ))
        .await;
    assert_eq!(in_res.status, StatusCode::OK, "{}", in_res.text());
    assert_eq!(in_res.json()["rows"], json!([["APAC", 300], ["EMEA", 50]]));

    // Viewer queries between filter -> 2026-12-02..2026-12-04.
    let between_res = app
        .send(authed_json(
            "POST",
            "/api/v1/dashboards/dash-sales/charts/ch-sales/data",
            &viewer,
            json!({
                "filters": [
                    { "filterId": "f-date-between", "value": ["2026-12-02", "2026-12-04"] }
                ]
            }),
        ))
        .await;
    assert_eq!(between_res.status, StatusCode::OK, "{}", between_res.text());
    assert_eq!(
        between_res.json()["rows"],
        json!([["APAC", 200], ["EMEA", 50]])
    );

    // SQL injection attempt in eq filter binds literally -> 0 rows.
    let sqli_res = app
        .send(authed_json(
            "POST",
            "/api/v1/dashboards/dash-sales/charts/ch-sales/data",
            &viewer,
            json!({ "filters": [{ "filterId": "f-region-eq", "value": "APAC' OR 1=1 --" }] }),
        ))
        .await;
    assert_eq!(sqli_res.status, StatusCode::OK, "{}", sqli_res.text());
    assert_eq!(sqli_res.json()["rowCount"], 0);

    // Review Focus #1: unattached chart exists in C1 commit tree but NOT in layout -> 404.
    let unattached_res = app
        .send(authed_json(
            "POST",
            "/api/v1/dashboards/dash-sales/charts/secret-chart/data",
            &viewer,
            json!({ "filters": [] }),
        ))
        .await;
    assert_eq!(
        unattached_res.status,
        StatusCode::NOT_FOUND,
        "{}",
        unattached_res.text()
    );

    // Editor commits C2 renaming dashboard to "Sales WIP" without republishing.
    let dash_hash = app
        .workspace_head_hash(&editor, "dashboards", "dash-sales")
        .await;
    let c2 = app
        .commit(
            &editor,
            json!({
                "parentCommitId": c1_id,
                "message": "rename draft to Sales WIP",
                "mutations": [
                    {
                        "assetType": "dashboard",
                        "assetId": "dash-sales",
                        "action": "update",
                        "baseBlobHash": dash_hash,
                        "payload": {
                            "title": "Sales WIP",
                            "layout": [{ "chartId": "ch-sales", "x": 0, "y": 0, "w": 6, "h": 4 }],
                            "filters": [
                                { "id": "f-region-eq", "column": "region", "operator": "eq" },
                                { "id": "f-region-in", "column": "region", "operator": "in" },
                                { "id": "f-date-between", "column": "order_date", "operator": "between" }
                            ]
                        }
                    }
                ]
            }),
        )
        .await;
    assert_eq!(c2.status, StatusCode::CREATED, "{}", c2.text());

    // Viewer MUST still see "Sales" with C1's createdAt and NO headCommitId!
    let viewer_dash = app.send(authed_get("/api/v1/dashboards", &viewer)).await;
    assert_eq!(viewer_dash.status, StatusCode::OK);
    let vd = &viewer_dash.json()[0];
    assert_eq!(vd["name"], "Sales");
    assert_eq!(vd["publishedCommitId"], c1_id);
    assert_eq!(vd["updatedAt"], c1_created_at);
    assert!(
        vd.get("headCommitId").is_none(),
        "viewer must not see headCommitId: {vd}"
    );

    // Editor sees "Sales WIP".
    let editor_dash = app.send(authed_get("/api/v1/dashboards", &editor)).await;
    assert_eq!(editor_dash.status, StatusCode::OK);
    assert_eq!(editor_dash.json()[0]["name"], "Sales WIP");

    // Unpublish emits 204 and hides dashboard from viewer.
    let unpub = app
        .send(authed_empty(
            "DELETE",
            "/api/v1/dashboards/dash-sales/publish",
            &editor,
        ))
        .await;
    assert_eq!(unpub.status, StatusCode::NO_CONTENT);
    let viewer_after = app.send(authed_get("/api/v1/dashboards", &viewer)).await;
    assert_eq!(viewer_after.json(), json!([]));

    // Verify audit events were recorded.
    let audits = app.state.store().list_audit_events(Some(50)).await.unwrap();
    let actions: Vec<&str> = audits.iter().map(|a| a.action.as_str()).collect();
    for expected in [
        "workspace.commit",
        "dashboard.publish",
        "dashboard.unpublish",
    ] {
        assert!(
            actions.contains(&expected),
            "missing audit event '{expected}' in {actions:?}"
        );
    }
}

#[tokio::test]
async fn ac12_diff_blame_and_partial_rollback_keep_history_immutable() {
    let app = TestApp::new().await;
    app.bootstrap_admin("admin@example.com", "StrongPass!2026")
        .await;
    let admin = app.login("admin@example.com", "StrongPass!2026").await;
    app.create_user(&admin, "alice@example.com", "editor", "AlicePass!2026")
        .await;
    app.create_user(&admin, "bob@example.com", "editor", "BobPass!2026")
        .await;
    let alice = app.login("alice@example.com", "AlicePass!2026").await;
    let bob = app.login("bob@example.com", "BobPass!2026").await;

    let conn = app
        .upload_csv(&alice, "Sales CSV", "sales", SALES_CSV)
        .await;
    let conn_id = conn["id"].as_str().unwrap();

    // Alice commits C1.
    let c1 = app
        .commit(
            &alice,
            json!({
                "parentCommitId": null,
                "message": "Alice v1",
                "mutations": [
                    {
                        "assetType": "dataset",
                        "assetId": "ds-sales",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Sales",
                            "connectorId": conn_id,
                            "sql": "SELECT region, price, net_price FROM sales"
                        }
                    },
                    {
                        "assetType": "metric",
                        "assetId": "m-gmv",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "GMV",
                            "description": "Gross Merchandise Value",
                            "datasetId": "ds-sales",
                            "expression": "SUM(price)"
                        }
                    },
                    {
                        "assetType": "chart",
                        "assetId": "ch-a",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Chart A",
                            "datasetId": "ds-sales",
                            "chartType": "bar",
                            "metricIds": ["m-gmv"],
                            "dimensionColumns": ["region"]
                        }
                    },
                    {
                        "assetType": "chart",
                        "assetId": "ch-b",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Chart B",
                            "datasetId": "ds-sales",
                            "chartType": "kpi",
                            "metricIds": ["m-gmv"],
                            "dimensionColumns": []
                        }
                    },
                    {
                        "assetType": "dashboard",
                        "assetId": "dash-sales",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "title": "Sales v1",
                            "layout": [
                                { "chartId": "ch-b", "x": 6, "y": 0, "w": 6, "h": 4 },
                                { "chartId": "ch-a", "x": 0, "y": 0, "w": 6, "h": 4 }
                            ],
                            "filters": []
                        }
                    }
                ]
            }),
        )
        .await;
    assert_eq!(c1.status, StatusCode::CREATED, "{}", c1.text());
    let c1_id = c1.json()["id"].as_str().unwrap().to_string();

    let dash_h1 = app
        .workspace_head_hash(&bob, "dashboards", "dash-sales")
        .await;
    let gmv_h1 = app.workspace_head_hash(&bob, "metrics", "m-gmv").await;

    // Bob commits C2: renames dashboard, resizes ch-a width, changes GMV to SUM(net_price).
    let c2 = app
        .commit(
            &bob,
            json!({
                "parentCommitId": c1_id,
                "message": "Bob v2",
                "mutations": [
                    {
                        "assetType": "dashboard",
                        "assetId": "dash-sales",
                        "action": "update",
                        "baseBlobHash": dash_h1,
                        "payload": {
                            "title": "Sales v2",
                            "layout": [
                                { "chartId": "ch-a", "x": 0, "y": 0, "w": 8, "h": 4 },
                                { "chartId": "ch-b", "x": 8, "y": 0, "w": 4, "h": 4 }
                            ],
                            "filters": []
                        }
                    },
                    {
                        "assetType": "metric",
                        "assetId": "m-gmv",
                        "action": "update",
                        "baseBlobHash": gmv_h1,
                        "payload": {
                            "name": "GMV",
                            "description": "Gross Merchandise Value",
                            "datasetId": "ds-sales",
                            "expression": "SUM(net_price)"
                        }
                    }
                ]
            }),
        )
        .await;
    assert_eq!(c2.status, StatusCode::CREATED, "{}", c2.text());
    let c2_id = c2.json()["id"].as_str().unwrap().to_string();

    // Structural diff C1 -> C2 uses stable-ID pointers.
    let diff = app
        .send(authed_get(
            &format!("/api/v1/commits/diff?from={c1_id}&to={c2_id}"),
            &alice,
        ))
        .await;
    assert_eq!(diff.status, StatusCode::OK, "{}", diff.text());
    let entries = diff.json()["entries"].as_array().unwrap().clone();

    let dash_entry = entries
        .iter()
        .find(|e| e["assetType"] == "dashboard" && e["assetId"] == "dash-sales")
        .expect("dashboard diff missing");
    let dash_paths: Vec<&str> = dash_entry["fieldDiffs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert!(dash_paths.contains(&"/title"), "{dash_paths:?}");
    assert!(dash_paths.contains(&"/layout/ch-a/w"), "{dash_paths:?}");

    let metric_entry = entries
        .iter()
        .find(|e| e["assetType"] == "metric" && e["assetId"] == "m-gmv")
        .expect("metric diff missing");
    assert_eq!(metric_entry["fieldDiffs"][0]["path"], "/expression");
    assert_eq!(metric_entry["fieldDiffs"][0]["before"], "SUM(price)");
    assert_eq!(metric_entry["fieldDiffs"][0]["after"], "SUM(net_price)");

    // Blame attributes /expression to Bob (C2) and untouched /description to Alice (C1).
    let blame = app
        .send(authed_get(
            "/api/v1/blame?assetType=metric&assetId=m-gmv",
            &alice,
        ))
        .await;
    assert_eq!(blame.status, StatusCode::OK, "{}", blame.text());
    let fields = blame.json()["fields"].as_array().unwrap().clone();
    let expr_blame = fields.iter().find(|f| f["path"] == "/expression").unwrap();
    assert_eq!(expr_blame["authorEmail"], "bob@example.com");
    assert_eq!(expr_blame["commitId"], c2_id);
    let desc_blame = fields.iter().find(|f| f["path"] == "/description").unwrap();
    assert_eq!(desc_blame["authorEmail"], "alice@example.com");
    assert_eq!(desc_blame["commitId"], c1_id);

    // Partial rollback of metric m-gmv to C1 creates C3 keeping dashboard at "Sales v2".
    let rb = app
        .send(authed_json(
            "POST",
            &format!("/api/v1/commits/{c1_id}/rollback"),
            &alice,
            json!({
                "message": "revert GMV only",
                "assetTargets": [{ "assetType": "metric", "assetId": "m-gmv" }]
            }),
        ))
        .await;
    assert_eq!(rb.status, StatusCode::CREATED, "{}", rb.text());
    let c3_id = rb.json()["id"].as_str().unwrap().to_string();
    assert_ne!(c3_id, c1_id);
    assert_ne!(c3_id, c2_id);
    assert_eq!(rb.json()["parentCommitId"], c2_id);

    let ws = app
        .send(authed_get("/api/v1/workspace", &alice))
        .await
        .json();
    let gmv_expr = ws["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "m-gmv")
        .unwrap()["definition"]["expression"]
        .clone();
    assert_eq!(gmv_expr, "SUM(price)");
    let dash_title = ws["dashboards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == "dash-sales")
        .unwrap()["name"]
        .clone();
    assert_eq!(dash_title, "Sales v2");

    // History lists C3, C2, C1 in newest-first order (immutable).
    let history = app
        .send(authed_get("/api/v1/commits?limit=2", &alice))
        .await;
    assert_eq!(history.status, StatusCode::OK);
    let page1 = history.json();
    assert_eq!(page1.as_array().unwrap().len(), 2);
    assert_eq!(page1[0]["id"], c3_id);
    assert_eq!(page1[1]["id"], c2_id);
    let page2 = app
        .send(authed_get(
            &format!("/api/v1/commits?limit=2&cursor={c2_id}"),
            &alice,
        ))
        .await
        .json();
    assert_eq!(page2.as_array().unwrap().len(), 1);
    assert_eq!(page2[0]["id"], c1_id);

    let audits = app.state.store().list_audit_events(Some(20)).await.unwrap();
    assert!(audits.iter().any(|a| a.action == "workspace.rollback"));
}

#[tokio::test]
async fn ac13_malicious_metric_expression_rejected_at_commit() {
    let app = TestApp::new().await;
    app.bootstrap_admin("admin@example.com", "StrongPass!2026")
        .await;
    let admin = app.login("admin@example.com", "StrongPass!2026").await;
    let conn = app
        .upload_csv(&admin, "Sales CSV", "sales", SALES_CSV)
        .await;
    let conn_id = conn["id"].as_str().unwrap();

    let res = app
        .commit(
            &admin,
            json!({
                "parentCommitId": null,
                "message": "malicious metric",
                "mutations": [
                    {
                        "assetType": "dataset",
                        "assetId": "ds-sales",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Sales",
                            "connectorId": conn_id,
                            "sql": "SELECT amount FROM sales"
                        }
                    },
                    {
                        "assetType": "metric",
                        "assetId": "m-bad",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "bad",
                            "datasetId": "ds-sales",
                            "expression": "SUM(amount)) ; DROP TABLE sales --"
                        }
                    }
                ]
            }),
        )
        .await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST, "{}", res.text());
    assert_eq!(res.json()["error"]["code"], "QUERY_NOT_READ_ONLY");

    let commits = app.send(authed_get("/api/v1/commits", &admin)).await.json();
    assert_eq!(commits, json!([]));
}

#[tokio::test]
async fn ac15_shared_metric_isolation_and_ec3_fast_forward_vs_head_moved() {
    let app = TestApp::new().await;
    app.bootstrap_admin("admin@example.com", "StrongPass!2026")
        .await;
    let admin = app.login("admin@example.com", "StrongPass!2026").await;
    app.create_user(&admin, "viewer@example.com", "viewer", "ViewerPass!2026")
        .await;
    let viewer = app.login("viewer@example.com", "ViewerPass!2026").await;

    let conn = app
        .upload_csv(&admin, "Sales CSV", "sales", SALES_CSV)
        .await;
    let conn_id = conn["id"].as_str().unwrap();

    // C1: Sales and Ops dashboards share metric GMV = SUM(price) (= 720).
    let c1 = app
        .commit(
            &admin,
            json!({
                "parentCommitId": null,
                "message": "C1 shared metric",
                "mutations": [
                    {
                        "assetType": "dataset",
                        "assetId": "ds-sales",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Sales",
                            "connectorId": conn_id,
                            "sql": "SELECT price, net_price FROM sales"
                        }
                    },
                    {
                        "assetType": "metric",
                        "assetId": "m-gmv",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "gmv",
                            "datasetId": "ds-sales",
                            "expression": "SUM(price)"
                        }
                    },
                    {
                        "assetType": "chart",
                        "assetId": "ch-sales",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Sales GMV",
                            "datasetId": "ds-sales",
                            "chartType": "kpi",
                            "metricIds": ["m-gmv"],
                            "dimensionColumns": []
                        }
                    },
                    {
                        "assetType": "chart",
                        "assetId": "ch-ops",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Ops GMV",
                            "datasetId": "ds-sales",
                            "chartType": "kpi",
                            "metricIds": ["m-gmv"],
                            "dimensionColumns": []
                        }
                    },
                    {
                        "assetType": "dashboard",
                        "assetId": "dash-sales",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "title": "Sales",
                            "layout": [{ "chartId": "ch-sales", "x": 0, "y": 0, "w": 6, "h": 4 }],
                            "filters": []
                        }
                    },
                    {
                        "assetType": "dashboard",
                        "assetId": "dash-ops",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "title": "Ops",
                            "layout": [{ "chartId": "ch-ops", "x": 0, "y": 0, "w": 6, "h": 4 }],
                            "filters": []
                        }
                    }
                ]
            }),
        )
        .await;
    assert_eq!(c1.status, StatusCode::CREATED, "{}", c1.text());
    let c1_id = c1.json()["id"].as_str().unwrap().to_string();

    for dash in ["dash-sales", "dash-ops"] {
        let p = app
            .send(authed_empty(
                "POST",
                &format!("/api/v1/dashboards/{dash}/publish"),
                &admin,
            ))
            .await;
        assert_eq!(p.status, StatusCode::OK);
    }

    // C2: update GMV to SUM(net_price) (= 570), republish ONLY Sales.
    let gmv_h1 = app.workspace_head_hash(&admin, "metrics", "m-gmv").await;
    let c2 = app
        .commit(
            &admin,
            json!({
                "parentCommitId": c1_id,
                "message": "C2 net_price",
                "mutations": [
                    {
                        "assetType": "metric",
                        "assetId": "m-gmv",
                        "action": "update",
                        "baseBlobHash": gmv_h1,
                        "payload": {
                            "name": "gmv",
                            "datasetId": "ds-sales",
                            "expression": "SUM(net_price)"
                        }
                    }
                ]
            }),
        )
        .await;
    assert_eq!(c2.status, StatusCode::CREATED, "{}", c2.text());
    let c2_id = c2.json()["id"].as_str().unwrap().to_string();

    assert_eq!(
        app.send(authed_empty(
            "POST",
            "/api/v1/dashboards/dash-sales/publish",
            &admin
        ))
        .await
        .status,
        StatusCode::OK
    );

    // Sales serves 570 (SUM(net_price)), Ops STILL serves 720 (SUM(price))!
    let sales_data = app
        .send(authed_json(
            "POST",
            "/api/v1/dashboards/dash-sales/charts/ch-sales/data",
            &viewer,
            json!({}),
        ))
        .await
        .json();
    assert_eq!(sales_data["rows"], json!([[570]]));

    let ops_data = app
        .send(authed_json(
            "POST",
            "/api/v1/dashboards/dash-ops/charts/ch-ops/data",
            &viewer,
            json!({}),
        ))
        .await
        .json();
    assert_eq!(ops_data["rows"], json!([[720]]));

    // EC-3: concurrent disjoint edit from stale parentCommitId = C2 fast-forwards.
    let ch_sales_h = app.workspace_head_hash(&admin, "charts", "ch-sales").await;
    let ch_ops_h = app.workspace_head_hash(&admin, "charts", "ch-ops").await;

    let c3 = app
        .commit(
            &admin,
            json!({
                "parentCommitId": c2_id,
                "message": "C3 update ch-sales",
                "mutations": [{
                    "assetType": "chart",
                    "assetId": "ch-sales",
                    "action": "update",
                    "baseBlobHash": ch_sales_h,
                    "payload": {
                        "name": "Sales GMV v2",
                        "datasetId": "ds-sales",
                        "chartType": "kpi",
                        "metricIds": ["m-gmv"],
                        "dimensionColumns": []
                    }
                }]
            }),
        )
        .await;
    assert_eq!(c3.status, StatusCode::CREATED, "{}", c3.text());
    let c3_id = c3.json()["id"].as_str().unwrap().to_string();

    let c4 = app
        .commit(
            &admin,
            json!({
                "parentCommitId": c2_id,
                "message": "C4 disjoint update ch-ops",
                "mutations": [{
                    "assetType": "chart",
                    "assetId": "ch-ops",
                    "action": "update",
                    "baseBlobHash": ch_ops_h,
                    "payload": {
                        "name": "Ops GMV v2",
                        "datasetId": "ds-sales",
                        "chartType": "kpi",
                        "metricIds": ["m-gmv"],
                        "dimensionColumns": []
                    }
                }]
            }),
        )
        .await;
    assert_eq!(c4.status, StatusCode::CREATED, "{}", c4.text());
    assert_eq!(c4.json()["parentCommitId"], c3_id);

    // Overlapping edit with stale baseBlobHash fails with 409 HEAD_MOVED.
    let conflict = app
        .commit(
            &admin,
            json!({
                "parentCommitId": c2_id,
                "message": "stale edit ch-sales",
                "mutations": [{
                    "assetType": "chart",
                    "assetId": "ch-sales",
                    "action": "update",
                    "baseBlobHash": ch_sales_h,
                    "payload": {
                        "name": "Sales GMV stale",
                        "datasetId": "ds-sales",
                        "chartType": "kpi",
                        "metricIds": ["m-gmv"],
                        "dimensionColumns": []
                    }
                }]
            }),
        )
        .await;
    assert_eq!(conflict.status, StatusCode::CONFLICT, "{}", conflict.text());
    let c_body = conflict.json();
    assert_eq!(c_body["error"]["code"], "HEAD_MOVED");
    assert_eq!(c_body["error"]["details"]["headCommitId"], c4.json()["id"]);
    assert!(c_body["error"]["details"]["conflictingAssetIds"]
        .as_array()
        .unwrap()
        .iter()
        .any(|id| id == "ch-sales"));
}

#[tokio::test]
async fn ec7_fr6_and_fr11_referential_guards_and_replacing_mergetree_warning() {
    let app = TestApp::new().await;
    app.bootstrap_admin("admin@example.com", "StrongPass!2026")
        .await;
    let admin = app.login("admin@example.com", "StrongPass!2026").await;
    let conn = app
        .upload_csv(&admin, "Sales CSV", "sales", SALES_CSV)
        .await;
    let conn_id = conn["id"].as_str().unwrap().to_string();

    // C1: create ds -> m -> ch -> dash.
    let c1 = app
        .commit(
            &admin,
            json!({
                "parentCommitId": null,
                "message": "C1 full chain",
                "mutations": [
                    {
                        "assetType": "dataset",
                        "assetId": "ds-sales",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Sales",
                            "connectorId": conn_id,
                            "sql": "SELECT region, amount FROM sales"
                        }
                    },
                    {
                        "assetType": "metric",
                        "assetId": "m-sum",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "total",
                            "datasetId": "ds-sales",
                            "expression": "SUM(amount)"
                        }
                    },
                    {
                        "assetType": "chart",
                        "assetId": "ch-sales",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Sales",
                            "datasetId": "ds-sales",
                            "chartType": "bar",
                            "metricIds": ["m-sum"],
                            "dimensionColumns": ["region"]
                        }
                    },
                    {
                        "assetType": "dashboard",
                        "assetId": "dash-sales",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "title": "Sales",
                            "layout": [{ "chartId": "ch-sales", "x": 0, "y": 0, "w": 6, "h": 4 }],
                            "filters": []
                        }
                    }
                ]
            }),
        )
        .await;
    assert_eq!(c1.status, StatusCode::CREATED, "{}", c1.text());
    let c1_id = c1.json()["id"].as_str().unwrap().to_string();

    // Publish dashboard.
    assert_eq!(
        app.send(authed_empty(
            "POST",
            "/api/v1/dashboards/dash-sales/publish",
            &admin
        ))
        .await
        .status,
        StatusCode::OK
    );

    let ds_h = app
        .workspace_head_hash(&admin, "datasets", "ds-sales")
        .await;
    let m_h = app.workspace_head_hash(&admin, "metrics", "m-sum").await;
    let ch_h = app.workspace_head_hash(&admin, "charts", "ch-sales").await;
    let dash_h = app
        .workspace_head_hash(&admin, "dashboards", "dash-sales")
        .await;

    // Deleting referenced dataset, metric, chart, or published dashboard returns 409.
    for (asset_type, asset_id, base_hash) in [
        ("dataset", "ds-sales", &ds_h),
        ("metric", "m-sum", &m_h),
        ("chart", "ch-sales", &ch_h),
        ("dashboard", "dash-sales", &dash_h),
    ] {
        let res = app
            .commit(
                &admin,
                json!({
                    "parentCommitId": c1_id,
                    "message": format!("delete {asset_id}"),
                    "mutations": [{
                        "assetType": asset_type,
                        "assetId": asset_id,
                        "action": "delete",
                        "baseBlobHash": base_hash,
                        "payload": null
                    }]
                }),
            )
            .await;
        assert_eq!(
            res.status,
            StatusCode::CONFLICT,
            "deleting {asset_type}:{asset_id} must return 409: {}",
            res.text()
        );
    }

    // Deleting connector referenced by dataset returns 409 with datasetIds.
    let del_conn = app
        .send(authed_empty(
            "DELETE",
            &format!("/api/v1/connectors/{conn_id}"),
            &admin,
        ))
        .await;
    assert_eq!(del_conn.status, StatusCode::CONFLICT, "{}", del_conn.text());
    assert_eq!(
        del_conn.json()["error"]["details"]["datasetIds"],
        json!(["ds-sales"])
    );

    // Partial rollback breaking a live reference returns 409.
    let c2 = app
        .commit(
            &admin,
            json!({
                "parentCommitId": c1_id,
                "message": "add chart 2 and attach",
                "mutations": [
                    {
                        "assetType": "chart",
                        "assetId": "ch-2",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Chart 2",
                            "datasetId": "ds-sales",
                            "chartType": "kpi",
                            "metricIds": ["m-sum"],
                            "dimensionColumns": []
                        }
                    },
                    {
                        "assetType": "dashboard",
                        "assetId": "dash-sales",
                        "action": "update",
                        "baseBlobHash": dash_h,
                        "payload": {
                            "title": "Sales",
                            "layout": [
                                { "chartId": "ch-sales", "x": 0, "y": 0, "w": 6, "h": 4 },
                                { "chartId": "ch-2", "x": 6, "y": 0, "w": 6, "h": 4 }
                            ],
                            "filters": []
                        }
                    }
                ]
            }),
        )
        .await;
    assert_eq!(c2.status, StatusCode::CREATED, "{}", c2.text());
    let c2_id = c2.json()["id"].as_str().unwrap().to_string();

    let bad_rb = app
        .send(authed_json(
            "POST",
            &format!("/api/v1/commits/{c1_id}/rollback"),
            &admin,
            json!({
                "assetTargets": [{ "assetType": "chart", "assetId": "ch-2" }]
            }),
        ))
        .await;
    assert_eq!(bad_rb.status, StatusCode::CONFLICT, "{}", bad_rb.text());

    // Delete ds-sales in HEAD by detaching everything first, keeping dash-sales published at C1:
    // Connector delete MUST STILL return 409 because C1's pinned tree references ds-sales!
    let ch2_h = app.workspace_head_hash(&admin, "charts", "ch-2").await;
    let dash_h2 = app
        .workspace_head_hash(&admin, "dashboards", "dash-sales")
        .await;
    let c3 = app
        .commit(
            &admin,
            json!({
                "parentCommitId": c2_id,
                "message": "swap dashboard to another connector dataset and remove ds-sales from HEAD",
                "mutations": [
                    {
                        "assetType": "dashboard",
                        "assetId": "dash-sales",
                        "action": "update",
                        "baseBlobHash": dash_h2,
                        "payload": { "title": "Sales Empty", "layout": [], "filters": [] }
                    },
                    {
                        "assetType": "chart",
                        "assetId": "ch-sales",
                        "action": "delete",
                        "baseBlobHash": ch_h,
                        "payload": null
                    },
                    {
                        "assetType": "chart",
                        "assetId": "ch-2",
                        "action": "delete",
                        "baseBlobHash": ch2_h,
                        "payload": null
                    },
                    {
                        "assetType": "metric",
                        "assetId": "m-sum",
                        "action": "delete",
                        "baseBlobHash": m_h,
                        "payload": null
                    },
                    {
                        "assetType": "dataset",
                        "assetId": "ds-sales",
                        "action": "delete",
                        "baseBlobHash": ds_h,
                        "payload": null
                    }
                ]
            }),
        )
        .await;
    assert_eq!(c3.status, StatusCode::CREATED, "{}", c3.text());

    let del_conn_pinned = app
        .send(authed_empty(
            "DELETE",
            &format!("/api/v1/connectors/{conn_id}"),
            &admin,
        ))
        .await;
    assert_eq!(
        del_conn_pinned.status,
        StatusCode::CONFLICT,
        "connector still used in C1 pinned tree must return 409: {}",
        del_conn_pinned.text()
    );
    assert_eq!(
        del_conn_pinned.json()["error"]["details"]["datasetIds"],
        json!(["ds-sales"])
    );

    // FR-11: ClickHouse sync pipeline target table queried without FINAL surfaces warning in workspace.
    let now = "2026-12-22T00:00:00.000Z";
    let ch_conn = calma_store::ConnectorRecord {
        id: "ch-target".to_string(),
        name: "CH".to_string(),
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
        last_tested_at: Some(now.to_string()),
        created_by: app
            .state
            .store()
            .list_users(None, 0)
            .await
            .unwrap()
            .remove(0)
            .id,
        created_at: now.to_string(),
        updated_at: now.to_string(),
    };
    app.state.store().create_connector(&ch_conn).await.unwrap();
    app.state
        .store()
        .create_sync_pipeline(&SyncPipeline {
            id: "pipe-1".to_string(),
            name: "orders_sync".to_string(),
            source_connector_id: conn_id.clone(),
            source_schema: "public".to_string(),
            source_table: "sales".to_string(),
            target_connector_id: "ch-target".to_string(),
            target_database: "analytics".to_string(),
            target_table: "orders_rmt".to_string(),
            primary_key: vec!["id".to_string()],
            mode: SyncMode::FullSnapshot,
            cursor_column: None,
            cursor_type: None,
            last_cursor_value: None,
            schema_policy: SchemaPolicy::PauseAndWarn,
            target_schema_snapshot_json: None,
            batch_size: 1000,
            cursor_lookback_seconds: 0,
            cursor_safety_lag_seconds: 0,
            exclude_columns: vec![],
            description: String::new(),
            owner_id: ch_conn.created_by.clone(),
            created_by: ch_conn.created_by.clone(),
            created_at: now.to_string(),
            updated_at: now.to_string(),
        })
        .await
        .unwrap();

    let c3_id = c3.json()["id"].as_str().unwrap().to_string();
    let c4 = app
        .commit(
            &admin,
            json!({
                "parentCommitId": c3_id,
                "message": "dataset without FINAL",
                "mutations": [{
                    "assetType": "dataset",
                    "assetId": "ds-ch-no-final",
                    "action": "create",
                    "baseBlobHash": null,
                    "payload": {
                        "name": "Orders RMT",
                        "connectorId": "ch-target",
                        "sql": "SELECT id, amount FROM analytics.orders_rmt"
                    }
                }]
            }),
        )
        .await;
    assert_eq!(c4.status, StatusCode::CREATED, "{}", c4.text());

    let ws = app
        .send(authed_get("/api/v1/workspace", &admin))
        .await
        .json();
    let ds = ws["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == "ds-ch-no-final")
        .unwrap();
    let warnings = ds["warnings"].as_array().unwrap();
    assert!(
        !warnings.is_empty(),
        "expected FR-11 ReplacingMergeTree warning: {ds}"
    );
}

#[tokio::test]
async fn fr10a5_commit_guards_composed_chart_and_dependent_assets_on_dataset_change() {
    let app = TestApp::new().await;
    app.bootstrap_admin("admin@example.com", "StrongPass!2026")
        .await;
    let admin = app.login("admin@example.com", "StrongPass!2026").await;
    let conn = app
        .upload_csv(&admin, "Sales CSV", "sales", SALES_CSV)
        .await;
    let conn_id = conn["id"].as_str().unwrap().to_string();

    // Seed a valid Dataset + Metric using backtick identifier quoting (accepted by GenericDialect)
    // and a Chart referencing both.
    let c1 = app
        .commit(
            &admin,
            json!({
                "parentCommitId": null,
                "message": "C1 local_file dataset + backtick metric + chart",
                "mutations": [
                    {
                        "assetType": "dataset",
                        "assetId": "ds-sales",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Sales",
                            "connectorId": conn_id,
                            "sql": "SELECT * FROM sales"
                        }
                    },
                    {
                        "assetType": "metric",
                        "assetId": "m-bt",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "total_amount",
                            "datasetId": "ds-sales",
                            "expression": "SUM(`amount`)"
                        }
                    },
                    {
                        "assetType": "chart",
                        "assetId": "ch-sales",
                        "action": "create",
                        "baseBlobHash": null,
                        "payload": {
                            "name": "Sales Bar",
                            "datasetId": "ds-sales",
                            "chartType": "bar",
                            "metricIds": ["m-bt"],
                            "dimensionColumns": ["region"]
                        }
                    }
                ]
            }),
        )
        .await;
    assert_eq!(c1.status, StatusCode::CREATED, "{}", c1.text());
    let c1_id = c1.json()["id"].as_str().unwrap().to_string();

    // 1. Committing a Chart with an invalid/empty composition fails at commit time (400).
    let bad_chart = app
        .commit(
            &admin,
            json!({
                "parentCommitId": c1_id,
                "message": "invalid empty chart",
                "mutations": [{
                    "assetType": "chart",
                    "assetId": "ch-empty",
                    "action": "create",
                    "baseBlobHash": null,
                    "payload": {
                        "name": "Empty",
                        "datasetId": "ds-sales",
                        "chartType": "table",
                        "metricIds": [],
                        "dimensionColumns": []
                    }
                }]
            }),
        )
        .await;
    assert_eq!(
        bad_chart.status,
        StatusCode::BAD_REQUEST,
        "{}",
        bad_chart.text()
    );
    assert_eq!(bad_chart.json()["error"]["code"], "VALIDATION_ERROR");

    // 2. Committing a Chart with a NUL-byte identifier fails at commit time (400).
    let nul_chart = app
        .commit(
            &admin,
            json!({
                "parentCommitId": c1_id,
                "message": "invalid nul column chart",
                "mutations": [{
                    "assetType": "chart",
                    "assetId": "ch-nul",
                    "action": "create",
                    "baseBlobHash": null,
                    "payload": {
                        "name": "Nul",
                        "datasetId": "ds-sales",
                        "chartType": "bar",
                        "metricIds": ["m-bt"],
                        "dimensionColumns": ["region\0drop"]
                    }
                }]
            }),
        )
        .await;
    assert_eq!(
        nul_chart.status,
        StatusCode::BAD_REQUEST,
        "{}",
        nul_chart.text()
    );
    assert_eq!(nul_chart.json()["error"]["code"], "VALIDATION_ERROR");

    // 3. Updating Dataset to a PostgreSQL connector MUST re-validate unchanged dependent
    //    Metric `m-bt` (backtick quoting fails PostgreSqlDialect) and reject with 400 QUERY_NOT_READ_ONLY.
    let now = "2026-12-22T00:00:00.000Z";
    let admin_id = app
        .state
        .store()
        .list_users(None, 0)
        .await
        .unwrap()
        .remove(0)
        .id;
    let pg_conn = calma_store::ConnectorRecord {
        id: "pg-target".to_string(),
        name: "PG".to_string(),
        connector_type: "postgres".to_string(),
        host: Some("127.0.0.1".to_string()),
        port: Some(5432),
        database_name: Some("analytics".to_string()),
        schema_name: Some("public".to_string()),
        username: Some("postgres".to_string()),
        password_ciphertext: None,
        password_nonce: None,
        key_id: None,
        tls: false,
        status: "connected".to_string(),
        last_error: None,
        last_tested_at: Some(now.to_string()),
        created_by: admin_id,
        created_at: now.to_string(),
        updated_at: now.to_string(),
    };
    app.state.store().create_connector(&pg_conn).await.unwrap();

    let ds_h = app
        .workspace_head_hash(&admin, "datasets", "ds-sales")
        .await;
    let switch_pg = app
        .commit(
            &admin,
            json!({
                "parentCommitId": c1_id,
                "message": "switch ds-sales to postgres",
                "mutations": [{
                    "assetType": "dataset",
                    "assetId": "ds-sales",
                    "action": "update",
                    "baseBlobHash": ds_h,
                    "payload": {
                        "name": "Sales",
                        "connectorId": "pg-target",
                        "sql": "SELECT region, amount FROM public.sales"
                    }
                }]
            }),
        )
        .await;
    assert_eq!(
        switch_pg.status,
        StatusCode::BAD_REQUEST,
        "{}",
        switch_pg.text()
    );
    assert_eq!(switch_pg.json()["error"]["code"], "QUERY_NOT_READ_ONLY");

    // Confirm no extra commit was created.
    let commits = app.send(authed_get("/api/v1/commits", &admin)).await.json();
    assert_eq!(commits.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn concurrent_disjoint_commits_serialize_and_preserve_integrity() {
    let app = TestApp::new().await;
    app.bootstrap_admin("admin@example.com", "StrongPass!2026")
        .await;
    let admin = app.login("admin@example.com", "StrongPass!2026").await;
    let conn = app
        .upload_csv(&admin, "Sales CSV", "sales", SALES_CSV)
        .await;
    let conn_id = conn["id"].as_str().unwrap().to_string();

    let c1 = app
        .commit(
            &admin,
            json!({
                "parentCommitId": null,
                "message": "C1 seed dataset",
                "mutations": [{
                    "assetType": "dataset",
                    "assetId": "ds-1",
                    "action": "create",
                    "baseBlobHash": null,
                    "payload": {
                        "name": "Sales",
                        "connectorId": conn_id,
                        "sql": "SELECT region, amount FROM sales"
                    }
                }]
            }),
        )
        .await;
    assert_eq!(c1.status, StatusCode::CREATED, "{}", c1.text());
    let c1_id = c1.json()["id"].as_str().unwrap().to_string();
    let ds1_h = app.workspace_head_hash(&admin, "datasets", "ds-1").await;

    let create_chart = app.commit(
        &admin,
        json!({
            "parentCommitId": c1_id,
            "message": "create chart referencing ds-1",
            "mutations": [{
                "assetType": "chart",
                "assetId": "ch-1",
                "action": "create",
                "baseBlobHash": null,
                "payload": {
                    "name": "Chart 1",
                    "datasetId": "ds-1",
                    "chartType": "table",
                    "metricIds": [],
                    "dimensionColumns": ["region"]
                }
            }]
        }),
    );

    let delete_dataset = app.commit(
        &admin,
        json!({
            "parentCommitId": c1_id,
            "message": "delete ds-1",
            "mutations": [{
                "assetType": "dataset",
                "assetId": "ds-1",
                "action": "delete",
                "baseBlobHash": ds1_h,
                "payload": null
            }]
        }),
    );

    let (res_a, res_b) = tokio::join!(create_chart, delete_dataset);
    let statuses = [res_a.status, res_b.status];
    let created_count = statuses
        .iter()
        .filter(|s| **s == StatusCode::CREATED)
        .count();
    let conflict_count = statuses
        .iter()
        .filter(|s| **s == StatusCode::CONFLICT)
        .count();
    assert_eq!(
        (created_count, conflict_count),
        (1, 1),
        "expected exactly one 201 and one 409, got {statuses:?}: A={} B={}",
        res_a.text(),
        res_b.text()
    );

    let ws = app
        .send(authed_get("/api/v1/workspace", &admin))
        .await
        .json();
    let has_ds = ws["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["id"] == "ds-1");
    let has_ch = ws["charts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["id"] == "ch-1");
    assert!(
        !has_ch || has_ds,
        "HEAD must stay referentially intact: ds-1={has_ds}, ch-1={has_ch}"
    );
}
