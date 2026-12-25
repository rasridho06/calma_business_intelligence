//! The real router on a real SQLite store, used by the API tests of several
//! specs.

// Not every test file uses every helper.
#![allow(dead_code)]

use std::collections::HashMap;
use std::io::Write;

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

pub const BOOTSTRAP_TOKEN: &str = "spec01b-bootstrap-token";
pub const ORIGIN: &str = "http://localhost:8080";
pub const PASSWORD: &str = "StrongPass!2026";

pub struct TestApp {
    pub dir: TempDir,
    pub pool: SqlitePool,
    pub router: Router,
}

pub struct TestResponse {
    pub status: StatusCode,
    pub body: Vec<u8>,
    pub cookie: Option<String>,
}

impl TestResponse {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }

    pub fn expect(self, status: StatusCode) -> Value {
        assert_eq!(self.status, status, "{}", self.text());
        self.json()
    }
}

/// A signed-in user.
pub struct Caller {
    pub id: String,
    pub cookie: String,
}

/// One `audit_events` row.
pub struct Event {
    pub actor_id: Option<String>,
    pub action: String,
    pub target_id: Option<String>,
    pub details: Value,
}

impl Event {
    /// The recorded changes as `field -> (before, after)`.
    pub fn changes(&self) -> HashMap<String, (Value, Value)> {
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
    pub async fn new() -> Self {
        Self::with_env(&[]).await
    }

    pub async fn with_env(extra: &[(&str, &str)]) -> Self {
        let dir = TempDir::new().unwrap();
        let store = SqliteStore::connect(&dir.path().join("calma.db"))
            .await
            .unwrap();
        let pool = store.pool().clone();
        let mut env = HashMap::from([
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
        env.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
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

    pub async fn send(&self, req: Request<Body>) -> TestResponse {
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

    pub async fn call(&self, method: &str, uri: &str, cookie: &str, body: Value) -> TestResponse {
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

    pub async fn upload(
        &self,
        uri: &str,
        cookie: &str,
        parts: &[(&str, &str, &[u8])],
    ) -> TestResponse {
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

    pub async fn sign_in(&self, email: &str) -> Caller {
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

    pub async fn admin(&self) -> Caller {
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

    pub async fn user(&self, admin: &Caller, name: &str, role: &str) -> Caller {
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

    pub async fn connector(&self, by: &Caller, name: &str, kind: &str) -> String {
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

    pub async fn pipeline(&self, by: &Caller, name: &str, source: &str, target: &str) -> String {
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

    pub async fn dbt_project(&self, by: &Caller, name: &str, target: &str) -> String {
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

    pub async fn import_artifacts(&self, by: &Caller, project: &str) -> Value {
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
    pub async fn finished_run(&self, by: &Caller, pipeline: &str) -> String {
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

    pub async fn events(&self, target_id: &str) -> Vec<Event> {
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

    pub async fn events_named(&self, target_id: &str, action: &str) -> Vec<Event> {
        let mut events = self.events(target_id).await;
        events.retain(|e| e.action == action);
        events
    }

    pub async fn count(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(&self.pool).await.unwrap()
    }
}

pub fn id_of(value: &Value) -> String {
    value["id"].as_str().expect("id").to_string()
}

pub fn pipeline_body(name: &str, source: &str, target: &str) -> Value {
    json!({
        "name": name, "sourceConnectorId": source, "sourceSchema": "public",
        "sourceTable": "orders", "targetConnectorId": target, "targetDatabase": "analytics",
        "targetTable": "orders_sync", "primaryKey": ["id"], "mode": "incremental",
        "cursorColumn": "id", "cursorType": "int64", "schemaPolicy": "auto_add_nullable",
    })
}
