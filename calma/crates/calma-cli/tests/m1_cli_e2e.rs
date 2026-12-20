//! Black-box end-to-end tests of the Calma binary (`AC-1`, `AC-2`, `AC-3`,
//! Review Focus #5).
//!
//! The tests spawn the **real** compiled binary (`env!("CARGO_BIN_EXE_calma")`)
//! against a fresh temporary data directory, so they exercise the whole
//! startup path: configuration, SQLite WAL migrations, the embedded SPA, the
//! HTTP API, the online backup and the graceful shutdown.

use std::io::{BufRead, BufReader, Read};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::header::{CONTENT_TYPE, SET_COOKIE};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use tempfile::TempDir;

/// The compiled binary under test.
const BIN: &str = env!("CARGO_BIN_EXE_calma");

/// A 32-byte master key in hex. It is a test fixture, not a secret.
const MASTER_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// How long a server may take to become ready.
const READY_TIMEOUT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// AC-1: single-binary startup, embedded SPA, backup and graceful SIGTERM
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn ac_01_single_binary_startup_spa_backup_and_graceful_sigterm() {
    let temp = TempDir::new().expect("create the temporary data directory");
    let port = free_port();

    let mut server = Server::spawn(
        &["serve", "--role", "all", "--port", &port.to_string()],
        &base_env(temp.path()),
    );

    let client = http_client();

    // -- the health probe --------------------------------------------------
    let health = wait_for_health(&client, port)
        .await
        .expect("the server must become ready");
    assert_eq!(health.status(), 200);
    let health_body: serde_json::Value = health.json().await.expect("the health body is JSON");
    assert_eq!(health_body["status"], "ok");
    assert_eq!(health_body["db"], "ok");

    // -- the embedded SPA shell --------------------------------------------
    let root = client
        .get(format!("http://127.0.0.1:{port}/"))
        .send()
        .await
        .expect("GET /");
    assert_eq!(root.status(), 200);
    let root_type = content_type(&root);
    assert!(
        root_type.contains("text/html"),
        "GET / must serve HTML, got '{root_type}'"
    );
    let root_html = root.text().await.expect("the SPA shell");
    assert!(
        root_html.contains("<title>Calma</title>"),
        "GET / must serve the embedded SPA shell"
    );

    // -- a client-side route of the SPA ------------------------------------
    let spa_route = client
        .get(format!("http://127.0.0.1:{port}/dashboards/123"))
        .send()
        .await
        .expect("GET /dashboards/123");
    assert_eq!(spa_route.status(), 200);
    let spa_type = content_type(&spa_route);
    assert!(
        spa_type.contains("text/html"),
        "a SPA client route must serve HTML, got '{spa_type}'"
    );
    let spa_html = spa_route.text().await.expect("the SPA shell");
    assert!(spa_html.contains("<title>Calma</title>"));

    // -- an unknown API route is a JSON 404, never the SPA shell -----------
    let missing = client
        .get(format!("http://127.0.0.1:{port}/api/v1/nonexistent"))
        .send()
        .await
        .expect("GET /api/v1/nonexistent");
    assert_eq!(missing.status(), 404);
    let missing_type = content_type(&missing);
    assert!(
        missing_type.contains("application/json"),
        "an unknown API route must answer with JSON, got '{missing_type}'"
    );
    let missing_body = missing.text().await.expect("the error body");
    assert!(
        missing_body.contains("NOT_FOUND"),
        "an unknown API route must use the NOT_FOUND error code, got '{missing_body}'"
    );
    assert!(
        !missing_body.contains("<html"),
        "an unknown API route must never serve the SPA shell"
    );

    // -- the embedded asset that the SPA references ------------------------
    let asset_url = embedded_asset_url();
    let asset = client
        .get(format!("http://127.0.0.1:{port}{asset_url}"))
        .send()
        .await
        .expect("GET the embedded asset");
    assert_eq!(asset.status(), 200);
    let asset_type = content_type(&asset);
    assert!(
        asset_type.contains("javascript"),
        "the embedded asset '{asset_url}' must be served as JavaScript, got '{asset_type}'"
    );

    // -- a missing build artifact is a 404, not HTML ------------------------
    let missing_asset = client
        .get(format!("http://127.0.0.1:{port}/assets/does-not-exist.js"))
        .send()
        .await
        .expect("GET a missing asset");
    assert_eq!(missing_asset.status(), 404);
    let missing_asset_body = missing_asset.text().await.expect("the error body");
    assert!(
        !missing_asset_body.contains("<html"),
        "a missing asset must never be answered with the SPA shell"
    );

    // -- the one-time bootstrap token is printed once -----------------------
    let stdout = server.stdout();
    assert_eq!(
        stdout.matches("bootstrap token").count(),
        1,
        "the bootstrap token must be printed exactly once, got: {stdout}"
    );

    // -- the master key is never logged -------------------------------------
    let stderr = server.stderr();
    assert!(
        !stdout.contains(MASTER_KEY),
        "the master key must never be written to stdout"
    );
    assert!(
        !stderr.contains(MASTER_KEY),
        "the master key must never be written to stderr"
    );

    // -- the online backup while the server writes to the WAL --------------
    let backup_path = temp.path().join("calma-backup.db");
    let backup = run_cli(
        &[
            "backup",
            "--output",
            backup_path.to_str().expect("utf-8 path"),
        ],
        &base_env(temp.path()),
    );
    assert!(
        backup.status.success(),
        "the backup must succeed: {}{}",
        String::from_utf8_lossy(&backup.stdout),
        String::from_utf8_lossy(&backup.stderr)
    );
    assert!(backup_path.exists(), "the backup file must exist");
    assert_eq!(
        integrity_check(&backup_path).await,
        "ok",
        "the backup must pass PRAGMA integrity_check"
    );

    // -- the backup refuses to overwrite an existing file -------------------
    let second_backup = run_cli(
        &[
            "backup",
            "--output",
            backup_path.to_str().expect("utf-8 path"),
        ],
        &base_env(temp.path()),
    );
    assert!(
        !second_backup.status.success(),
        "the backup must refuse to overwrite an existing file"
    );
    let second_stderr = String::from_utf8_lossy(&second_backup.stderr);
    assert!(
        second_stderr.contains("already exists"),
        "the refusal must be explicit, got: {second_stderr}"
    );

    // -- the graceful shutdown ----------------------------------------------
    let started = Instant::now();
    let exit_code = server.sigterm_and_wait(Duration::from_secs(10));
    assert_eq!(exit_code, Some(0), "SIGTERM must exit with code 0");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the shutdown must finish within 10 seconds"
    );
}

// ---------------------------------------------------------------------------
// AC-2: a fail-closed production start exits non-zero without binding
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn ac_02_prod_fail_closed_exits_nonzero_without_binding() {
    let temp = TempDir::new().expect("create the temporary data directory");
    let port = free_port();

    // -- case 1: no master key ---------------------------------------------
    let mut env = base_env(temp.path());
    env.retain(|(key, _)| key != "CALMA_MASTER_KEY");
    env.push(("CALMA_ENV".to_string(), "production".to_string()));

    let started = Instant::now();
    let output = run_cli(
        &["serve", "--role", "all", "--port", &port.to_string()],
        &env,
    );
    assert!(
        !output.status.success(),
        "a production start without a master key must fail"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the fail-closed start must abort quickly"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("CALMA_MASTER_KEY"),
        "the error must name the missing variable, got: {stderr}"
    );
    assert_port_not_bound(port).await;

    // -- case 2: no host allowlist -----------------------------------------
    let mut env = base_env(temp.path());
    env.retain(|(key, _)| key != "CALMA_CONNECTOR_HOST_ALLOWLIST");
    env.push(("CALMA_ENV".to_string(), "production".to_string()));

    let started = Instant::now();
    let output = run_cli(
        &["serve", "--role", "all", "--port", &port.to_string()],
        &env,
    );
    assert!(
        !output.status.success(),
        "a production start without a host allowlist must fail"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the fail-closed start must abort quickly"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("CALMA_CONNECTOR_HOST_ALLOWLIST"),
        "the error must name the missing variable, got: {stderr}"
    );
    assert_port_not_bound(port).await;
}

// ---------------------------------------------------------------------------
// AC-3: the CLI bootstrap and the login flow
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn ac_03_cli_bootstrap_admin_and_login_flow() {
    let temp = TempDir::new().expect("create the temporary data directory");
    let env = base_env(temp.path());

    // -- the first bootstrap succeeds ---------------------------------------
    let first = run_cli(
        &[
            "bootstrap-admin",
            "--email",
            "ops@example.com",
            "--password",
            "StrongPass!2026",
        ],
        &env,
    );
    assert!(
        first.status.success(),
        "the first bootstrap-admin must succeed: {}{}",
        String::from_utf8_lossy(&first.stdout),
        String::from_utf8_lossy(&first.stderr)
    );

    // -- the password is stored as an argon2id hash -------------------------
    let (count, hash, email) = admin_row(&temp.path().join("calma.db")).await;
    assert_eq!(count, 1, "exactly one administrator must exist");
    assert!(
        hash.starts_with("$argon2id$"),
        "the password must be stored as an argon2id hash, got: {hash}"
    );
    assert!(
        !hash.contains("StrongPass!2026"),
        "the plaintext password must never be stored"
    );
    assert_eq!(email, "ops@example.com");

    // -- a second bootstrap fails and does not overwrite --------------------
    let second = run_cli(
        &[
            "bootstrap-admin",
            "--email",
            "ops@example.com",
            "--password",
            "StrongPass!2026",
        ],
        &env,
    );
    assert!(
        !second.status.success(),
        "a second bootstrap-admin must fail"
    );
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(
        stderr.contains("not empty"),
        "the failure must be explicit, got: {stderr}"
    );
    let (count, _, _) = admin_row(&temp.path().join("calma.db")).await;
    assert_eq!(count, 1, "the existing administrator must not be touched");

    // -- the login flow -----------------------------------------------------
    let port = free_port();
    let mut server = Server::spawn(
        &["serve", "--role", "all", "--port", &port.to_string()],
        &env,
    );
    let client = http_client();
    wait_for_health(&client, port)
        .await
        .expect("the server must become ready");

    let login = client
        .post(format!("http://127.0.0.1:{port}/api/v1/auth/login"))
        .json(&serde_json::json!({
            "email": "ops@example.com",
            "password": "StrongPass!2026",
        }))
        .send()
        .await
        .expect("POST /api/v1/auth/login");
    assert_eq!(login.status(), 200);

    let set_cookie = login
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect::<Vec<_>>()
        .join("; ");
    assert!(
        set_cookie.contains("HttpOnly"),
        "the session cookie must be HttpOnly, got: {set_cookie}"
    );
    assert!(
        set_cookie.contains("SameSite=Lax"),
        "the session cookie must be SameSite=Lax, got: {set_cookie}"
    );

    let cookie = set_cookie.split(';').next().unwrap_or_default().to_string();
    assert!(
        cookie.starts_with("calma_session="),
        "the session cookie must be named calma_session, got: {cookie}"
    );

    let me = client
        .get(format!("http://127.0.0.1:{port}/api/v1/auth/me"))
        .header("cookie", &cookie)
        .send()
        .await
        .expect("GET /api/v1/auth/me");
    assert_eq!(me.status(), 200);
    let me_body: serde_json::Value = me.json().await.expect("the profile is JSON");
    assert_eq!(me_body["role"], "admin");
    assert_eq!(me_body["email"], "ops@example.com");

    assert_eq!(
        server.sigterm_and_wait(Duration::from_secs(10)),
        Some(0),
        "SIGTERM must exit with code 0"
    );
}

// ---------------------------------------------------------------------------
// The worker role
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn worker_role_does_not_bind_http_and_shuts_down_on_sigterm() {
    let temp = TempDir::new().expect("create the temporary data directory");
    let port = free_port();

    let mut server = Server::spawn(
        &["serve", "--role", "worker", "--port", &port.to_string()],
        &base_env(temp.path()),
    );

    let db_path = temp.path().join("calma.db");
    wait_for_path(&db_path, Duration::from_secs(30)).await;
    assert!(db_path.exists(), "the worker must initialize the store");

    assert_port_not_bound(port).await;
    assert_eq!(
        journal_mode(&db_path).await.to_lowercase(),
        "wal",
        "the worker must initialize the store in WAL mode"
    );

    assert_eq!(
        server.sigterm_and_wait(Duration::from_secs(10)),
        Some(0),
        "SIGTERM must exit with code 0"
    );
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// A running child process with its captured output.
struct Server {
    child: Child,
    stdout: Arc<Mutex<String>>,
    stderr: Arc<Mutex<String>>,
}

impl Server {
    /// Spawn the binary with the given arguments and environment.
    fn spawn(args: &[&str], env: &[(String, String)]) -> Self {
        let mut command = Command::new(BIN);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        for (key, _) in std::env::vars() {
            if key.starts_with("CALMA_") {
                command.env_remove(key);
            }
        }
        for (key, value) in env {
            command.env(key, value);
        }

        let mut child = command.spawn().expect("spawn the calma binary");
        let stdout = spawn_reader(child.stdout.take().expect("the stdout pipe"));
        let stderr = spawn_reader(child.stderr.take().expect("the stderr pipe"));

        Self {
            child,
            stdout,
            stderr,
        }
    }

    /// Everything the process wrote to stdout so far.
    fn stdout(&self) -> String {
        self.stdout
            .lock()
            .map(|value| value.clone())
            .unwrap_or_default()
    }

    /// Everything the process wrote to stderr so far.
    fn stderr(&self) -> String {
        self.stderr
            .lock()
            .map(|value| value.clone())
            .unwrap_or_default()
    }

    /// Send `SIGTERM` and wait for the process to exit.
    ///
    /// `kill -TERM <pid>` is used because the test must not depend on an
    /// additional crate for the `SIGTERM` syscall.
    fn sigterm_and_wait(&mut self, timeout: Duration) -> Option<i32> {
        let pid = self.child.id();
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        let deadline = Instant::now() + timeout;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return status.code(),
                Ok(None) => {}
                Err(_) => return None,
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                return None;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // Never leave a child process behind.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Run the binary to completion and capture its output.
fn run_cli(args: &[&str], env: &[(String, String)]) -> Output {
    let mut command = Command::new(BIN);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    for (key, _) in std::env::vars() {
        if key.starts_with("CALMA_") {
            command.env_remove(key);
        }
    }
    for (key, value) in env {
        command.env(key, value);
    }

    command.output().expect("run the calma binary")
}

/// The environment of a Calma process under test.
fn base_env(data_dir: &Path) -> Vec<(String, String)> {
    vec![
        ("CALMA_DATA_DIR".to_string(), data_dir.display().to_string()),
        ("CALMA_ENV".to_string(), "development".to_string()),
        ("CALMA_MASTER_KEY".to_string(), MASTER_KEY.to_string()),
        (
            "CALMA_CONNECTOR_HOST_ALLOWLIST".to_string(),
            "127.0.0.1,localhost".to_string(),
        ),
        // Keep the structured log out of the way of the assertions.
        ("CALMA_LOG".to_string(), "warn".to_string()),
    ]
}

/// Reserve an ephemeral port and release it again.
fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral port");
    let port = listener
        .local_addr()
        .expect("read the ephemeral port")
        .port();
    drop(listener);
    port
}

/// An HTTP client that does not keep connections alive.
fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(15))
        .build()
        .expect("build the HTTP client")
}

/// Poll the health endpoint until the server answers.
async fn wait_for_health(client: &reqwest::Client, port: u16) -> Result<reqwest::Response, String> {
    let deadline = Instant::now() + READY_TIMEOUT;
    let mut last_error = String::from("the server never answered");
    while Instant::now() < deadline {
        match client
            .get(format!("http://127.0.0.1:{port}/api/v1/health"))
            .send()
            .await
        {
            Ok(response) => return Ok(response),
            Err(err) => last_error = err.to_string(),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(format!(
        "the server did not become ready within {READY_TIMEOUT:?}: {last_error}"
    ))
}

/// Assert that nothing is listening on the given port.
async fn assert_port_not_bound(port: u16) {
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::TcpStream::connect(("127.0.0.1", port)),
    )
    .await;

    match result {
        Ok(Err(_)) => {}
        Ok(Ok(_)) => panic!("the HTTP port {port} must not be bound"),
        Err(_) => panic!("the connection attempt to the port {port} timed out"),
    }
}

/// The `Content-Type` of a response.
fn content_type(response: &reqwest::Response) -> String {
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

/// The asset URL that the built `index.html` references.
///
/// It proves that the embedded assets are served under the **absolute** paths
/// that the SPA uses.
fn embedded_asset_url() -> String {
    let index = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web/dist/index.html");
    let html = std::fs::read_to_string(&index)
        .unwrap_or_else(|err| panic!("read the built SPA index ({}): {err}", index.display()));

    let marker = "/assets/";
    let start = html
        .find(marker)
        .unwrap_or_else(|| panic!("the SPA index must reference an absolute asset URL: {html}"))
        + marker.len();
    let rest = &html[start..];
    let end = rest
        .find('"')
        .unwrap_or_else(|| panic!("the asset URL must be quoted: {html}"));

    format!("/assets/{}", &rest[..end])
}

/// Run `PRAGMA integrity_check` on a SQLite file.
async fn integrity_check(path: &Path) -> String {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("open the backup file");
    let result: String = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_one(&pool)
        .await
        .expect("run the integrity check");
    pool.close().await;
    result
}

/// The journal mode of a SQLite file.
async fn journal_mode(path: &Path) -> String {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("open the database file");
    let result: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&pool)
        .await
        .expect("read the journal mode");
    pool.close().await;
    result
}

/// The number of users, the password hash and the email of the administrators.
async fn admin_row(db_path: &Path) -> (i64, String, String) {
    let options = SqliteConnectOptions::new()
        .filename(db_path)
        .create_if_missing(false);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("open the database file");

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(&pool)
        .await
        .expect("count the users");
    let (hash, email): (String, String) =
        sqlx::query_as("SELECT password_hash, email FROM users ORDER BY created_at LIMIT 1")
            .fetch_one(&pool)
            .await
            .expect("read the administrator");
    pool.close().await;

    (count, hash, email)
}

/// Wait until a path exists.
async fn wait_for_path(path: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Drain a pipe into a shared buffer.
fn spawn_reader<R: Read + Send + 'static>(reader: R) -> Arc<Mutex<String>> {
    let buffer = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&buffer);

    std::thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if let Ok(mut sink) = sink.lock() {
                        sink.push_str(&line);
                    }
                }
            }
        }
    });

    buffer
}
