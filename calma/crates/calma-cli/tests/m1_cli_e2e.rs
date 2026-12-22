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

/// The default shutdown budget of the server (`CALMA_SHUTDOWN_TIMEOUT_SECS`).
const SHUTDOWN_TIMEOUT_SECS: u64 = 10;

/// How long the server is observed after the shutdown budget has elapsed.
const SURVIVAL_WINDOW: Duration = Duration::from_secs(12);

/// How long the port is probed while a failing start is still alive.
const PORT_PROBE_WINDOW: Duration = Duration::from_millis(1500);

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
    let csp = root
        .headers()
        .get(reqwest::header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        csp.contains("script-src 'self'") && csp.contains("object-src 'none'"),
        "GET / must carry the SPA Content-Security-Policy, got '{csp}'"
    );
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

    // -- the encoded and doubled variants of an API path are API as well --
    for path in [
        "/api%2Fv1%2Fnonexistent",
        "/api%2fv1",
        "//api/v1/nonexistent",
        "/api//v1//nonexistent",
    ] {
        let response = client
            .get(format!("http://127.0.0.1:{port}{path}"))
            .send()
            .await
            .expect("GET an encoded API path");
        assert_eq!(response.status(), 404, "{path} must answer 404");
        let response_type = content_type(&response);
        assert!(
            response_type.contains("application/json"),
            "{path} must answer with JSON, got '{response_type}'"
        );
        let response_body = response.text().await.expect("the error body");
        assert!(
            response_body.contains("NOT_FOUND"),
            "{path} must use the NOT_FOUND error code, got '{response_body}'"
        );
        assert!(
            !response_body.contains("<html"),
            "{path} must never be answered with the SPA shell"
        );
    }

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
    // The served asset must be the **embedded** copy (the debug build embeds
    // the assets as well), not a file that is read from disk at runtime.
    let asset_body = asset.bytes().await.expect("the embedded asset");
    assert_eq!(
        asset_body.as_ref(),
        embedded_asset_bytes(&asset_url).as_slice(),
        "the served asset must be the embedded copy of '{asset_url}'"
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
// NFR-11: the shutdown budget bounds the *drain*, never the uptime
// ---------------------------------------------------------------------------

/// The server must survive **longer** than the shutdown budget and must
/// still exit with `0` when the signal arrives afterwards.
///
/// Before the fix the whole lifetime of the server was wrapped in the
/// 10 s shutdown timeout, so the process died on its own — this test fails
/// against that code.
#[tokio::test(flavor = "multi_thread")]
async fn the_server_survives_the_shutdown_timeout_and_drains_on_sigterm() {
    let temp = TempDir::new().expect("create the temporary data directory");
    let port = free_port();

    let mut server = Server::spawn(
        &["serve", "--role", "all", "--port", &port.to_string()],
        &base_env(temp.path()),
    );
    let client = http_client();

    wait_for_health(&client, port)
        .await
        .expect("the server must become ready");

    // -- the server outlives the shutdown budget --------------------------
    tokio::time::sleep(SURVIVAL_WINDOW).await;

    assert!(
        server.is_running(),
        "the server must still be alive after {SURVIVAL_WINDOW:?} — the shutdown budget must \
         bound the drain, not the uptime"
    );

    let health = client
        .get(format!("http://127.0.0.1:{port}/api/v1/health"))
        .send()
        .await
        .expect("GET /api/v1/health after the shutdown budget");
    assert_eq!(
        health.status(),
        200,
        "the server must still serve after {SURVIVAL_WINDOW:?}"
    );

    // -- the drain budget applies only after the signal --------------------
    let started = Instant::now();
    let exit_code = server.sigterm_and_wait(Duration::from_secs(SHUTDOWN_TIMEOUT_SECS));
    assert_eq!(
        exit_code,
        Some(0),
        "a graceful shutdown must exit with code 0"
    );
    assert!(
        started.elapsed() < Duration::from_secs(SHUTDOWN_TIMEOUT_SECS),
        "the drain must finish within the shutdown budget"
    );
}

// ---------------------------------------------------------------------------
// NFR-6: the SPA responses carry the request id of their log line
// ---------------------------------------------------------------------------

/// The SPA fallback is not wrapped by the request-logging middleware of the
/// API router, so it must assign the request id itself, echo it to the
/// client and log exactly the same id — once per request.
#[tokio::test(flavor = "multi_thread")]
async fn the_spa_responses_carry_the_request_id_of_their_log_line() {
    let temp = TempDir::new().expect("create the temporary data directory");
    let port = free_port();

    let mut env = base_env(temp.path());
    // The access log is written on stderr at the `info` level.
    for entry in env.iter_mut() {
        if entry.0 == "CALMA_LOG" {
            entry.1 = "info".to_string();
        }
    }

    let mut server = Server::spawn(
        &["serve", "--role", "all", "--port", &port.to_string()],
        &env,
    );
    let client = http_client();

    wait_for_health(&client, port)
        .await
        .expect("the server must become ready");

    // -- the SPA shell ------------------------------------------------------
    let root = client
        .get(format!("http://127.0.0.1:{port}/"))
        .send()
        .await
        .expect("GET /");
    assert_eq!(root.status(), 200);
    let spa_request_id = root
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
        .expect("GET / must carry an x-request-id header");
    assert!(
        !spa_request_id.is_empty(),
        "the request id must not be empty"
    );

    // -- the API health ------------------------------------------------------
    let health = client
        .get(format!("http://127.0.0.1:{port}/api/v1/health"))
        .send()
        .await
        .expect("GET /api/v1/health");
    assert_eq!(health.status(), 200);
    let api_request_id = health
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
        .expect("GET /api/v1/health must carry an x-request-id header");

    // -- the log lines -------------------------------------------------------
    let logs = wait_for_log_lines(
        &server,
        &[spa_request_id.as_str(), api_request_id.as_str()],
        Duration::from_secs(10),
    )
    .await;
    let spa_lines: Vec<_> = logs
        .iter()
        .filter(|line| line.request_id == spa_request_id)
        .collect();
    assert_eq!(
        spa_lines.len(),
        1,
        "the SPA request must be logged exactly once, got: {logs:?}"
    );
    assert_eq!(spa_lines[0].path, "/");
    assert_eq!(spa_lines[0].method, "GET");
    assert_eq!(spa_lines[0].status, 200);

    let api_lines: Vec<_> = logs
        .iter()
        .filter(|line| line.request_id == api_request_id)
        .collect();
    assert_eq!(
        api_lines.len(),
        1,
        "the API request must be logged exactly once, got: {logs:?}"
    );
    assert_eq!(api_lines[0].path, "/api/v1/health");
    assert_eq!(api_lines[0].method, "GET");
    assert_eq!(api_lines[0].status, 200);

    assert_eq!(
        server.sigterm_and_wait(Duration::from_secs(SHUTDOWN_TIMEOUT_SECS)),
        Some(0),
        "SIGTERM must exit with code 0"
    );
}

// ---------------------------------------------------------------------------
// AC-2: a fail-closed production start exits non-zero without binding
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn ac_02_prod_fail_closed_exits_nonzero_without_binding() {
    let temp = TempDir::new().expect("create the temporary data directory");

    // -- case 1: no master key ---------------------------------------------
    let mut env = base_env(temp.path());
    env.retain(|(key, _)| key != "CALMA_MASTER_KEY");
    env.push(("CALMA_ENV".to_string(), "production".to_string()));

    assert_fails_without_binding(&env, "CALMA_MASTER_KEY").await;

    // -- case 2: no host allowlist -----------------------------------------
    let mut env = base_env(temp.path());
    env.retain(|(key, _)| key != "CALMA_CONNECTOR_HOST_ALLOWLIST");
    env.push(("CALMA_ENV".to_string(), "production".to_string()));

    assert_fails_without_binding(&env, "CALMA_CONNECTOR_HOST_ALLOWLIST").await;
}

/// A fail-closed start must exit non-zero **without ever binding** the HTTP
/// port.
///
/// The port is probed while the process is still alive: a probe that
/// succeeded would prove that the port was bound.
async fn assert_fails_without_binding(env: &[(String, String)], expected_error: &str) {
    // -- case A: the port is refused for the whole lifetime of the process -
    let port = free_port();
    let mut server = Server::spawn(
        &["serve", "--role", "all", "--port", &port.to_string()],
        env,
    );

    let deadline = Instant::now() + PORT_PROBE_WINDOW;
    let mut probed_while_alive = false;
    while Instant::now() < deadline {
        let alive = server.is_running();

        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            panic!("the HTTP port {port} must not be bound");
        }

        if alive {
            probed_while_alive = true;
        }

        std::thread::sleep(Duration::from_millis(1));
    }

    assert!(
        probed_while_alive,
        "the port must be probed while the process is alive — otherwise the assertion is vacuous"
    );

    // -- the process must exit non-zero with an explicit message -----------
    let started = Instant::now();
    let exit_code = server.wait_for_exit(Duration::from_secs(10));
    assert!(
        exit_code.is_some_and(|code| code != 0),
        "a fail-closed start must exit non-zero, got: {exit_code:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the fail-closed start must abort quickly"
    );

    let stderr = server.stderr();
    assert!(
        stderr.contains(expected_error),
        "the error must name '{expected_error}', got: {stderr}"
    );

    // -- case B: the port is not even *attempted* before the validation ----
    // The port is occupied by this test, so a premature bind would fail
    // with a bind error instead of the configuration error.
    let occupied = TcpListener::bind("127.0.0.1:0").expect("bind the occupied probe port");
    let occupied_port = occupied
        .local_addr()
        .expect("read the occupied probe port")
        .port();

    let output = run_cli(
        &[
            "serve",
            "--role",
            "all",
            "--port",
            &occupied_port.to_string(),
        ],
        env,
    );
    assert!(!output.status.success(), "a fail-closed start must fail");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(expected_error),
        "the error must name '{expected_error}', got: {stderr}"
    );
    assert!(
        !stderr.contains("failed to bind"),
        "the HTTP port must not be bound before the configuration is validated, got: {stderr}"
    );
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

    /// Whether the process is still running.
    fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Wait for the process to exit and return its exit code.
    ///
    /// `None` is returned when the process did not exit within the timeout
    /// (it is killed in that case).
    fn wait_for_exit(&mut self, timeout: Duration) -> Option<i32> {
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

/// One access-log line of the structured JSON log (`NFR-6`).
#[derive(Debug, Clone)]
struct LogLine {
    request_id: String,
    method: String,
    path: String,
    status: u16,
}

/// The value of a field of a structured log line.
///
/// The `tracing-subscriber` JSON formatter nests the fields of the event
/// under `fields`; the top level is used as a fallback.
fn log_field<'a>(value: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
    value
        .get("fields")
        .and_then(|fields| fields.get(name))
        .or_else(|| value.get(name))
}

/// Parse the access-log lines of the structured log on stderr.
fn parse_log_lines(stderr: &str) -> Vec<LogLine> {
    stderr
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|value| {
            log_field(value, "message").and_then(|value| value.as_str()) == Some("http_request")
        })
        .map(|value| LogLine {
            request_id: log_field(&value, "request_id")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_string(),
            method: log_field(&value, "method")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_string(),
            path: log_field(&value, "path")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_string(),
            status: log_field(&value, "status")
                .and_then(|value| value.as_u64())
                .unwrap_or_default() as u16,
        })
        .collect()
}

/// Wait until the access log contains a line with the given request id.
/// Wait until the access log contains a line for every given request id.
async fn wait_for_log_lines(
    server: &Server,
    request_ids: &[&str],
    timeout: Duration,
) -> Vec<LogLine> {
    let deadline = Instant::now() + timeout;
    loop {
        let lines = parse_log_lines(&server.stderr());
        let complete = request_ids
            .iter()
            .all(|id| lines.iter().any(|line| line.request_id == *id));
        if complete || Instant::now() >= deadline {
            return lines;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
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

/// The bytes of the built asset that the SPA references.
///
/// The debug build embeds the assets as well (`debug-embed`), so the served
/// asset and the built file must be identical.
fn embedded_asset_bytes(asset_url: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/dist")
        .join(asset_url.trim_start_matches('/'));

    std::fs::read(&path)
        .unwrap_or_else(|err| panic!("read the built asset ({}): {err}", path.display()))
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
