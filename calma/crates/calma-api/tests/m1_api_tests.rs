//! Calma Spec 01 — Milestone M1 API tests.
//!
//! Covers `AC-2` (encrypted connector secret), `AC-3` (first-run bootstrap
//! without hardcoded credentials), `AC-4` (RBAC for the viewer role),
//! `EC-9` (CSRF origin guard), `EC-12` (login rate limiting) and Review
//! Focus #2 (email normalization), #4 (disabled user revokes sessions) and
//! #5 (unknown API routes answer with a JSON 404).
//!
//! The tests drive the real router against a real SQLite store in a
//! temporary directory — there are no mocks (`NFR-9`).

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{header, HeaderValue, Request, StatusCode};
use axum::Router;
use calma_api::routes::connectors::every_address_allowed;
use calma_api::{build_api_router, hash_bootstrap_token, AppState};
use calma_auth::{hash_session_token, LoginRateLimiter};
use calma_core::{AppConfig, EncryptedSecret, ErrorCode, HostAllowlist, SecretCipher};
use calma_store::{
    AssetBlobRecord, AssetKind, AuditRepo, ChangeAction, NewWorkspaceCommit, PreparedAssetChange,
    SqliteStore, UserRepo, WorkspaceRepo,
};
use tempfile::TempDir;
use tower::ServiceExt;

/// The one-time bootstrap token of the test server (a test fixture, never a
/// product default).
const BOOTSTRAP_TOKEN: &str = "m1-test-bootstrap-token";

/// A fixed 32-byte master key (64 hex characters) for the test server.
const MASTER_KEY_HEX: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

/// The origin the server is reachable under (`CALMA_PORT=8080`).
const ORIGIN: &str = "http://localhost:8080";

/// A test server: a real SQLite store in a temporary directory plus the
/// production router.
struct TestApp {
    _dir: TempDir,
    db_path: PathBuf,
    state: AppState,
    router: Router,
}

/// The result of one request.
struct TestResponse {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

impl TestResponse {
    /// The parsed JSON body.
    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|err| {
            panic!(
                "the response body must be JSON ({err}): {}",
                String::from_utf8_lossy(&self.body)
            )
        })
    }

    /// The response body as text.
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }
}

impl TestApp {
    /// Start a fresh server with an empty database.
    async fn new() -> Self {
        Self::with_env(&[]).await
    }

    /// Start a fresh server with additional environment variables.
    async fn with_env(extra: &[(&str, &str)]) -> Self {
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
        for (key, value) in extra {
            env.insert((*key).to_string(), (*value).to_string());
        }

        let config = AppConfig::from_env_map(&env).expect("the test config must be valid");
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
            db_path,
            state,
            router,
        }
    }

    /// Send a request through the router.
    async fn send(&self, request: Request<Body>) -> TestResponse {
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("the router must answer");
        let status = response.status();
        let headers = response.headers().clone();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("the body must be readable")
            .to_vec();

        TestResponse {
            status,
            headers,
            body,
        }
    }

    /// Create the first administrator through the bootstrap endpoint.
    async fn bootstrap_admin(&self, email: &str, password: &str) -> TestResponse {
        self.send(json_request(
            "POST",
            "/api/v1/auth/bootstrap",
            serde_json::json!({
                "email": email,
                "name": "Ops Person",
                "password": password,
                "bootstrapToken": BOOTSTRAP_TOKEN,
            }),
        ))
        .await
    }

    /// Log in and return the `name=value` part of the session cookie.
    async fn login(&self, email: &str, password: &str) -> String {
        let response = self
            .send(json_request(
                "POST",
                "/api/v1/auth/login",
                serde_json::json!({ "email": email, "password": password }),
            ))
            .await;
        assert_eq!(
            response.status,
            StatusCode::OK,
            "the login must succeed: {}",
            response.text()
        );

        let set_cookie = response
            .headers
            .get(header::SET_COOKIE)
            .expect("the login must set a cookie")
            .to_str()
            .expect("the cookie must be valid ASCII")
            .to_string();

        set_cookie
            .split(';')
            .next()
            .expect("the cookie must have a value")
            .trim()
            .to_string()
    }

    /// Create a user through `POST /api/v1/users` with the admin cookie.
    async fn create_user(&self, cookie: &str, email: &str, role: &str) -> TestResponse {
        self.send(with_origin(
            with_cookie(
                json_request(
                    "POST",
                    "/api/v1/users",
                    serde_json::json!({
                        "email": email,
                        "name": "Test Person",
                        "password": "AnotherPass!2026",
                        "role": role,
                    }),
                ),
                cookie,
            ),
            ORIGIN,
        ))
        .await
    }

    /// Update a user through `PATCH /api/v1/users/{id}` with the admin cookie.
    async fn patch_user(&self, cookie: &str, id: &str, body: serde_json::Value) -> TestResponse {
        self.send(with_origin(
            with_cookie(
                json_request("PATCH", &format!("/api/v1/users/{id}"), body),
                cookie,
            ),
            ORIGIN,
        ))
        .await
    }

    /// The id of the user with the given email.
    async fn user_id(&self, email: &str) -> String {
        self.state
            .store()
            .get_user_by_email(email)
            .await
            .expect("the user must be readable")
            .expect("the user must exist")
            .id
    }

    /// The number of rows of the `sessions` table.
    async fn session_count(&self) -> i64 {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sessions")
            .fetch_one(self.state.store().pool())
            .await
            .expect("the sessions must be countable")
    }
}

/// A minimal `tracing` subscriber that records the `path` field of every
/// event, so that the access log can be asserted in a test.
#[derive(Clone, Default)]
struct LogCapture {
    paths: Arc<Mutex<Vec<String>>>,
}

impl LogCapture {
    /// The recorded paths.
    fn paths(&self) -> Vec<String> {
        self.paths
            .lock()
            .expect("the log capture must be readable")
            .clone()
    }
}

impl tracing::Subscriber for LogCapture {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        struct PathVisitor<'a>(&'a LogCapture);

        impl tracing::field::Visit for PathVisitor<'_> {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "path" {
                    if let Ok(mut guard) = self.0.paths.lock() {
                        guard.push(format!("{value:?}"));
                    }
                }
            }
        }

        event.record(&mut PathVisitor(self));
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

/// Build a JSON request.
fn json_request(method: &str, uri: &str, body: serde_json::Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("the request must be valid")
}

/// Build a request without a body.
fn empty_request(method: &str, uri: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .expect("the request must be valid")
}

/// Attach the session cookie.
fn with_cookie(request: Request<Body>, cookie: &str) -> Request<Body> {
    let mut request = request;
    request.headers_mut().insert(
        header::COOKIE,
        HeaderValue::from_str(cookie).expect("the cookie must be a valid header value"),
    );
    request
}

/// Attach an `Origin` header.
fn with_origin(request: Request<Body>, origin: &str) -> Request<Body> {
    let mut request = request;
    request.headers_mut().insert(
        header::ORIGIN,
        HeaderValue::from_str(origin).expect("the origin must be a valid header value"),
    );
    request
}

/// Whether a byte slice contains the needle.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[tokio::test]
async fn ac_02_connector_encrypts_password_and_omits_plaintext_in_api() {
    let app = TestApp::new().await;

    let response = app
        .bootstrap_admin("ops@example.com", "StrongPass!2026")
        .await;
    assert_eq!(
        response.status,
        StatusCode::CREATED,
        "the bootstrap must succeed: {}",
        response.text()
    );
    let cookie = app.login("ops@example.com", "StrongPass!2026").await;

    let create = json_request(
        "POST",
        "/api/v1/connectors",
        serde_json::json!({
            "name": "pg-main",
            "type": "postgres",
            "host": "db.internal",
            "port": 5432,
            "database": "appdb",
            "schema": "public",
            "username": "calma",
            "password": "s3cr3t-pg-pass",
            "tls": true,
        }),
    );
    let response = app
        .send(with_origin(with_cookie(create, &cookie), ORIGIN))
        .await;
    assert_eq!(
        response.status,
        StatusCode::CREATED,
        "the connector must be created: {}",
        response.text()
    );

    let body = response.json();
    assert_eq!(body["hasPassword"], serde_json::json!(true));
    assert!(
        body.get("password").is_none(),
        "the connector DTO must not contain a password field: {}",
        body
    );

    // The database must hold ciphertext, a 12-byte nonce and the key id.
    let row: (String, Vec<u8>, Vec<u8>, Option<String>) = sqlx::query_as(
        "SELECT id, password_ciphertext, password_nonce, key_id FROM connectors WHERE name = 'pg-main'",
    )
    .fetch_one(app.state.store().pool())
    .await
    .expect("the connector row must exist");
    assert_eq!(row.2.len(), 12, "the nonce must be 12 bytes long");
    assert!(
        row.3.as_deref().map(|key| !key.is_empty()).unwrap_or(false),
        "the key id must not be empty"
    );
    assert_ne!(
        row.1,
        b"s3cr3t-pg-pass".to_vec(),
        "the stored value must be ciphertext"
    );

    // The connector id is bound as AEAD associated data: the ciphertext
    // decrypts with its own connector id and with nothing else.
    let connector_id = row.0.clone();
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&row.2);
    let secret = EncryptedSecret {
        ciphertext: row.1.clone(),
        nonce,
        key_id: row.3.clone().expect("the key id must exist"),
    };
    let plaintext = app
        .state
        .cipher()
        .decrypt(&connector_id, &secret)
        .expect("the ciphertext must decrypt with its own connector id");
    assert_eq!(
        plaintext.expose(),
        "s3cr3t-pg-pass",
        "the decrypted secret must be the original password"
    );

    let foreign_id = "00000000-0000-0000-0000-000000000000";
    let error = app
        .state
        .cipher()
        .decrypt(foreign_id, &secret)
        .expect_err("a ciphertext must not decrypt with a different connector id");
    assert_eq!(
        error.code,
        ErrorCode::SecretDecryptionFailed,
        "a wrong associated data must be a decryption failure"
    );
    assert!(
        !error.message.contains("s3cr3t-pg-pass"),
        "the failure must not leak the plaintext: {error}"
    );

    // The plaintext must not appear anywhere in the database files.
    let plaintext = b"s3cr3t-pg-pass";
    let mut files = vec![app.db_path.clone()];
    files.push(PathBuf::from(format!("{}-wal", app.db_path.display())));
    files.push(PathBuf::from(format!("{}-shm", app.db_path.display())));
    for file in files {
        if file.exists() {
            let bytes = std::fs::read(&file).expect("the database file must be readable");
            assert!(
                !contains(&bytes, plaintext),
                "the plaintext password must not be stored in {}",
                file.display()
            );
        }
    }

    // The creation must be logged.
    let events = app
        .state
        .store()
        .list_audit_events(None)
        .await
        .expect("the audit events must be readable");
    assert!(
        events
            .iter()
            .any(|event| event.action == "connector.create"),
        "the connector creation must be logged: {events:?}"
    );

    // The listing must expose `hasPassword` and no password.
    let response = app
        .send(with_cookie(
            empty_request("GET", "/api/v1/connectors"),
            &cookie,
        ))
        .await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();
    let first = &body[0];
    assert_eq!(first["hasPassword"], serde_json::json!(true));
    assert!(
        first.get("password").is_none(),
        "the connector DTO must not contain a password field: {first}"
    );
}

#[tokio::test]
async fn ac_03_empty_users_rejects_legacy_admin_and_allows_bootstrap() {
    let app = TestApp::new().await;

    // An empty user table: no legacy admin exists (FR-5).
    let response = app.send(empty_request("GET", "/api/v1/connectors")).await;
    assert_eq!(response.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        response.json()["error"]["code"],
        serde_json::json!("UNAUTHORIZED")
    );

    let response = app
        .send(json_request(
            "POST",
            "/api/v1/auth/login",
            serde_json::json!({ "email": "admin@lentera.io", "password": "admin123" }),
        ))
        .await;
    assert_eq!(response.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        response.json()["error"]["code"],
        serde_json::json!("UNAUTHORIZED")
    );

    // The bootstrap needs the one-time token and creates the first admin.
    let response = app
        .bootstrap_admin("Ops@Example.COM ", "StrongPass!2026")
        .await;
    assert_eq!(
        response.status,
        StatusCode::CREATED,
        "the bootstrap must succeed: {}",
        response.text()
    );
    assert_eq!(response.json()["role"], serde_json::json!("admin"));
    assert_eq!(
        response.json()["email"],
        serde_json::json!("ops@example.com"),
        "the email must be normalized (Review Focus #2)"
    );

    // A second bootstrap must be refused.
    let response = app
        .bootstrap_admin("other@example.com", "StrongPass!2026")
        .await;
    assert_eq!(response.status, StatusCode::CONFLICT);

    // The login issues an HttpOnly session cookie.
    let response = app
        .send(json_request(
            "POST",
            "/api/v1/auth/login",
            serde_json::json!({ "email": "ops@example.com", "password": "StrongPass!2026" }),
        ))
        .await;
    assert_eq!(response.status, StatusCode::OK);
    let set_cookie = response
        .headers
        .get(header::SET_COOKIE)
        .expect("the login must set a cookie")
        .to_str()
        .expect("the cookie must be valid ASCII")
        .to_string();
    assert!(
        set_cookie.starts_with("calma_session="),
        "the cookie must carry the session token: {set_cookie}"
    );
    assert!(
        set_cookie.contains("HttpOnly"),
        "the cookie must be HttpOnly: {set_cookie}"
    );
    assert!(
        set_cookie.contains("SameSite=Lax"),
        "the cookie must be SameSite=Lax: {set_cookie}"
    );
    assert!(
        set_cookie.contains("Path=/"),
        "the cookie must be scoped to the root path: {set_cookie}"
    );
    assert!(
        !set_cookie.contains("StrongPass!2026"),
        "the cookie must not carry the password: {set_cookie}"
    );

    let cookie = set_cookie.split(';').next().unwrap().trim().to_string();
    let response = app
        .send(with_cookie(
            empty_request("GET", "/api/v1/auth/me"),
            &cookie,
        ))
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["role"], serde_json::json!("admin"));
    assert_eq!(
        response.json()["email"],
        serde_json::json!("ops@example.com")
    );
}

#[tokio::test]
async fn ac_04_viewer_rbac_enforcement() {
    let app = TestApp::new().await;
    app.bootstrap_admin("ops@example.com", "StrongPass!2026")
        .await;
    let admin_cookie = app.login("ops@example.com", "StrongPass!2026").await;

    // The admin creates a viewer.
    let response = app
        .send(with_origin(
            with_cookie(
                json_request(
                    "POST",
                    "/api/v1/users",
                    serde_json::json!({
                        "email": "viewer@example.com",
                        "name": "Viewer Person",
                        "password": "ViewerPass!2026",
                        "role": "viewer",
                    }),
                ),
                &admin_cookie,
            ),
            ORIGIN,
        ))
        .await;
    assert_eq!(
        response.status,
        StatusCode::CREATED,
        "the user must be created: {}",
        response.text()
    );
    assert_eq!(response.json()["role"], serde_json::json!("viewer"));

    let viewer_cookie = app.login("viewer@example.com", "ViewerPass!2026").await;

    // Only published dashboards are visible.
    let admin = app
        .state
        .store()
        .get_user_by_email("ops@example.com")
        .await
        .unwrap()
        .expect("admin user must exist");
    let dash_blob = |title: &str| {
        use sha2::{Digest, Sha256};
        let canonical_json =
            serde_json::json!({ "filters": [], "layout": [], "title": title }).to_string();
        AssetBlobRecord {
            hash: hex::encode(Sha256::digest(canonical_json.as_bytes())),
            asset_type: AssetKind::Dashboard,
            canonical_json,
        }
    };
    app.state
        .store()
        .append_workspace_commit(&NewWorkspaceCommit {
            id: "c1".to_string(),
            branch: "main".to_string(),
            expected_parent_commit_id: None,
            author_id: admin.id,
            message: "seed dashboards".to_string(),
            created_at: "2026-12-20T00:00:00.000Z".to_string(),
            changes: vec![
                PreparedAssetChange {
                    asset_type: AssetKind::Dashboard,
                    asset_id: "d1".to_string(),
                    action: ChangeAction::Create,
                    base_blob_hash: None,
                    after_blob: Some(dash_blob("Published")),
                    head_name: Some("Published".to_string()),
                    connector_id: None,
                },
                PreparedAssetChange {
                    asset_type: AssetKind::Dashboard,
                    asset_id: "d2".to_string(),
                    action: ChangeAction::Create,
                    base_blob_hash: None,
                    after_blob: Some(dash_blob("Draft")),
                    head_name: Some("Draft".to_string()),
                    connector_id: None,
                },
            ],
        })
        .await
        .expect("seed commit must succeed");
    app.state
        .store()
        .set_dashboard_published_commit("d1", Some("c1"), "2026-12-20T00:00:00.000Z")
        .await
        .expect("d1 must be published")
        .expect("d1 must exist");

    let response = app
        .send(with_cookie(
            empty_request("GET", "/api/v1/dashboards"),
            &viewer_cookie,
        ))
        .await;
    assert_eq!(response.status, StatusCode::OK);
    let dashboards = response.json();
    let dashboards = dashboards
        .as_array()
        .expect("the dashboard list must be an array");
    assert_eq!(
        dashboards.len(),
        1,
        "only published dashboards may be listed: {dashboards:?}"
    );
    assert_eq!(dashboards[0]["id"], serde_json::json!("d1"));

    // The write plane is forbidden for a viewer.
    for (method, path) in [
        ("POST", "/api/v1/query/execute"),
        ("POST", "/api/v1/connectors"),
        ("POST", "/api/v1/sync-pipelines"),
        ("GET", "/api/v1/commits"),
        ("POST", "/api/v1/commits"),
        ("GET", "/api/v1/users"),
    ] {
        let response = app
            .send(with_origin(
                with_cookie(
                    json_request(method, path, serde_json::json!({})),
                    &viewer_cookie,
                ),
                ORIGIN,
            ))
            .await;
        assert_eq!(
            response.status,
            StatusCode::FORBIDDEN,
            "{method} {path} must be forbidden for a viewer: {}",
            response.text()
        );
        assert_eq!(
            response.json()["error"]["code"],
            serde_json::json!("FORBIDDEN")
        );
    }
}

#[tokio::test]
async fn ec_09_csrf_rejects_missing_or_mismatched_origin() {
    let app = TestApp::new().await;
    app.bootstrap_admin("ops@example.com", "StrongPass!2026")
        .await;
    let cookie = app.login("ops@example.com", "StrongPass!2026").await;

    let body = serde_json::json!({
        "name": "pg-csrf",
        "type": "postgres",
        "host": "db.internal",
        "port": 5432,
        "password": "s3cr3t-pg-pass",
    });

    // Without an Origin (or Referer) header the request is rejected.
    let response = app
        .send(with_cookie(
            json_request("POST", "/api/v1/connectors", body.clone()),
            &cookie,
        ))
        .await;
    assert_eq!(response.status, StatusCode::FORBIDDEN);
    assert_eq!(
        response.json()["error"]["code"],
        serde_json::json!("FORBIDDEN")
    );

    // A foreign origin is rejected as well.
    let response = app
        .send(with_origin(
            with_cookie(
                json_request("POST", "/api/v1/connectors", body.clone()),
                &cookie,
            ),
            "https://evil.test",
        ))
        .await;
    assert_eq!(response.status, StatusCode::FORBIDDEN);
    assert_eq!(
        response.json()["error"]["code"],
        serde_json::json!("FORBIDDEN")
    );

    // The server's own origin is accepted.
    let response = app
        .send(with_origin(
            with_cookie(json_request("POST", "/api/v1/connectors", body), &cookie),
            ORIGIN,
        ))
        .await;
    assert_eq!(
        response.status,
        StatusCode::CREATED,
        "the request must succeed: {}",
        response.text()
    );
}

#[tokio::test]
async fn ec_12_login_brute_force_returns_429_with_retry_after() {
    let app = TestApp::new().await;
    app.bootstrap_admin("ops@example.com", "StrongPass!2026")
        .await;

    // Five failed logins are answered with 401.
    for attempt in 1..=5 {
        let response = app
            .send(json_request(
                "POST",
                "/api/v1/auth/login",
                serde_json::json!({ "email": "ops@example.com", "password": "wrong-password" }),
            ))
            .await;
        assert_eq!(
            response.status,
            StatusCode::UNAUTHORIZED,
            "attempt {attempt} must be unauthorized: {}",
            response.text()
        );
    }

    // The sixth attempt is blocked — even with the correct password and an
    // uppercase/whitespace variant of the email (Review Focus #2).
    let response = app
        .send(json_request(
            "POST",
            "/api/v1/auth/login",
            serde_json::json!({ "email": "OPS@Example.com ", "password": "StrongPass!2026" }),
        ))
        .await;
    assert_eq!(
        response.status,
        StatusCode::TOO_MANY_REQUESTS,
        "the sixth attempt must be rate limited: {}",
        response.text()
    );
    assert_eq!(
        response.json()["error"]["code"],
        serde_json::json!("RATE_LIMITED")
    );
    let retry_after = response
        .headers
        .get(header::RETRY_AFTER)
        .expect("the response must carry a Retry-After header")
        .to_str()
        .expect("the header must be valid ASCII")
        .to_string();
    assert!(
        retry_after.parse::<u64>().unwrap_or(0) > 0,
        "the Retry-After header must be a positive number of seconds: {retry_after}"
    );
}

#[tokio::test]
async fn disabled_user_sessions_revoked_immediately() {
    let app = TestApp::new().await;
    app.bootstrap_admin("ops@example.com", "StrongPass!2026")
        .await;
    let admin_cookie = app.login("ops@example.com", "StrongPass!2026").await;

    // The admin creates an editor.
    let response = app
        .send(with_origin(
            with_cookie(
                json_request(
                    "POST",
                    "/api/v1/users",
                    serde_json::json!({
                        "email": "editor@example.com",
                        "name": "Editor Person",
                        "password": "EditorPass!2026",
                        "role": "editor",
                    }),
                ),
                &admin_cookie,
            ),
            ORIGIN,
        ))
        .await;
    assert_eq!(
        response.status,
        StatusCode::CREATED,
        "the user must be created: {}",
        response.text()
    );
    let editor_id = response.json()["id"]
        .as_str()
        .expect("the user must have an id")
        .to_string();

    let editor_cookie = app.login("editor@example.com", "EditorPass!2026").await;
    let response = app
        .send(with_cookie(
            empty_request("GET", "/api/v1/auth/me"),
            &editor_cookie,
        ))
        .await;
    assert_eq!(response.status, StatusCode::OK);

    // The admin disables the editor.
    let response = app
        .send(with_origin(
            with_cookie(
                json_request(
                    "PATCH",
                    &format!("/api/v1/users/{editor_id}"),
                    serde_json::json!({ "disabled": true }),
                ),
                &admin_cookie,
            ),
            ORIGIN,
        ))
        .await;
    assert_eq!(
        response.status,
        StatusCode::OK,
        "the user must be updated: {}",
        response.text()
    );
    assert_eq!(response.json()["disabled"], serde_json::json!(true));

    // The session rows of the disabled user must be GONE — not merely
    // rejected by the authenticator.
    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE user_id = ?1")
        .bind(&editor_id)
        .fetch_one(app.state.store().pool())
        .await
        .expect("the sessions must be countable");
    assert_eq!(
        remaining, 0,
        "the sessions of a disabled user must be deleted from the store"
    );

    // The existing session cookie stops working immediately.
    let response = app
        .send(with_cookie(
            empty_request("GET", "/api/v1/auth/me"),
            &editor_cookie,
        ))
        .await;
    assert_eq!(
        response.status,
        StatusCode::UNAUTHORIZED,
        "the revoked session must be rejected: {}",
        response.text()
    );

    // And a fresh login is refused as well.
    let response = app
        .send(json_request(
            "POST",
            "/api/v1/auth/login",
            serde_json::json!({ "email": "editor@example.com", "password": "EditorPass!2026" }),
        ))
        .await;
    assert_eq!(
        response.status,
        StatusCode::UNAUTHORIZED,
        "a disabled user must not be able to log in: {}",
        response.text()
    );
}

#[tokio::test]
async fn unknown_api_route_returns_json_404() {
    let app = TestApp::new().await;

    let response = app
        .send(empty_request("GET", "/api/v1/does-not-exist"))
        .await;
    assert_eq!(response.status, StatusCode::NOT_FOUND);
    assert_eq!(
        response
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("application/json"),
        "the 404 must be JSON: {}",
        response.text()
    );
    assert_eq!(
        response.json()["error"]["code"],
        serde_json::json!("NOT_FOUND")
    );
    assert!(response.text().contains("NOT_FOUND"));
}

#[tokio::test]
async fn method_mismatch_answers_json_405_with_method_not_allowed() {
    let app = TestApp::new().await;

    // The route exists, but not with this method.
    for (method, path) in [
        ("GET", "/api/v1/auth/login"),
        ("DELETE", "/api/v1/auth/me"),
        ("POST", "/api/v1/health"),
    ] {
        let response = app.send(empty_request(method, path)).await;
        assert_eq!(
            response.status,
            StatusCode::METHOD_NOT_ALLOWED,
            "{method} {path} must answer 405: {}",
            response.text()
        );
        assert_eq!(
            response
                .headers
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("application/json"),
            "the 405 must be JSON: {}",
            response.text()
        );
        assert_eq!(
            response.json()["error"]["code"],
            serde_json::json!("METHOD_NOT_ALLOWED"),
            "the 405 must use the error envelope: {}",
            response.text()
        );
    }
}

#[tokio::test]
async fn not_implemented_stub_answers_501_with_not_implemented_code() {
    let app = TestApp::new().await;
    app.bootstrap_admin("ops@example.com", "StrongPass!2026")
        .await;
    let cookie = app.login("ops@example.com", "StrongPass!2026").await;

    for (method, path) in [("GET", "/api/v1/commits"), ("POST", "/api/v1/commits")] {
        let response = app
            .send(with_origin(
                with_cookie(json_request(method, path, serde_json::json!({})), &cookie),
                ORIGIN,
            ))
            .await;
        assert_eq!(
            response.status,
            StatusCode::NOT_IMPLEMENTED,
            "{method} {path} must answer 501: {}",
            response.text()
        );
        assert_eq!(
            response.json()["error"]["code"],
            serde_json::json!("NOT_IMPLEMENTED"),
            "{method} {path} must use the error envelope: {}",
            response.text()
        );
    }
}

#[tokio::test]
async fn unknown_api_path_is_logged_and_carries_a_request_id() {
    let app = TestApp::new().await;

    let capture = LogCapture::default();
    let guard = tracing::subscriber::set_default(capture.clone());

    let response = app
        .send(empty_request("GET", "/api/v1/does-not-exist"))
        .await;

    drop(guard);

    assert_eq!(response.status, StatusCode::NOT_FOUND);
    assert!(
        response.headers.get("x-request-id").is_some(),
        "the 404 must carry an x-request-id header (NFR-6)"
    );
    assert!(
        capture
            .paths()
            .contains(&"/api/v1/does-not-exist".to_string()),
        "the access log must contain the client-visible path: {:?}",
        capture.paths()
    );
}

#[tokio::test]
async fn api_paths_outside_v1_keep_the_json_error_envelope() {
    let app = TestApp::new().await;

    for path in ["/api/", "/api/v2/does-not-exist"] {
        let response = app.send(empty_request("GET", path)).await;
        assert_eq!(
            response.status,
            StatusCode::NOT_FOUND,
            "{path} must answer 404: {}",
            response.text()
        );
        assert_eq!(
            response
                .headers
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("application/json"),
            "{path} must be JSON: {}",
            response.text()
        );
        assert_eq!(
            response.json()["error"]["code"],
            serde_json::json!("NOT_FOUND"),
            "{path} must use the error envelope: {}",
            response.text()
        );
    }
}

#[tokio::test]
async fn encoded_api_paths_keep_the_json_error_envelope() {
    let app = TestApp::new().await;

    // The percent-encoded and doubled variants of an API path address the
    // API as well: they must not escape the JSON error envelope (Review
    // Focus #5).
    for path in [
        "/api%2Fv1%2Fnope",
        "/api%2fv1",
        "//api/v1/nope",
        "/api//v1//nope",
    ] {
        let response = app.send(empty_request("GET", path)).await;
        assert_eq!(
            response.status,
            StatusCode::NOT_FOUND,
            "{path} must answer 404: {}",
            response.text()
        );
        assert_eq!(
            response
                .headers
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("application/json"),
            "{path} must be JSON: {}",
            response.text()
        );
        assert_eq!(
            response.json()["error"]["code"],
            serde_json::json!("NOT_FOUND"),
            "{path} must use the error envelope: {}",
            response.text()
        );
    }
}

/// A failed login attempt, measured and with its answer.
struct FailedLogin {
    status: StatusCode,
    body: serde_json::Value,
    elapsed: Duration,
}

#[tokio::test]
async fn a_failed_login_does_not_reveal_whether_the_account_exists() {
    let app = TestApp::new().await;
    let created = app
        .bootstrap_admin("ops@example.com", "StrongPass!2026")
        .await;
    assert_eq!(created.status, StatusCode::CREATED);

    // A wrong password for an existing account.
    let known = failed_login(&app, "ops@example.com", "WrongPass!2026").await;
    // An unknown account.
    let unknown = failed_login(&app, "ghost@example.com", "WrongPass!2026").await;

    assert_eq!(known.status, StatusCode::UNAUTHORIZED);
    assert_eq!(unknown.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        known.body["error"]["code"],
        serde_json::json!("UNAUTHORIZED")
    );
    assert_eq!(
        unknown.body["error"]["code"],
        serde_json::json!("UNAUTHORIZED"),
        "an unknown account must answer exactly like a wrong password: {}",
        unknown.body
    );
    assert_eq!(
        known.body["error"]["message"], unknown.body["error"]["message"],
        "the messages must be identical, otherwise the accounts can be enumerated"
    );

    // The unknown account must burn the same time as the real verification:
    // an answer that is visibly faster reveals the non-existence of the
    // account (Review Focus #1). The tolerance is generous, because the
    // measurement is noisy — but it is far below the ~50x gap that the
    // missing guard produced.
    assert!(
        unknown.elapsed * 2 >= known.elapsed,
        "the answer for an unknown account must not be faster than the answer \
         for an existing one (unknown: {:?}, known: {:?})",
        unknown.elapsed,
        known.elapsed
    );
}

#[tokio::test]
async fn a_disabled_account_answers_like_an_unknown_account() {
    let app = TestApp::new().await;
    let created = app
        .bootstrap_admin("ops@example.com", "StrongPass!2026")
        .await;
    assert_eq!(created.status, StatusCode::CREATED);

    let cookie = app.login("ops@example.com", "StrongPass!2026").await;
    let user = app
        .create_user(&cookie, "editor@example.com", "editor")
        .await;
    assert_eq!(user.status, StatusCode::CREATED, "{}", user.text());
    let user_id = user.json()["id"].as_str().expect("the user id").to_string();

    let disabled = app
        .patch_user(&cookie, &user_id, serde_json::json!({ "disabled": true }))
        .await;
    assert_eq!(disabled.status, StatusCode::OK, "{}", disabled.text());

    let disabled_login = failed_login(&app, "editor@example.com", "AnotherPass!2026").await;
    let unknown_login = failed_login(&app, "ghost@example.com", "AnotherPass!2026").await;

    assert_eq!(disabled_login.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        disabled_login.body["error"]["code"],
        serde_json::json!("UNAUTHORIZED")
    );
    assert_eq!(
        disabled_login.body["error"]["message"], unknown_login.body["error"]["message"],
        "a disabled account must answer like an unknown account"
    );
    assert!(
        disabled_login.elapsed * 2 >= unknown_login.elapsed,
        "a disabled account must not answer faster than an unknown one \
         (disabled: {:?}, unknown: {:?})",
        disabled_login.elapsed,
        unknown_login.elapsed
    );
}

/// Send a login request with a wrong password and measure the answer.
async fn failed_login(app: &TestApp, email: &str, password: &str) -> FailedLogin {
    let started = Instant::now();
    let response = app
        .send(json_request(
            "POST",
            "/api/v1/auth/login",
            serde_json::json!({ "email": email, "password": password }),
        ))
        .await;
    let elapsed = started.elapsed();

    FailedLogin {
        status: response.status,
        body: response.json(),
        elapsed,
    }
}

#[tokio::test]
async fn connector_host_resolving_to_a_forbidden_address_is_rejected() {
    let app =
        TestApp::with_env(&[("CALMA_CONNECTOR_HOST_ALLOWLIST", "10.20.0.0/16,db.internal")]).await;
    app.bootstrap_admin("ops@example.com", "StrongPass!2026")
        .await;
    let cookie = app.login("ops@example.com", "StrongPass!2026").await;

    // `localhost` resolves to `127.0.0.1`, which the allowlist does not cover.
    let response = app
        .send(with_origin(
            with_cookie(
                json_request(
                    "POST",
                    "/api/v1/connectors",
                    serde_json::json!({
                        "name": "pg-local",
                        "type": "postgres",
                        "host": "localhost",
                        "port": 5432,
                    }),
                ),
                &cookie,
            ),
            ORIGIN,
        ))
        .await;
    assert_eq!(
        response.status,
        StatusCode::BAD_REQUEST,
        "a forbidden host must be rejected: {}",
        response.text()
    );
    assert_eq!(
        response.json()["error"]["code"],
        serde_json::json!("VALIDATION_ERROR")
    );

    // An explicitly allowed host name is still accepted.
    let response = app
        .send(with_origin(
            with_cookie(
                json_request(
                    "POST",
                    "/api/v1/connectors",
                    serde_json::json!({
                        "name": "pg-internal",
                        "type": "postgres",
                        "host": "db.internal",
                        "port": 5432,
                    }),
                ),
                &cookie,
            ),
            ORIGIN,
        ))
        .await;
    assert_eq!(
        response.status,
        StatusCode::CREATED,
        "an allowed host must be accepted: {}",
        response.text()
    );
}

#[test]
fn every_resolved_address_of_a_host_must_be_allowed() {
    let allowlist = HostAllowlist::parse("10.20.0.0/16").expect("the allowlist must be valid");

    let allowed: IpAddr = "10.20.30.40".parse().expect("the address must be valid");
    let forbidden: IpAddr = "127.0.0.1".parse().expect("the address must be valid");

    assert!(
        every_address_allowed(&allowlist, &[allowed]),
        "a single allowed address must be accepted"
    );
    assert!(
        !every_address_allowed(&allowlist, &[forbidden]),
        "a forbidden address must be rejected"
    );
    assert!(
        !every_address_allowed(&allowlist, &[allowed, forbidden]),
        "a host that resolves to an allowed and a forbidden address must be rejected"
    );
    assert!(
        !every_address_allowed(&allowlist, &[]),
        "a host without any resolved address must be rejected"
    );
}

#[tokio::test]
async fn admin_must_not_disable_or_demote_their_own_account() {
    let app = TestApp::new().await;
    app.bootstrap_admin("ops@example.com", "StrongPass!2026")
        .await;
    let cookie = app.login("ops@example.com", "StrongPass!2026").await;
    let admin_id = app.user_id("ops@example.com").await;

    // A second administrator exists, so the account of the caller may be
    // locked out without locking the control plane out.
    let response = app
        .create_user(&cookie, "second@example.com", "admin")
        .await;
    assert_eq!(
        response.status,
        StatusCode::CREATED,
        "the second admin must be created: {}",
        response.text()
    );

    let response = app
        .patch_user(&cookie, &admin_id, serde_json::json!({ "disabled": true }))
        .await;
    assert_eq!(
        response.status,
        StatusCode::CONFLICT,
        "the self-disable must be refused: {}",
        response.text()
    );
    assert_eq!(
        response.json()["error"]["code"],
        serde_json::json!("CONFLICT")
    );
    assert!(
        response.json()["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("own account"),
        "the self-protection must be reported: {}",
        response.text()
    );

    let response = app
        .patch_user(&cookie, &admin_id, serde_json::json!({ "role": "viewer" }))
        .await;
    assert_eq!(
        response.status,
        StatusCode::CONFLICT,
        "the self-demotion must be refused: {}",
        response.text()
    );
    assert!(
        response.json()["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("own account"),
        "the self-protection must be reported: {}",
        response.text()
    );

    // The account is untouched and still usable.
    let response = app
        .send(with_cookie(
            empty_request("GET", "/api/v1/auth/me"),
            &cookie,
        ))
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["role"], serde_json::json!("admin"));
}

#[tokio::test]
async fn the_last_enabled_admin_must_not_be_disabled_or_demoted() {
    let app = TestApp::new().await;
    app.bootstrap_admin("ops@example.com", "StrongPass!2026")
        .await;
    let cookie = app.login("ops@example.com", "StrongPass!2026").await;
    let admin_id = app.user_id("ops@example.com").await;

    // The only administrator must not be disabled.
    let response = app
        .patch_user(&cookie, &admin_id, serde_json::json!({ "disabled": true }))
        .await;
    assert_eq!(
        response.status,
        StatusCode::CONFLICT,
        "the last admin must not be disabled: {}",
        response.text()
    );
    assert_eq!(
        response.json()["error"]["code"],
        serde_json::json!("CONFLICT")
    );
    assert!(
        response.json()["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("last enabled administrator"),
        "the last-administrator guard must be reported: {}",
        response.text()
    );

    // The only administrator must not be demoted either.
    let response = app
        .patch_user(&cookie, &admin_id, serde_json::json!({ "role": "viewer" }))
        .await;
    assert_eq!(
        response.status,
        StatusCode::CONFLICT,
        "the last admin must not be demoted: {}",
        response.text()
    );

    // The account is untouched and still usable.
    let response = app
        .send(with_cookie(
            empty_request("GET", "/api/v1/auth/me"),
            &cookie,
        ))
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.json()["role"], serde_json::json!("admin"));

    // With a second (enabled) administrator left, the demotion is allowed.
    let response = app
        .create_user(&cookie, "second@example.com", "admin")
        .await;
    assert_eq!(
        response.status,
        StatusCode::CREATED,
        "the second admin must be created: {}",
        response.text()
    );
    let second_id = app.user_id("second@example.com").await;
    let response = app
        .patch_user(&cookie, &second_id, serde_json::json!({ "role": "viewer" }))
        .await;
    assert_eq!(
        response.status,
        StatusCode::OK,
        "an admin may be demoted while another admin is left: {}",
        response.text()
    );
}

#[tokio::test]
async fn bootstrap_with_a_wrong_token_is_rejected_and_creates_no_user() {
    let app = TestApp::new().await;

    let response = app
        .send(json_request(
            "POST",
            "/api/v1/auth/bootstrap",
            serde_json::json!({
                "email": "ops@example.com",
                "name": "Ops Person",
                "password": "StrongPass!2026",
                "bootstrapToken": "not-the-bootstrap-token",
            }),
        ))
        .await;
    assert_eq!(
        response.status,
        StatusCode::UNAUTHORIZED,
        "a wrong bootstrap token must be refused: {}",
        response.text()
    );
    assert_eq!(
        response.json()["error"]["code"],
        serde_json::json!("UNAUTHORIZED")
    );

    let users = app
        .state
        .store()
        .list_users(None, 0)
        .await
        .expect("the users must be readable");
    assert!(
        users.is_empty(),
        "no user may be created with a wrong token: {users:?}"
    );
}

#[tokio::test]
async fn an_expired_session_is_rejected_and_removed() {
    let app = TestApp::new().await;
    app.bootstrap_admin("ops@example.com", "StrongPass!2026")
        .await;
    let admin_id = app.user_id("ops@example.com").await;

    // A session that expired in the past is written directly into the store.
    let raw_token = "an-expired-session-token";
    let session_id = hash_session_token(raw_token);
    sqlx::query(
        "INSERT INTO sessions (id, user_id, expires_at, created_at) VALUES (?1, ?2, ?3, ?4)",
    )
    .bind(&session_id)
    .bind(&admin_id)
    .bind("2020-01-01T00:00:00.000Z")
    .bind("2020-01-01T00:00:00.000Z")
    .execute(app.state.store().pool())
    .await
    .expect("the expired session must be inserted");

    let cookie = format!("calma_session={raw_token}");
    let response = app
        .send(with_cookie(
            empty_request("GET", "/api/v1/auth/me"),
            &cookie,
        ))
        .await;
    assert_eq!(
        response.status,
        StatusCode::UNAUTHORIZED,
        "an expired session must be rejected: {}",
        response.text()
    );

    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE id = ?1")
        .bind(&session_id)
        .fetch_one(app.state.store().pool())
        .await
        .expect("the sessions must be countable");
    assert_eq!(remaining, 0, "the expired session must be deleted");
}

#[tokio::test]
async fn logout_revokes_the_session() {
    let app = TestApp::new().await;
    app.bootstrap_admin("ops@example.com", "StrongPass!2026")
        .await;
    let cookie = app.login("ops@example.com", "StrongPass!2026").await;
    assert_eq!(
        app.session_count().await,
        1,
        "the login must issue a session"
    );

    let response = app
        .send(with_origin(
            with_cookie(empty_request("POST", "/api/v1/auth/logout"), &cookie),
            ORIGIN,
        ))
        .await;
    assert_eq!(
        response.status,
        StatusCode::NO_CONTENT,
        "the logout must succeed: {}",
        response.text()
    );

    // The very same cookie must not work anymore.
    let response = app
        .send(with_cookie(
            empty_request("GET", "/api/v1/auth/me"),
            &cookie,
        ))
        .await;
    assert_eq!(
        response.status,
        StatusCode::UNAUTHORIZED,
        "the revoked session must be rejected: {}",
        response.text()
    );
    assert_eq!(
        app.session_count().await,
        0,
        "the session row must be gone after the logout"
    );
}

#[tokio::test]
async fn creating_a_user_with_a_duplicate_email_in_another_case_conflicts() {
    let app = TestApp::new().await;
    app.bootstrap_admin("ops@example.com", "StrongPass!2026")
        .await;
    let cookie = app.login("ops@example.com", "StrongPass!2026").await;

    let response = app.create_user(&cookie, "Ops@Example.COM ", "viewer").await;
    assert_eq!(
        response.status,
        StatusCode::CONFLICT,
        "a case or whitespace variant must conflict: {}",
        response.text()
    );
    assert_eq!(
        response.json()["error"]["code"],
        serde_json::json!("CONFLICT")
    );

    let users = app
        .state
        .store()
        .list_users(None, 0)
        .await
        .expect("the users must be readable");
    assert_eq!(users.len(), 1, "only one user may exist: {users:?}");
}

#[tokio::test]
async fn a_login_with_an_empty_email_is_rate_limited() {
    let app = TestApp::new().await;

    // The invalid attempts must be counted, too.
    for attempt in 1..=5 {
        let response = app
            .send(json_request(
                "POST",
                "/api/v1/auth/login",
                serde_json::json!({ "email": "", "password": "whatever" }),
            ))
            .await;
        assert_eq!(
            response.status,
            StatusCode::BAD_REQUEST,
            "attempt {attempt} must be a validation error: {}",
            response.text()
        );
        assert_eq!(
            response.json()["error"]["code"],
            serde_json::json!("VALIDATION_ERROR")
        );
    }

    let response = app
        .send(json_request(
            "POST",
            "/api/v1/auth/login",
            serde_json::json!({ "email": "", "password": "whatever" }),
        ))
        .await;
    assert_eq!(
        response.status,
        StatusCode::TOO_MANY_REQUESTS,
        "the sixth attempt must be rate limited: {}",
        response.text()
    );
    assert_eq!(
        response.json()["error"]["code"],
        serde_json::json!("RATE_LIMITED")
    );
}

#[tokio::test]
async fn the_user_list_is_paged_and_capped() {
    let app = TestApp::new().await;
    app.bootstrap_admin("ops@example.com", "StrongPass!2026")
        .await;
    let cookie = app.login("ops@example.com", "StrongPass!2026").await;

    // Three editors besides the administrator.
    for index in 0..3 {
        let created = app
            .create_user(&cookie, &format!("editor{index}@example.com"), "editor")
            .await;
        assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    }

    // Without a limit the answer is capped at the default page size.
    let response = app
        .send(with_cookie(empty_request("GET", "/api/v1/users"), &cookie))
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let users = response.json();
    let users = users.as_array().expect("the answer must be an array");
    assert_eq!(users.len(), 4, "the administrator plus three editors");

    // `limit` caps the answer.
    let response = app
        .send(with_cookie(
            empty_request("GET", "/api/v1/users?limit=2"),
            &cookie,
        ))
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert_eq!(response.json().as_array().expect("an array").len(), 2);

    // `offset` skips the first rows.
    let response = app
        .send(with_cookie(
            empty_request("GET", "/api/v1/users?limit=2&offset=2"),
            &cookie,
        ))
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let page = response.json();
    let page = page.as_array().expect("an array");
    assert_eq!(page.len(), 2);
    assert_eq!(
        page[0]["email"], "editor1@example.com",
        "the page must start at the offset"
    );

    // A limit above the ceiling is clamped, not honoured.
    let response = app
        .send(with_cookie(
            empty_request("GET", "/api/v1/users?limit=100000"),
            &cookie,
        ))
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert_eq!(response.json().as_array().expect("an array").len(), 4);
}
