//! Isolated `dbt` subprocess execution, selector validation, ephemeral
//! `profiles.yml` rendering, `packages.yml` offline guard, and bounded log tail
//! (`Spec 02 FR-5`, `FR-6`, `FR-9`, `AC-4`, `AC-5`, `AC-7`, `EC-6`–`EC-10`).

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use calma_store::ConnectorRecord;
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::{watch, Mutex};

use crate::error::DbtError;

/// Hard trailing log buffer ceiling (`NFR-3`, `EC-8`: 256 KiB).
pub const MAX_LOG_TAIL_BYTES: usize = 262_144;

/// Maximum selector expression length (`FR-5`: 256 chars).
pub const MAX_SELECTOR_LEN: usize = 256;

/// Validates an optional `select` or `exclude` node selector against the strict
/// Spec 02 `FR-5` allowlist (`^[A-Za-z0-9_.*:+@,\- ]{1,256}$`, no leading `-`).
pub fn validate_dbt_selector(
    raw: Option<&str>,
    field_name: &str,
) -> Result<Option<String>, DbtError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_SELECTOR_LEN {
        return Err(DbtError::Validation(format!(
            "{field_name} exceeds maximum length of {MAX_SELECTOR_LEN} characters"
        )));
    }
    if trimmed.starts_with('-') {
        return Err(DbtError::Validation(format!(
            "{field_name} must not start with '-'"
        )));
    }
    let valid = trimmed.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '_' | '.' | '*' | ':' | '+' | '@' | ',' | '-' | ' ')
    });
    if !valid {
        return Err(DbtError::Validation(format!(
            "{field_name} contains disallowed characters"
        )));
    }
    Ok(Some(trimmed.to_string()))
}

#[derive(Debug, Deserialize)]
struct DbtProjectProfileYaml {
    name: Option<String>,
    profile: Option<String>,
}

/// Reads the `profile` key (falling back to `name`) from `dbt_project.yml`.
pub fn parse_dbt_profile_name(project_dir: &Path) -> Result<String, DbtError> {
    let yml_path = project_dir.join("dbt_project.yml");
    let raw = fs::read_to_string(&yml_path)
        .map_err(|e| DbtError::Validation(format!("failed to read dbt_project.yml: {e}")))?;
    let parsed: DbtProjectProfileYaml = serde_norway::from_str(&raw)
        .map_err(|e| DbtError::Validation(format!("invalid dbt_project.yml: {e}")))?;
    let profile = parsed
        .profile
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            parsed
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .ok_or_else(|| {
            DbtError::Validation("dbt_project.yml must define 'profile' or 'name'".to_string())
        })?;
    Ok(profile.to_string())
}

/// Renders an ephemeral `profiles.yml` using `{{ env_var('DBT_ENV_SECRET_CALMA_TARGET_PASSWORD') }}`
/// so plaintext passwords never touch disk (`FR-6`, `AC-4`, Review Focus #3).
pub fn render_ephemeral_profiles_yml(
    profile_name: &str,
    connector: &ConnectorRecord,
    target_schema: &str,
    threads: i64,
) -> Result<String, DbtError> {
    let host = connector
        .host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| DbtError::Validation("target connector has no host configured".into()))?;
    let threads = threads.clamp(1, 8);

    // dbt renders profiles.yml values as Jinja, where the secret env var is readable.
    for value in [
        Some(target_schema),
        Some(host),
        connector.username.as_deref(),
        connector.database_name.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if ["{{", "{%", "{#"].iter().any(|m| value.contains(m)) {
            return Err(DbtError::Validation(
                "targetSchema and connector fields must not contain Jinja delimiters".into(),
            ));
        }
    }

    let mut output_map = serde_norway::Mapping::new();
    match connector.connector_type.as_str() {
        "postgres" => {
            // Match calma-connector::postgres defaults (Important #11).
            let user = connector
                .username
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    DbtError::Validation(
                        "target postgres connector has no username configured".into(),
                    )
                })?;
            let database = connector
                .database_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("postgres");
            let port = connector.port.unwrap_or(5432);
            output_map.insert("type".into(), "postgres".into());
            output_map.insert("host".into(), host.into());
            output_map.insert("port".into(), port.into());
            output_map.insert("user".into(), user.into());
            output_map.insert(
                "password".into(),
                "{{ env_var('DBT_ENV_SECRET_CALMA_TARGET_PASSWORD') }}".into(),
            );
            output_map.insert("dbname".into(), database.into());
            output_map.insert("schema".into(), target_schema.into());
            output_map.insert("threads".into(), threads.into());
            output_map.insert(
                "sslmode".into(),
                if connector.tls { "require" } else { "prefer" }.into(),
            );
        }
        "clickhouse" => {
            let user = connector
                .username
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("default");
            let default_port = if connector.tls { 8443 } else { 8123 };
            let port = connector.port.unwrap_or(default_port);
            // dbt materializes into `schema` (a ClickHouse database), while Calma
            // discovers only the connector's database: keep them equal (`FR-9`).
            let database = connector
                .database_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("default");
            if target_schema != database {
                return Err(DbtError::Validation(format!(
                    "for ClickHouse, targetSchema must equal the connector database '{database}'"
                )));
            }
            output_map.insert("type".into(), "clickhouse".into());
            output_map.insert("host".into(), host.into());
            output_map.insert("port".into(), port.into());
            output_map.insert("user".into(), user.into());
            output_map.insert(
                "password".into(),
                "{{ env_var('DBT_ENV_SECRET_CALMA_TARGET_PASSWORD') }}".into(),
            );
            output_map.insert("schema".into(), target_schema.into());
            output_map.insert("threads".into(), threads.into());
            output_map.insert("secure".into(), connector.tls.into());
            output_map.insert("verify".into(), connector.tls.into());
        }
        other => {
            return Err(DbtError::Validation(format!(
                "unsupported dbt target connector type '{other}'"
            )));
        }
    }

    let mut outputs = serde_norway::Mapping::new();
    outputs.insert("calma".into(), serde_norway::Value::Mapping(output_map));

    let mut profile_body = serde_norway::Mapping::new();
    profile_body.insert("target".into(), "calma".into());
    profile_body.insert("outputs".into(), serde_norway::Value::Mapping(outputs));

    let mut root = BTreeMap::new();
    root.insert(
        profile_name.to_string(),
        serde_norway::Value::Mapping(profile_body),
    );

    let rendered = serde_norway::to_string(&root)
        .map_err(|e| DbtError::Upstream(format!("failed to serialize profiles.yml: {e}")))?;
    // Normalize single-quoted YAML escaping so the literal file contains
    // `env_var('DBT_ENV_SECRET_CALMA_TARGET_PASSWORD')` verbatim (AC-4).
    Ok(rendered.replace(
        "'{{ env_var(''DBT_ENV_SECRET_CALMA_TARGET_PASSWORD'') }}'",
        "\"{{ env_var('DBT_ENV_SECRET_CALMA_TARGET_PASSWORD') }}\"",
    ))
}

/// Checks `packages.yml` / `dependencies.yml` against `allow_network_packages`
/// and `CALMA_DBT_OFFLINE` (`EC-10`).
///
/// Returns `Ok(true)` if `dbt deps` should be executed before the main command,
/// `Ok(false)` if no `dbt deps` is needed, or `Err(DbtError::Validation)` if
/// unvendored packages are forbidden.
pub fn check_packages_yml_policy(
    project_dir: &Path,
    allow_network_packages: bool,
    offline_mode: bool,
) -> Result<bool, DbtError> {
    let has_packages_yml = project_dir.join("packages.yml").is_file()
        || project_dir.join("dependencies.yml").is_file();
    if !has_packages_yml {
        return Ok(false);
    }

    let dbt_packages_dir = project_dir.join("dbt_packages");
    let has_vendored = dbt_packages_dir.is_dir()
        && fs::read_dir(&dbt_packages_dir)
            .ok()
            .and_then(|mut it| it.next())
            .is_some();
    if has_vendored {
        return Ok(false);
    }

    if offline_mode {
        return Err(DbtError::Validation(
            "project contains packages.yml without vendored dbt_packages/, which is forbidden when CALMA_DBT_OFFLINE=true"
                .to_string(),
        ));
    }
    if !allow_network_packages {
        return Err(DbtError::Validation(
            "project contains packages.yml without vendored dbt_packages/; enable allowNetworkPackages (admin only) or vendor dbt_packages/"
                .to_string(),
        ));
    }
    Ok(true)
}

/// Streaming ring-buffer keeping at most `max_bytes` trailing bytes (`EC-8`, `NFR-3`).
pub struct BoundedLogTail {
    buf: VecDeque<u8>,
    max_bytes: usize,
    dropped_bytes: u64,
}

impl BoundedLogTail {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            buf: VecDeque::with_capacity(max_bytes.min(64 * 1024)),
            max_bytes: max_bytes.max(1),
            dropped_bytes: 0,
        }
    }

    pub fn push_bytes(&mut self, chunk: &[u8]) {
        if chunk.len() >= self.max_bytes {
            let overflow = chunk.len() - self.max_bytes;
            self.dropped_bytes = self
                .dropped_bytes
                .saturating_add(self.buf.len() as u64)
                .saturating_add(overflow as u64);
            self.buf.clear();
            self.buf.extend(&chunk[overflow..]);
            return;
        }
        let needed = self.buf.len().saturating_add(chunk.len());
        if needed > self.max_bytes {
            let to_drop = needed - self.max_bytes;
            self.buf.drain(..to_drop);
            self.dropped_bytes = self.dropped_bytes.saturating_add(to_drop as u64);
        }
        self.buf.extend(chunk);
    }

    /// Finalizes the log tail, advancing past any split UTF-8 continuation bytes
    /// (Review Focus #1) and redacting all non-empty secrets.
    pub fn finish(&self, redact_secrets: &[&str]) -> String {
        let mut raw: Vec<u8> = self.buf.iter().copied().collect();
        let mut dropped = self.dropped_bytes;
        if dropped > 0 {
            let mut start = 0usize;
            while start < raw.len() && (raw[start] & 0xC0) == 0x80 {
                start += 1;
            }
            if start > 0 {
                raw.drain(..start);
                dropped = dropped.saturating_add(start as u64);
            }
        }
        let mut body = String::from_utf8_lossy(&raw).into_owned();
        for secret in redact_secrets {
            if !secret.is_empty() {
                body = calma_connector::sanitize_error_with_secret(&body, secret);
                if body.contains(secret) {
                    body = body.replace(secret, "[REDACTED]");
                }
            }
        }
        if dropped > 0 {
            format!("[...truncated {dropped} bytes...]\n{body}")
        } else {
            body
        }
    }
}

/// Signal sent to an active `run_dbt_subprocess` call to abort execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelReason {
    None,
    UserCancelled,
    ServerShutdown,
}

/// Terminal outcome of a `dbt` subprocess invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubprocessOutcome {
    Exited { code: i32 },
    TimedOut,
    Cancelled,
    ServerShutdown,
}

/// Parameters for [`run_dbt_subprocess`].
#[derive(Debug, Clone)]
pub struct SubprocessSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub home_dir: PathBuf,
    pub venv_dir: Option<PathBuf>,
    pub target_password: String,
    pub timeout: Duration,
    pub grace_period: Duration,
}

/// Captured result of [`run_dbt_subprocess`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubprocessResult {
    pub outcome: SubprocessOutcome,
    pub log_tail: String,
}

#[cfg(unix)]
async fn terminate_process_group(child: &mut tokio::process::Child, grace_period: Duration) {
    if let Some(pid) = child.id() {
        let pgid = -(pid as libc::pid_t);
        unsafe {
            libc::kill(pgid, libc::SIGTERM);
        }
        let _ = tokio::time::timeout(grace_period, child.wait()).await;
        // Always: the direct child exiting says nothing about its grandchildren.
        unsafe {
            libc::kill(pgid, libc::SIGKILL);
        }
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

#[cfg(not(unix))]
async fn terminate_process_group(child: &mut tokio::process::Child, _grace_period: Duration) {
    let _ = child.kill().await;
    let _ = child.wait().await;
}

/// Executes a `dbt` (or fixture) subprocess with `Command::env_clear()`,
/// minimal safe allowlist environment, POSIX `process_group(0)` isolation,
/// streaming 256 KiB secret-redacted log capture, wall-clock timeout, and
/// cooperative cancel/shutdown termination (`FR-6`, `FR-9`, `AC-4`, `AC-7`).
pub async fn run_dbt_subprocess(
    spec: SubprocessSpec,
    mut cancel_rx: watch::Receiver<CancelReason>,
) -> Result<SubprocessResult, DbtError> {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .current_dir(&spec.cwd)
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // Minimal safe allowlist (FR-6, NFR-1): never forwards CALMA_MASTER_KEY or CALMA_BOOTSTRAP_TOKEN.
    let base_path =
        std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_string());
    if let Some(venv) = &spec.venv_dir {
        let venv_bin = venv.join("bin");
        cmd.env("VIRTUAL_ENV", venv);
        cmd.env("PATH", format!("{}:{base_path}", venv_bin.display()));
    } else {
        cmd.env("PATH", base_path);
    }
    cmd.env("HOME", &spec.home_dir);
    cmd.env("TMPDIR", &spec.home_dir);
    cmd.env("PYTHONIOENCODING", "utf-8");
    cmd.env("DO_NOT_TRACK", "1");
    cmd.env("DBT_SEND_ANONYMOUS_USAGE_STATS", "false");
    cmd.env(
        "DBT_ENV_SECRET_CALMA_TARGET_PASSWORD",
        &spec.target_password,
    );

    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn().map_err(|e| {
        DbtError::Upstream(format!(
            "failed to spawn dbt subprocess '{}': {e}",
            spec.program.display()
        ))
    })?;

    let tail = Arc::new(Mutex::new(BoundedLogTail::new(MAX_LOG_TAIL_BYTES)));

    let stdout_task = child.stdout.take().map(|mut reader| {
        let tail = Arc::clone(&tail);
        tokio::spawn(async move {
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                tail.lock().await.push_bytes(&buf[..n]);
            }
        })
    });
    let stderr_task = child.stderr.take().map(|mut reader| {
        let tail = Arc::clone(&tail);
        tokio::spawn(async move {
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                tail.lock().await.push_bytes(&buf[..n]);
            }
        })
    });

    let sleep = tokio::time::sleep(spec.timeout);
    tokio::pin!(sleep);
    let mut cancel_closed = false;

    let outcome = loop {
        tokio::select! {
            biased;
            res = child.wait() => {
                let status = res.map_err(|e| DbtError::Upstream(format!("failed waiting on dbt process: {e}")))?;
                break SubprocessOutcome::Exited { code: status.code().unwrap_or(-1) };
            }
            _ = &mut sleep => {
                terminate_process_group(&mut child, spec.grace_period).await;
                break SubprocessOutcome::TimedOut;
            }
            changed = cancel_rx.changed(), if !cancel_closed => {
                let reason = *cancel_rx.borrow();
                match reason {
                    CancelReason::UserCancelled => {
                        terminate_process_group(&mut child, spec.grace_period).await;
                        break SubprocessOutcome::Cancelled;
                    }
                    CancelReason::ServerShutdown => {
                        terminate_process_group(&mut child, spec.grace_period).await;
                        break SubprocessOutcome::ServerShutdown;
                    }
                    CancelReason::None => {
                        if changed.is_err() {
                            // Disable this select! branch instead of awaiting pending() (Critical #2).
                            cancel_closed = true;
                        }
                    }
                }
            }
        }
    };

    // Bound pipe drain awaits so a surviving grandchild holding stdout/stderr
    // cannot hang the worker forever (Important #5).
    let pipe_drain = Duration::from_secs(2);
    if let Some(mut t) = stdout_task {
        if tokio::time::timeout(pipe_drain, &mut t).await.is_err() {
            t.abort();
        }
    }
    if let Some(mut t) = stderr_task {
        if tokio::time::timeout(pipe_drain, &mut t).await.is_err() {
            t.abort();
        }
    }

    let secrets: Vec<&str> = if spec.target_password.is_empty() {
        Vec::new()
    } else {
        vec![spec.target_password.as_str()]
    };
    let log_tail = tail.lock().await.finish(&secrets);

    Ok(SubprocessResult { outcome, log_tail })
}
