//! Calma Spec 01B — process tracking: descriptions and owners, complete change
//! history, and runs that survive deletion.
//!
//! Drives the real router against a real SQLite store (`Zero Simulation`).

use std::collections::{BTreeSet, HashMap};
use std::io::{Cursor, Write};

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use calma_api::{build_api_router, hash_bootstrap_token, AppState};
use calma_auth::LoginRateLimiter;
use calma_core::{AppConfig, SecretCipher};
use calma_store::SqliteStore;
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};
use tempfile::TempDir;
use tower::ServiceExt;

const BOOTSTRAP_TOKEN: &str = "spec01b-bootstrap-token";
const ORIGIN: &str = "http://localhost:8080";
const PASSWORD: &str = "StrongPass!2026";

struct TestApp {
    dir: TempDir,
    pool: SqlitePool,
    router: Router,
}

struct TestResponse {
    status: StatusCode,
    body: Vec<u8>,
    cookie: Option<String>,
}

impl TestResponse {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }

    fn expect(self, status: StatusCode) -> Value {
        assert_eq!(self.status, status, "{}", self.text());
        self.json()
    }
}

/// A signed-in user.
struct Caller {
    id: String,
    cookie: String,
}

/// One `audit_events` row.
struct Event {
    actor_id: Option<String>,
    action: String,
    target_id: Option<String>,
    details: Value,
}

impl Event {
    /// The recorded changes as `field -> (before, after)`.
    fn changes(&self) -> HashMap<String, (Value, Value)> {
        self.details["changes"]
            .as_array()
            .unwrap_or_else(|| panic!("{} must record changes: {}", self.action, self.details))
            .iter()
            .map(|c| {
                (
                    c["field"].as_str().unwrap().to_string(),
                    (c["before"].clone(), c["after"].clone()),
                )
            })
            .collect()
    }
}

impl TestApp {
    async fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let store = SqliteStore::connect(&dir.path().join("calma.db"))
            .await
            .unwrap();
        let pool = store.pool().clone();
        let env = HashMap::from([
            ("CALMA_ENV".to_string(), "development".to_string()),
            (
                "CALMA_DATA_DIR".to_string(),
                dir.path().display().to_string(),
            ),
            ("CALMA_MASTER_KEY".to_string(), "11".repeat(32)),
            ("CALMA_PORT".to_string(), "8080".to_string()),
            (
                "CALMA_BOOTSTRAP_TOKEN".to_string(),
                BOOTSTRAP_TOKEN.to_string(),
            ),
        ]);
        let config = AppConfig::from_env_map(&env).unwrap();
        let cipher = SecretCipher::from_key_bytes(config.master_key);
        let state = AppState::new(
            config,
            store,
            cipher,
            LoginRateLimiter::new(5, 900),
            Some(hash_bootstrap_token(BOOTSTRAP_TOKEN)),
        );
        Self {
            dir,
            pool,
            router: build_api_router(state),
        }
    }

    async fn send(&self, req: Request<Body>) -> TestResponse {
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let cookie = resp
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.split(';').next().unwrap().to_string());
        let status = resp.status();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec();
        TestResponse {
            status,
            body,
            cookie,
        }
    }

    async fn call(&self, method: &str, uri: &str, cookie: &str, body: Value) -> TestResponse {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "application/json");
        if !cookie.is_empty() {
            req = req.header(header::COOKIE, cookie);
        }
        let body = if body.is_null() {
            Body::empty()
        } else {
            Body::from(body.to_string())
        };
        self.send(req.body(body).unwrap()).await
    }

    async fn upload(&self, uri: &str, cookie: &str, parts: &[(&str, &str, &[u8])]) -> TestResponse {
        let boundary = "----CalmaSpec01B";
        let mut body = Vec::new();
        for (field, filename, data) in parts {
            let file = if filename.is_empty() {
                String::new()
            } else {
                format!("; filename=\"{filename}\"")
            };
            write!(
                body,
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"{file}\r\n\r\n"
            )
            .unwrap();
            body.extend_from_slice(data);
            body.extend_from_slice(b"\r\n");
        }
        write!(body, "--{boundary}--\r\n").unwrap();
        self.send(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header(header::COOKIE, cookie)
                .header(header::ORIGIN, ORIGIN)
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .unwrap(),
        )
        .await
    }

    async fn sign_in(&self, email: &str) -> Caller {
        let resp = self
            .call(
                "POST",
                "/api/v1/auth/login",
                "",
                json!({ "email": email, "password": PASSWORD }),
            )
            .await;
        let cookie = resp.cookie.clone().expect("login must set a cookie");
        let me = self
            .call("GET", "/api/v1/auth/me", &cookie, Value::Null)
            .await
            .expect(StatusCode::OK);
        Caller {
            id: me["id"].as_str().unwrap().to_string(),
            cookie,
        }
    }

    async fn admin(&self) -> Caller {
        self.call(
            "POST",
            "/api/v1/auth/bootstrap",
            "",
            json!({
                "email": "admin@example.com", "name": "Ada Admin", "password": PASSWORD,
                "bootstrapToken": BOOTSTRAP_TOKEN,
            }),
        )
        .await
        .expect(StatusCode::CREATED);
        self.sign_in("admin@example.com").await
    }

    async fn user(&self, admin: &Caller, name: &str, role: &str) -> Caller {
        let email = format!("{name}@example.com");
        self.call(
            "POST",
            "/api/v1/users",
            &admin.cookie,
            json!({ "email": email, "name": name, "password": PASSWORD, "role": role }),
        )
        .await
        .expect(StatusCode::CREATED);
        self.sign_in(&email).await
    }

    async fn connector(&self, by: &Caller, name: &str, kind: &str) -> String {
        id_of(
            &self
                .call(
                    "POST",
                    "/api/v1/connectors",
                    &by.cookie,
                    json!({
                        "name": name, "type": kind, "host": "db.internal", "port": 5432,
                        "database": "appdb", "username": "calma", "password": "first-secret",
                    }),
                )
                .await
                .expect(StatusCode::CREATED),
        )
    }

    async fn pipeline(&self, by: &Caller, name: &str, source: &str, target: &str) -> String {
        id_of(
            &self
                .call(
                    "POST",
                    "/api/v1/sync-pipelines",
                    &by.cookie,
                    pipeline_body(name, source, target),
                )
                .await
                .expect(StatusCode::CREATED),
        )
    }

    async fn dbt_project(&self, by: &Caller, name: &str, target: &str) -> String {
        id_of(
            &self
                .call(
                    "POST",
                    "/api/v1/dbt-projects",
                    &by.cookie,
                    json!({
                        "name": name, "sourceMode": "managed_bundle",
                        "targetConnectorId": target, "targetSchema": "analytics",
                    }),
                )
                .await
                .expect(StatusCode::CREATED),
        )
    }

    async fn import_artifacts(&self, by: &Caller, project: &str) -> Value {
        let manifest = json!({
            "metadata": { "dbt_schema_version": "https://schemas.getdbt.com/dbt/manifest/v12.json" },
            "sources": {},
            "nodes": { "model.shop.orders": {
                "unique_id": "model.shop.orders", "resource_type": "model",
                "package_name": "shop", "name": "orders", "schema": "analytics",
                "alias": "orders", "config": { "materialized": "view" }, "columns": {},
            } },
        });
        let results = json!({
            "metadata": { "dbt_schema_version": "https://schemas.getdbt.com/dbt/run-results/v6.json" },
            "results": [{
                "unique_id": "model.shop.orders", "status": "success", "execution_time": 0.1,
            }],
        });
        self.upload(
            &format!("/api/v1/dbt-projects/{project}/artifacts"),
            &by.cookie,
            &[
                ("manifest", "manifest.json", manifest.to_string().as_bytes()),
                (
                    "runResults",
                    "run_results.json",
                    results.to_string().as_bytes(),
                ),
            ],
        )
        .await
        .expect(StatusCode::OK)
    }

    /// Run a pipeline and finish the run without a worker.
    async fn finished_run(&self, by: &Caller, pipeline: &str) -> String {
        let run = self
            .call(
                "POST",
                &format!("/api/v1/sync-pipelines/{pipeline}/run"),
                &by.cookie,
                Value::Null,
            )
            .await
            .expect(StatusCode::ACCEPTED);
        sqlx::query("UPDATE sync_runs SET status = 'success' WHERE id = ?")
            .bind(run["id"].as_str().unwrap())
            .execute(&self.pool)
            .await
            .unwrap();
        id_of(&run)
    }

    async fn events(&self, target_id: &str) -> Vec<Event> {
        sqlx::query("SELECT * FROM audit_events WHERE target_id = ? ORDER BY rowid")
            .bind(target_id)
            .fetch_all(&self.pool)
            .await
            .unwrap()
            .iter()
            .map(|row| Event {
                actor_id: row.get("actor_id"),
                action: row.get("action"),
                target_id: row.get("target_id"),
                details: row
                    .get::<Option<String>, _>("details_json")
                    .map(|raw| serde_json::from_str(&raw).unwrap())
                    .unwrap_or(Value::Null),
            })
            .collect()
    }

    async fn events_named(&self, target_id: &str, action: &str) -> Vec<Event> {
        let mut events = self.events(target_id).await;
        events.retain(|e| e.action == action);
        events
    }

    async fn count(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(&self.pool).await.unwrap()
    }
}

fn id_of(value: &Value) -> String {
    value["id"].as_str().expect("id").to_string()
}

fn pipeline_body(name: &str, source: &str, target: &str) -> Value {
    json!({
        "name": name, "sourceConnectorId": source, "sourceSchema": "public",
        "sourceTable": "orders", "targetConnectorId": target, "targetDatabase": "analytics",
        "targetTable": "orders_sync", "primaryKey": ["id"], "mode": "incremental",
        "cursorColumn": "id", "cursorType": "int64", "schemaPolicy": "auto_add_nullable",
    })
}

fn bundle() -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(&mut buf);
    let options = zip::write::SimpleFileOptions::default();
    for (path, text) in [
        ("dbt_project.yml", "name: 'shop'\nversion: '1.0.0'\n"),
        ("models/orders.sql", "select 1 as id\n"),
    ] {
        zip.start_file(path, options).unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    buf.into_inner()
}

fn keys(value: &Value) -> BTreeSet<String> {
    value
        .as_object()
        .unwrap_or_else(|| panic!("object expected, got {value}"))
        .keys()
        .cloned()
        .collect()
}

#[tokio::test]
async fn ac_01_description_and_owner() {
    let app = TestApp::new().await;
    let admin = app.admin().await;
    let editor = app.user(&admin, "erin", "editor").await;
    let second = app.user(&admin, "sam", "editor").await;
    let disabled = app.user(&admin, "dan", "editor").await;
    let viewer = app.user(&admin, "vic", "viewer").await;
    app.call(
        "PATCH",
        &format!("/api/v1/users/{}", disabled.id),
        &admin.cookie,
        json!({ "disabled": true }),
    )
    .await
    .expect(StatusCode::OK);
    let pg = app.connector(&editor, "pg", "postgres").await;
    let ch = app.connector(&editor, "ch", "clickhouse").await;
    let pipeline = app.pipeline(&editor, "orders", &pg, &ch).await;
    let project = app.dbt_project(&editor, "shop", &ch).await;
    sqlx::query(
        "UPDATE sync_pipelines SET last_cursor_value = '100', target_schema_snapshot_json = '[]'",
    )
    .execute(&app.pool)
    .await
    .unwrap();

    for uri in [
        format!("/api/v1/sync-pipelines/{pipeline}"),
        format!("/api/v1/dbt-projects/{project}"),
    ] {
        let fresh = app
            .call("GET", &uri, &editor.cookie, Value::Null)
            .await
            .expect(StatusCode::OK);
        assert_eq!(fresh["description"], "");
        assert_eq!(
            fresh["owner"],
            json!({ "id": editor.id, "name": "erin", "disabled": false })
        );

        let long = "é".repeat(2_000);
        let updated = app
            .call(
                "PATCH",
                &uri,
                &editor.cookie,
                json!({ "description": long, "ownerId": second.id }),
            )
            .await
            .expect(StatusCode::OK);
        assert_eq!(updated["description"], long);
        assert_eq!(updated["owner"]["id"], second.id);

        for bad in [
            json!({ "ownerId": disabled.id }),
            json!({ "ownerId": viewer.id }),
            json!({ "ownerId": "nobody" }),
            json!({ "description": "x".repeat(2_001) }),
        ] {
            let error = app
                .call("PATCH", &uri, &editor.cookie, bad)
                .await
                .expect(StatusCode::BAD_REQUEST);
            assert_eq!(error["error"]["code"], "VALIDATION_ERROR", "{error}");
        }
        let after = app
            .call("GET", &uri, &editor.cookie, Value::Null)
            .await
            .expect(StatusCode::OK);
        assert_eq!(after["description"], long);
        assert_eq!(after["owner"]["id"], second.id);
    }

    let (cursor, snapshot): (Option<String>, Option<String>) =
        sqlx::query_as("SELECT last_cursor_value, target_schema_snapshot_json FROM sync_pipelines")
            .fetch_one(&app.pool)
            .await
            .unwrap();
    assert_eq!(cursor.as_deref(), Some("100"));
    assert_eq!(snapshot.as_deref(), Some("[]"));

    // EC-2: a form that sends the current owner again still works after the
    // owner was disabled, and the owner is shown as disabled.
    app.call(
        "PATCH",
        &format!("/api/v1/users/{}", second.id),
        &admin.cookie,
        json!({ "disabled": true }),
    )
    .await
    .expect(StatusCode::OK);
    let kept = app
        .call(
            "PATCH",
            &format!("/api/v1/sync-pipelines/{pipeline}"),
            &editor.cookie,
            json!({ "ownerId": second.id, "description": "nightly" }),
        )
        .await
        .expect(StatusCode::OK);
    assert_eq!(kept["owner"]["disabled"], true);
}

#[tokio::test]
async fn ac_02_every_changed_field_is_recorded() {
    let app = TestApp::new().await;
    let admin = app.admin().await;
    let pg = app.connector(&admin, "pg", "postgres").await;
    let ch = app.connector(&admin, "ch", "clickhouse").await;
    let pipeline = app.pipeline(&admin, "orders", &pg, &ch).await;
    sqlx::query("UPDATE sync_pipelines SET last_cursor_value = '100'")
        .execute(&app.pool)
        .await
        .unwrap();

    for _ in 0..2 {
        app.call(
            "PATCH",
            &format!("/api/v1/sync-pipelines/{pipeline}"),
            &admin.cookie,
            json!({ "sourceTable": "orders_v2", "batchSize": 500 }),
        )
        .await
        .expect(StatusCode::OK);
    }

    let updates = app.events_named(&pipeline, "sync_pipeline.update").await;
    assert_eq!(
        updates.len(),
        1,
        "an update without a change is not a change"
    );
    assert_eq!(updates[0].details["name"], "orders");
    assert_eq!(
        updates[0].changes(),
        HashMap::from([
            (
                "sourceTable".to_string(),
                (json!("orders"), json!("orders_v2"))
            ),
            ("batchSize".to_string(), (json!(10_000), json!(500))),
            ("lastCursorValue".to_string(), (json!("100"), Value::Null)),
        ])
    );
}

#[tokio::test]
async fn ac_03_every_kind_of_change_has_one_event() {
    let app = TestApp::new().await;
    let admin = app.admin().await;
    let cookie = &admin.cookie;

    let pg = app.connector(&admin, "pg", "postgres").await;
    let ch = app.connector(&admin, "ch", "clickhouse").await;
    let pipeline = app.pipeline(&admin, "orders", &pg, &ch).await;
    let project = app.dbt_project(&admin, "shop", &ch).await;
    let file = app
        .upload(
            "/api/v1/connectors/upload",
            cookie,
            &[
                ("name", "", b"files"),
                ("tableName", "", b"sales"),
                ("file", "sales.csv", b"id,amount\n1,10\n"),
            ],
        )
        .await
        .expect(StatusCode::CREATED);
    let file_connector = id_of(&file);
    let table = id_of(&file["tables"][0]);

    let pipeline_dto = app
        .call(
            "GET",
            &format!("/api/v1/sync-pipelines/{pipeline}"),
            cookie,
            Value::Null,
        )
        .await
        .json();
    let project_dto = app
        .call(
            "GET",
            &format!("/api/v1/dbt-projects/{project}"),
            cookie,
            Value::Null,
        )
        .await
        .json();

    let queryable = file["tables"][0]["isQueryable"].as_bool().unwrap();
    for _ in 0..2 {
        app.call(
            "PATCH",
            &format!("/api/v1/connectors/{file_connector}/tables/{table}"),
            cookie,
            json!({ "isQueryable": !queryable }),
        )
        .await
        .expect(StatusCode::OK);
    }
    app.upload(
        &format!("/api/v1/dbt-projects/{project}/bundle"),
        cookie,
        &[("file", "shop.zip", &bundle())],
    )
    .await
    .expect(StatusCode::OK);
    app.import_artifacts(&admin, &project).await;

    for uri in [
        format!("/api/v1/connectors/{pg}"),
        format!("/api/v1/sync-pipelines/{pipeline}"),
        format!("/api/v1/dbt-projects/{project}"),
    ] {
        app.call("PATCH", &uri, cookie, json!({ "name": "renamed" }))
            .await
            .expect(StatusCode::OK);
    }
    for uri in [
        format!("/api/v1/sync-pipelines/{pipeline}"),
        format!("/api/v1/dbt-projects/{project}"),
        format!("/api/v1/connectors/{pg}"),
        format!("/api/v1/connectors/{file_connector}"),
    ] {
        app.call("DELETE", &uri, cookie, Value::Null)
            .await
            .expect(StatusCode::NO_CONTENT);
    }

    for (target, action, name) in [
        (&pg, "connector.create", "pg"),
        (&pg, "connector.update", "renamed"),
        (&pg, "connector.delete", "renamed"),
        (&file_connector, "connector.create", "files"),
        (&file_connector, "connector.upload", "files"),
        (&file_connector, "connector.delete", "files"),
        (&table, "connector.table.toggle", "files"),
        (&pipeline, "sync_pipeline.create", "orders"),
        (&pipeline, "sync_pipeline.update", "renamed"),
        (&pipeline, "sync_pipeline.delete", "renamed"),
        (&project, "dbt_project.create", "shop"),
        (&project, "dbt_project.upload_bundle", "shop"),
        (&project, "dbt_project.import_artifacts", "shop"),
        (&project, "dbt_project.update", "renamed"),
        (&project, "dbt_project.delete", "renamed"),
    ] {
        let events = app.events_named(target, action).await;
        assert_eq!(events.len(), 1, "{action} must have exactly one event");
        let event = &events[0];
        assert_eq!(event.actor_id.as_ref(), Some(&admin.id), "{action}");
        assert_eq!(event.target_id.as_ref(), Some(target), "{action}");
        assert_eq!(event.details["name"], name, "{action}");
        if action.ends_with(".create") || action.ends_with(".delete") {
            assert_eq!(event.details["definition"]["name"], name, "{action}");
        } else {
            assert!(!event.changes().is_empty(), "{action}");
        }
    }

    // FR-6: the history holds only fields that the object's own response shows.
    for (target, action, dto) in [
        (&pipeline, "sync_pipeline.create", &pipeline_dto),
        (&project, "dbt_project.create", &project_dto),
        (&file_connector, "connector.create", &file),
    ] {
        let event = app.events_named(target, action).await.remove(0);
        let extra: Vec<_> = keys(&event.details["definition"])
            .difference(&keys(dto))
            .cloned()
            .collect();
        assert!(
            extra.is_empty(),
            "{action} records unknown fields {extra:?}"
        );
    }
    let settings = &app
        .events_named(&pipeline, "sync_pipeline.create")
        .await
        .remove(0)
        .details["definition"];
    for field in [
        "sourceConnectorId",
        "sourceTable",
        "targetTable",
        "primaryKey",
        "mode",
        "cursorColumn",
        "schemaPolicy",
        "excludeColumns",
        "description",
        "owner",
    ] {
        assert!(settings.get(field).is_some(), "missing {field}: {settings}");
    }
}

#[tokio::test]
async fn ac_04_change_and_record_are_saved_together() {
    let app = TestApp::new().await;
    let admin = app.admin().await;
    let pg = app.connector(&admin, "pg", "postgres").await;
    let ch = app.connector(&admin, "ch", "clickhouse").await;
    let updated = app.pipeline(&admin, "updated", &pg, &ch).await;
    let deleted = app.pipeline(&admin, "deleted", &pg, &ch).await;

    sqlx::query(
        "CREATE TRIGGER no_audit BEFORE INSERT ON audit_events
         BEGIN SELECT RAISE(ABORT, 'audit is unavailable'); END",
    )
    .execute(&app.pool)
    .await
    .unwrap();
    let update = app
        .call(
            "PATCH",
            &format!("/api/v1/sync-pipelines/{updated}"),
            &admin.cookie,
            json!({ "batchSize": 7 }),
        )
        .await;
    assert!(update.status.is_server_error(), "{}", update.text());
    let delete = app
        .call(
            "DELETE",
            &format!("/api/v1/sync-pipelines/{deleted}"),
            &admin.cookie,
            Value::Null,
        )
        .await;
    assert!(delete.status.is_server_error(), "{}", delete.text());
    sqlx::query("DROP TRIGGER no_audit")
        .execute(&app.pool)
        .await
        .unwrap();

    let listed = app
        .call("GET", "/api/v1/sync-pipelines", &admin.cookie, Value::Null)
        .await
        .expect(StatusCode::OK);
    assert_eq!(listed.as_array().unwrap().len(), 2);
    assert!(listed
        .as_array()
        .unwrap()
        .iter()
        .all(|p| p["batchSize"] == 10_000));

    let uri = format!("/api/v1/sync-pipelines/{updated}");
    for i in 0..50 {
        let (a, b) = tokio::join!(
            app.call(
                "PATCH",
                &uri,
                &admin.cookie,
                json!({ "batchSize": 100 + i })
            ),
            app.call(
                "PATCH",
                &uri,
                &admin.cookie,
                json!({ "batchSize": 900 + i })
            ),
        );
        a.expect(StatusCode::OK);
        b.expect(StatusCode::OK);
    }
    let mut current = json!(10_000);
    let history = app.events_named(&updated, "sync_pipeline.update").await;
    assert!(history.len() >= 50, "only {} events", history.len());
    for event in history {
        let (before, after) = event.changes()["batchSize"].clone();
        assert_eq!(before, current, "an event must start where the last ended");
        current = after;
    }
}

#[tokio::test]
async fn ac_05_history_without_secrets() {
    let app = TestApp::new().await;
    let admin = app.admin().await;
    let pg = app.connector(&admin, "pg", "postgres").await;
    let uri = format!("/api/v1/connectors/{pg}");
    for body in [
        json!({ "password": "second-secret" }),
        json!({ "host": "db2.internal" }),
    ] {
        app.call("PATCH", &uri, &admin.cookie, body)
            .await
            .expect(StatusCode::OK);
    }
    let ciphertexts: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT password_ciphertext FROM connectors")
            .fetch_all(&app.pool)
            .await
            .unwrap();
    app.call("DELETE", &uri, &admin.cookie, Value::Null)
        .await
        .expect(StatusCode::NO_CONTENT);

    let updates = app.events_named(&pg, "connector.update").await;
    assert_eq!(updates.len(), 2);
    assert_eq!(updates[0].details["passwordChanged"], true);
    assert!(updates[0].changes().is_empty());
    assert_eq!(updates[1].details["passwordChanged"], false);
    assert_eq!(
        updates[1].changes()["host"],
        (json!("db.internal"), json!("db2.internal"))
    );

    let mut secrets = vec!["first-secret".to_string(), "second-secret".to_string()];
    secrets.extend(ciphertexts.iter().map(hex::encode));
    let all: Vec<Option<String>> = sqlx::query_scalar("SELECT details_json FROM audit_events")
        .fetch_all(&app.pool)
        .await
        .unwrap();
    for details in all.into_iter().flatten() {
        for secret in &secrets {
            assert!(!details.contains(secret.as_str()), "{details}");
        }
    }

    // FR-8: the row stays for the history, without its password.
    let row = sqlx::query("SELECT * FROM connectors WHERE id = ?")
        .bind(&pg)
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(row.get::<Option<Vec<u8>>, _>("password_ciphertext"), None);
    assert_eq!(row.get::<Option<Vec<u8>>, _>("password_nonce"), None);
    assert_eq!(row.get::<Option<String>, _>("key_id"), None);
    assert_eq!(row.get::<String, _>("deleted_name"), "pg");
    assert_eq!(row.get::<String, _>("host"), "db2.internal");
}

#[tokio::test]
async fn ac_06_runs_survive_deletion() {
    let app = TestApp::new().await;
    let admin = app.admin().await;
    let cookie = &admin.cookie;
    let pg = app.connector(&admin, "pg", "postgres").await;
    let ch = app.connector(&admin, "ch", "clickhouse").await;
    let pipeline = app.pipeline(&admin, "orders", &pg, &ch).await;
    let project = app.dbt_project(&admin, "shop", &ch).await;
    for _ in 0..3 {
        app.finished_run(&admin, &pipeline).await;
    }
    let dbt_run = id_of(&app.import_artifacts(&admin, &project).await);

    // A live process still blocks its connector, and an active run its process.
    app.call(
        "DELETE",
        &format!("/api/v1/connectors/{ch}"),
        cookie,
        Value::Null,
    )
    .await
    .expect(StatusCode::CONFLICT);
    let pipeline_uri = format!("/api/v1/sync-pipelines/{pipeline}");
    let active = app
        .call("POST", &format!("{pipeline_uri}/run"), cookie, Value::Null)
        .await
        .expect(StatusCode::ACCEPTED);
    app.call("DELETE", &pipeline_uri, cookie, Value::Null)
        .await
        .expect(StatusCode::CONFLICT);
    sqlx::query("DELETE FROM sync_runs WHERE id = ?")
        .bind(active["id"].as_str().unwrap())
        .execute(&app.pool)
        .await
        .unwrap();

    app.call("DELETE", &pipeline_uri, cookie, Value::Null)
        .await
        .expect(StatusCode::NO_CONTENT);
    app.call(
        "DELETE",
        &format!("/api/v1/dbt-projects/{project}"),
        cookie,
        Value::Null,
    )
    .await
    .expect(StatusCode::NO_CONTENT);
    let reused = app.pipeline(&admin, "orders", &pg, &ch).await;
    app.call(
        "DELETE",
        &format!("/api/v1/sync-pipelines/{reused}"),
        cookie,
        Value::Null,
    )
    .await
    .expect(StatusCode::NO_CONTENT);
    for connector in [&pg, &ch] {
        app.call(
            "DELETE",
            &format!("/api/v1/connectors/{connector}"),
            cookie,
            Value::Null,
        )
        .await
        .expect(StatusCode::NO_CONTENT);
    }

    assert_eq!(app.count("SELECT COUNT(*) FROM sync_runs").await, 3);
    assert_eq!(app.count("SELECT COUNT(*) FROM dbt_runs").await, 1);
    assert_eq!(
        app.count("SELECT COUNT(*) FROM dbt_run_node_results").await,
        1
    );
    assert_eq!(app.count("SELECT COUNT(*) FROM dbt_nodes").await, 0);
    assert_eq!(
        app.events_named(&pipeline, "sync_pipeline.delete")
            .await
            .len(),
        1
    );

    for uri in [
        "/api/v1/sync-pipelines",
        "/api/v1/dbt-projects",
        "/api/v1/connectors",
    ] {
        let listed = app
            .call("GET", uri, cookie, Value::Null)
            .await
            .expect(StatusCode::OK);
        let items = listed.get("projects").unwrap_or(&listed);
        assert_eq!(items, &json!([]), "{uri}");
    }

    let pipeline_again = pipeline_body("again", &pg, &ch);
    for (method, uri, body) in [
        ("GET", pipeline_uri.clone(), Value::Null),
        ("PATCH", pipeline_uri.clone(), json!({ "batchSize": 5 })),
        ("DELETE", pipeline_uri.clone(), Value::Null),
        ("POST", format!("{pipeline_uri}/run"), Value::Null),
        ("GET", format!("{pipeline_uri}/runs"), Value::Null),
        (
            "GET",
            format!("/api/v1/dbt-projects/{project}"),
            Value::Null,
        ),
        (
            "PATCH",
            format!("/api/v1/dbt-projects/{project}"),
            json!({ "threads": 2 }),
        ),
        (
            "DELETE",
            format!("/api/v1/dbt-projects/{project}"),
            Value::Null,
        ),
        (
            "GET",
            format!("/api/v1/dbt-projects/{project}/nodes"),
            Value::Null,
        ),
        (
            "GET",
            format!("/api/v1/dbt-projects/{project}/runs"),
            Value::Null,
        ),
        (
            "POST",
            format!("/api/v1/dbt-projects/{project}/runs"),
            json!({ "command": "run" }),
        ),
        ("GET", format!("/api/v1/dbt-runs/{dbt_run}"), Value::Null),
        (
            "POST",
            format!("/api/v1/dbt-runs/{dbt_run}/cancel"),
            Value::Null,
        ),
        (
            "PATCH",
            format!("/api/v1/connectors/{pg}"),
            json!({ "host": "x" }),
        ),
        ("DELETE", format!("/api/v1/connectors/{pg}"), Value::Null),
        ("POST", format!("/api/v1/connectors/{pg}/test"), Value::Null),
    ] {
        let resp = app.call(method, &uri, cookie, body).await;
        assert_eq!(
            resp.status,
            StatusCode::NOT_FOUND,
            "{method} {uri}: {}",
            resp.text()
        );
    }
    let blocked = app
        .call("POST", "/api/v1/sync-pipelines", cookie, pipeline_again)
        .await;
    assert!(blocked.status.is_client_error(), "{}", blocked.text());
    assert!(app.dir.path().exists());
}
