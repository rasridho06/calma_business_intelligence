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
use std::path::PathBuf;

use axum::body::Body;
use axum::http::{header, HeaderValue, Request, StatusCode};
use axum::Router;
use calma_api::{build_api_router, hash_bootstrap_token, AppState};
use calma_auth::LoginRateLimiter;
use calma_core::{AppConfig, SecretCipher};
use calma_store::{AuditRepo, SqliteStore};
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
    let row: (Vec<u8>, Vec<u8>, Option<String>) = sqlx::query_as(
        "SELECT password_ciphertext, password_nonce, key_id FROM connectors WHERE name = 'pg-main'",
    )
    .fetch_one(app.state.store().pool())
    .await
    .expect("the connector row must exist");
    assert_eq!(row.1.len(), 12, "the nonce must be 12 bytes long");
    assert!(
        row.2.as_deref().map(|key| !key.is_empty()).unwrap_or(false),
        "the key id must not be empty"
    );
    assert_ne!(
        row.0,
        b"s3cr3t-pg-pass".to_vec(),
        "the stored value must be ciphertext"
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
    sqlx::query("INSERT INTO dashboards (id, name, published_commit_id, updated_at) VALUES ('d1', 'Published', 'c1', '2026-12-20T00:00:00Z')")
        .execute(app.state.store().pool())
        .await
        .expect("the dashboard must be inserted");
    sqlx::query("INSERT INTO dashboards (id, name, published_commit_id, updated_at) VALUES ('d2', 'Draft', NULL, '2026-12-20T00:00:00Z')")
        .execute(app.state.store().pool())
        .await
        .expect("the dashboard must be inserted");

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
