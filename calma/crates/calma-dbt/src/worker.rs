//! Background `dbt` worker: atomic run claiming, 10 s heartbeat lease,
//! 30 s stale-run `WORKER_LOST` recovery, TOCTOU & host-allowlist re-checks,
//! ephemeral `0700` `profiles.yml`, post-run artifact ingestion, and automatic
//! warehouse table discovery refresh (`Spec 02 FR-6`, `FR-9`, `AC-3`, `AC-4`,
//! `AC-7`, `EC-4`, `EC-6`, `EC-7`, `EC-9`, `EC-10`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use calma_connector::{decrypt_secret, ensure_host_allowed, EngineContext, EngineRegistry};
use calma_core::{AppConfig, SecretCipher};
use calma_store::{
    ConnectorRepo, DbtCommand, DbtManifestSnapshot, DbtRepo, DbtRunCompletion, DbtRunRecord,
    DbtRunStatus, DbtSourceMode, DiscoveredColumn, DiscoveredTable,
};
use chrono::{DateTime, SecondsFormat, Utc};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::artifacts::{parse_manifest_json, parse_run_results_json};
use crate::error::DbtError;
use crate::local_path::validate_local_project_dir;
use crate::runner::{
    check_packages_yml_policy, parse_dbt_profile_name, render_ephemeral_profiles_yml,
    run_dbt_subprocess, CancelReason, SubprocessOutcome, SubprocessSpec,
};
use crate::runtime::resolve_or_provision_runtime;

const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(1);
const DEFAULT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
const DEFAULT_STALE_THRESHOLD: Duration = Duration::from_secs(30);
const DEFAULT_GRACE_PERIOD: Duration = Duration::from_secs(5);
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Timing and identity configuration for [`DbtWorker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbtWorkerConfig {
    pub worker_id: String,
    pub poll_interval: Duration,
    pub heartbeat_interval: Duration,
    pub stale_threshold: Duration,
}

impl Default for DbtWorkerConfig {
    fn default() -> Self {
        Self {
            worker_id: format!("dbt-worker-{}", Uuid::new_v4()),
            poll_interval: DEFAULT_POLL_INTERVAL,
            heartbeat_interval: DEFAULT_HEARTBEAT_INTERVAL,
            stale_threshold: DEFAULT_STALE_THRESHOLD,
        }
    }
}

fn format_rfc3339_millis(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn now_rfc3339_millis() -> String {
    format_rfc3339_millis(Utc::now())
}

fn redact_secret(raw: &str, secret: &str) -> String {
    let sanitized = if secret.is_empty() {
        calma_connector::sanitize_error(raw)
    } else {
        calma_connector::sanitize_error_with_secret(raw, secret)
    };
    if !secret.is_empty() && sanitized.contains(secret) {
        sanitized.replace(secret, "[REDACTED]")
    } else {
        sanitized
    }
}

/// RAII guard that guarantees the ephemeral `profiles/` directory is removed
/// when a run exits, fails, or panics (`FR-6`, `AC-4`).
struct EphemeralDirGuard(PathBuf);

impl Drop for EphemeralDirGuard {
    fn drop(&mut self) {
        if self.0.exists() {
            if let Err(err) = fs::remove_dir_all(&self.0) {
                tracing::warn!(
                    path = %self.0.display(),
                    error = %err,
                    "failed to remove ephemeral dbt profiles directory"
                );
            }
        }
    }
}

fn write_ephemeral_profiles(
    profiles_dir: &Path,
    yaml: &str,
) -> Result<EphemeralDirGuard, DbtError> {
    fs::create_dir_all(profiles_dir)
        .map_err(|e| DbtError::Upstream(format!("failed to create ephemeral profiles dir: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(profiles_dir, fs::Permissions::from_mode(0o700)).map_err(|e| {
            DbtError::Upstream(format!("failed to chmod 0700 ephemeral profiles dir: {e}"))
        })?;
    }
    let profiles_file = profiles_dir.join("profiles.yml");
    fs::write(&profiles_file, yaml)
        .map_err(|e| DbtError::Upstream(format!("failed to write ephemeral profiles.yml: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&profiles_file, fs::Permissions::from_mode(0o600)).map_err(|e| {
            DbtError::Upstream(format!("failed to chmod 0600 ephemeral profiles.yml: {e}"))
        })?;
    }
    Ok(EphemeralDirGuard(profiles_dir.to_path_buf()))
}

fn spawn_heartbeat<S>(
    store: Arc<S>,
    run_id: String,
    worker_id: String,
    interval: Duration,
) -> (oneshot::Sender<()>, JoinHandle<()>)
where
    S: DbtRepo + Send + Sync + 'static,
{
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                _ = &mut stop_rx => break,
                _ = tokio::time::sleep(interval) => {
                    let now = now_rfc3339_millis();
                    match store.heartbeat_dbt_run(&run_id, &worker_id, &now).await {
                        Ok(true) => {}
                        Ok(false) => {
                            tracing::warn!(
                                dbt_run_id = %run_id,
                                worker_id = %worker_id,
                                "dbt run heartbeat rejected; stopping heartbeat"
                            );
                            break;
                        }
                        Err(err) => {
                            tracing::warn!(
                                dbt_run_id = %run_id,
                                worker_id = %worker_id,
                                error = %err,
                                "failed to renew dbt run heartbeat"
                            );
                        }
                    }
                }
            }
        }
    });
    (stop_tx, handle)
}

fn spawn_cancel_watcher<S>(
    store: Arc<S>,
    run_id: String,
    mut shutdown_rx: watch::Receiver<bool>,
    cancel_tx: watch::Sender<CancelReason>,
) -> (oneshot::Sender<()>, JoinHandle<()>)
where
    S: DbtRepo + Send + Sync + 'static,
{
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        if *shutdown_rx.borrow() {
            let _ = cancel_tx.send(CancelReason::ServerShutdown);
            return;
        }
        let mut shutdown_closed = false;
        loop {
            tokio::select! {
                biased;
                _ = &mut stop_rx => break,
                res = shutdown_rx.changed(), if !shutdown_closed => {
                    match res {
                        Ok(()) if *shutdown_rx.borrow() => {
                            let _ = cancel_tx.send(CancelReason::ServerShutdown);
                            break;
                        }
                        Ok(()) => {}
                        Err(_) => {
                            // Avoid 100% CPU busy-loop when shutdown_tx is dropped (Important #4).
                            shutdown_closed = true;
                        }
                    }
                }
                _ = tokio::time::sleep(CANCEL_POLL_INTERVAL) => {
                    if let Ok(true) = store.is_dbt_run_cancel_requested(&run_id).await {
                        let _ = cancel_tx.send(CancelReason::UserCancelled);
                        break;
                    }
                }
            }
        }
    });
    (stop_tx, handle)
}

/// Polls SQLite for queued `dbt_runs`, renews leases while executing isolated
/// `dbt-core` subprocesses, parses `manifest.json` + `run_results.json`, and
/// reaps stale `running` rows as `WORKER_LOST` (`Spec 02 FR-9`).
pub struct DbtWorker<S>
where
    S: DbtRepo + ConnectorRepo + Send + Sync + 'static,
{
    store: Arc<S>,
    config: AppConfig,
    cipher: Arc<SecretCipher>,
    worker_config: DbtWorkerConfig,
}

impl<S> DbtWorker<S>
where
    S: DbtRepo + ConnectorRepo + Send + Sync + 'static,
{
    pub fn new(
        store: Arc<S>,
        config: AppConfig,
        cipher: Arc<SecretCipher>,
        worker_config: DbtWorkerConfig,
    ) -> Self {
        Self {
            store,
            config,
            cipher,
            worker_config,
        }
    }

    /// Reaps stale `running` `dbt_runs` whose `heartbeat_at` is older than
    /// `stale_threshold` (`AC-7`, `FR-9`).
    pub async fn reap_stale_once(&self) -> Vec<String> {
        let now_dt = Utc::now();
        let threshold = chrono::Duration::from_std(self.worker_config.stale_threshold)
            .unwrap_or_else(
                |_| chrono::Duration::seconds(DEFAULT_STALE_THRESHOLD.as_secs() as i64),
            );
        let stale_before = format_rfc3339_millis(now_dt - threshold);
        let now = format_rfc3339_millis(now_dt);
        match self.store.reap_stale_dbt_runs(&stale_before, &now).await {
            Ok(ids) => {
                if !ids.is_empty() {
                    tracing::warn!(
                        worker_id = %self.worker_config.worker_id,
                        reaped_count = ids.len(),
                        reaped_run_ids = ?ids,
                        "reaped stale dbt runs as WORKER_LOST"
                    );
                }
                ids
            }
            Err(err) => {
                tracing::warn!(
                    worker_id = %self.worker_config.worker_id,
                    error = %err,
                    "failed to reap stale dbt runs"
                );
                Vec::new()
            }
        }
    }

    /// Claims and executes at most one queued `dbt` run. Returns `Ok(true)` if
    /// a run was claimed and processed, `Ok(false)` when the queue was empty.
    pub async fn run_once(&self, shutdown: &watch::Receiver<bool>) -> Result<bool, DbtError> {
        let now = now_rfc3339_millis();
        let claimed = self
            .store
            .claim_next_dbt_run(&self.worker_config.worker_id, &now)
            .await
            .map_err(DbtError::Engine)?;
        let Some(run) = claimed else {
            return Ok(false);
        };

        self.execute_claimed_run(run, shutdown.clone()).await;
        Ok(true)
    }

    /// Runs the continuous worker loop until `shutdown` becomes `true`.
    pub async fn run(self, mut shutdown: watch::Receiver<bool>) -> Result<(), DbtError> {
        tracing::info!(
            worker_id = %self.worker_config.worker_id,
            poll_interval_ms = self.worker_config.poll_interval.as_millis() as u64,
            heartbeat_interval_ms = self.worker_config.heartbeat_interval.as_millis() as u64,
            stale_threshold_ms = self.worker_config.stale_threshold.as_millis() as u64,
            "dbt worker loop started"
        );

        let mut last_reap = std::time::Instant::now() - self.worker_config.heartbeat_interval;

        loop {
            if *shutdown.borrow() {
                break;
            }
            if last_reap.elapsed() >= self.worker_config.heartbeat_interval {
                self.reap_stale_once().await;
                last_reap = std::time::Instant::now();
            }

            match self.run_once(&shutdown).await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(err) => {
                    tracing::warn!(
                        worker_id = %self.worker_config.worker_id,
                        error = %err,
                        "dbt worker poll iteration failed"
                    );
                }
            }

            tokio::select! {
                biased;
                res = shutdown.changed() => {
                    if res.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                _ = tokio::time::sleep(self.worker_config.poll_interval) => {}
            }
        }

        tracing::info!(worker_id = %self.worker_config.worker_id, "dbt worker loop stopped");
        Ok(())
    }

    async fn fail_run_early(&self, run: &DbtRunRecord, secret: &str, message: String) {
        let finished_at = now_rfc3339_millis();
        let safe_msg = redact_secret(&message, secret);
        let completion = DbtRunCompletion {
            run_id: run.id.clone(),
            project_id: run.project_id.clone(),
            status: DbtRunStatus::Failed,
            log_tail: String::new(),
            error_summary: Some(safe_msg),
            finished_at,
            manifest_snapshot: None,
            node_results: Vec::new(),
        };
        if let Err(err) = self.store.complete_dbt_run(&completion).await {
            tracing::error!(
                dbt_run_id = %run.id,
                dbt_project_id = %run.project_id,
                error = %err,
                "failed to persist early dbt run failure"
            );
        }
    }

    async fn execute_claimed_run(&self, run: DbtRunRecord, shutdown_rx: watch::Receiver<bool>) {
        let started = std::time::Instant::now();
        let (hb_stop, hb_handle) = spawn_heartbeat(
            Arc::clone(&self.store),
            run.id.clone(),
            self.worker_config.worker_id.clone(),
            self.worker_config.heartbeat_interval,
        );

        let result = self.execute_claimed_run_inner(&run, shutdown_rx).await;

        let _ = hb_stop.send(());
        let _ = hb_handle.await;

        let duration_ms = started.elapsed().as_millis() as u64;
        match result {
            Ok((status, secret_for_redaction)) => {
                let _ = secret_for_redaction;
                tracing::info!(
                    dbt_project_id = %run.project_id,
                    dbt_run_id = %run.id,
                    command = %run.command.as_str(),
                    status = %status.as_str(),
                    duration_ms = duration_ms,
                    "dbt run finished"
                );
            }
            Err((err, secret)) => {
                tracing::warn!(
                    dbt_project_id = %run.project_id,
                    dbt_run_id = %run.id,
                    command = %run.command.as_str(),
                    status = "failed",
                    duration_ms = duration_ms,
                    error = %redact_secret(&err.to_string(), &secret),
                    "dbt run failed prior to completion"
                );
                self.fail_run_early(&run, &secret, early_error_summary(&err))
                    .await;
            }
        }
    }

    async fn execute_claimed_run_inner(
        &self,
        run: &DbtRunRecord,
        shutdown_rx: watch::Receiver<bool>,
    ) -> Result<(DbtRunStatus, String), (DbtError, String)> {
        let project = self
            .store
            .get_dbt_project(&run.project_id)
            .await
            .map_err(|e| (DbtError::Engine(e), String::new()))?
            .ok_or_else(|| {
                (
                    DbtError::NotFound(format!("dbt project '{}' not found", run.project_id)),
                    String::new(),
                )
            })?;

        let connector = self
            .store
            .get_connector(&project.target_connector_id)
            .await
            .map_err(|e| (DbtError::Engine(e), String::new()))?
            .ok_or_else(|| {
                (
                    DbtError::NotFound(format!(
                        "target connector '{}' not found",
                        project.target_connector_id
                    )),
                    String::new(),
                )
            })?;

        // 1. Re-validate connector host against CALMA_CONNECTOR_HOST_ALLOWLIST (FR-6, EC-9).
        let host = connector.host.as_deref().unwrap_or("");
        let port = connector.port.and_then(|p| u16::try_from(p).ok());
        ensure_host_allowed(self.config.host_allowlist.as_ref(), host, port)
            .await
            .map_err(|e| (DbtError::Engine(e.into_api_error()), String::new()))?;

        // 2. Re-validate project directory (closes TOCTOU on local_path — Review Focus #2).
        let project_dir = match project.source_mode {
            DbtSourceMode::ManagedBundle => {
                let src = self
                    .config
                    .data_dir
                    .join("dbt")
                    .join("projects")
                    .join(&project.id)
                    .join("src");
                if !src.join("dbt_project.yml").is_file() {
                    return Err((
                        DbtError::Validation(
                            "managed_bundle project has no uploaded dbt bundle yet".into(),
                        ),
                        String::new(),
                    ));
                }
                src
            }
            DbtSourceMode::LocalPath => {
                let raw_path = project.local_path.clone().ok_or_else(|| {
                    (
                        DbtError::Validation(
                            "local_path project has no local_path configured".into(),
                        ),
                        String::new(),
                    )
                })?;
                let root = self.config.dbt_projects_root.clone();
                let validated = tokio::task::spawn_blocking(move || {
                    validate_local_project_dir(root.as_deref(), &raw_path)
                })
                .await
                .map_err(|e| {
                    (
                        DbtError::Upstream(format!("local_path validation join error: {e}")),
                        String::new(),
                    )
                })?
                .map_err(|e| (e, String::new()))?;
                validated.canonical_dir
            }
        };

        // 3. Decrypt target connector password strictly in memory.
        let secret = decrypt_secret(&self.cipher, &connector)
            .map_err(|e| (DbtError::Engine(e.into_api_error()), String::new()))?;
        let secret_plain = secret.expose().to_string();

        // 4. Check packages.yml policy (EC-10).
        let needs_deps = check_packages_yml_policy(
            &project_dir,
            project.allow_network_packages,
            self.config.dbt_offline,
        )
        .map_err(|e| (e, secret_plain.clone()))?;

        // 5. Resolve or provision Python/uv runtime (FR-4, EC-5).
        let cfg_clone = self.config.clone();
        let adapter = connector.connector_type.clone();
        let runtime =
            tokio::task::spawn_blocking(move || resolve_or_provision_runtime(&cfg_clone, &adapter))
                .await
                .map_err(|e| {
                    (
                        DbtError::Upstream(format!("runtime resolution join error: {e}")),
                        secret_plain.clone(),
                    )
                })?
                .map_err(|e| (e, secret_plain.clone()))?;

        // 6. Prepare ephemeral per-run workspace & 0700 profiles.yml (FR-6, AC-4).
        let run_dir = self.config.data_dir.join("dbt").join("runs").join(&run.id);
        let profiles_dir = run_dir.join("profiles");
        let target_dir = run_dir.join("target");
        let log_dir = run_dir.join("logs");
        // Artifacts are ingested into SQLite, so nothing in the run dir outlives the run.
        let run_dir_guard = RemoveDirOnDrop(run_dir.clone());
        fs::create_dir_all(&target_dir)
            .and_then(|_| fs::create_dir_all(&log_dir))
            .map_err(|e| {
                (
                    DbtError::Upstream(format!("failed to create dbt run dir: {e}")),
                    secret_plain.clone(),
                )
            })?;

        let profile_name =
            parse_dbt_profile_name(&project_dir).map_err(|e| (e, secret_plain.clone()))?;
        let profiles_yml = render_ephemeral_profiles_yml(
            &profile_name,
            &connector,
            &project.target_schema,
            project.threads,
        )
        .map_err(|e| (e, secret_plain.clone()))?;
        let profiles_guard = write_ephemeral_profiles(&profiles_dir, &profiles_yml)
            .map_err(|e| (e, secret_plain.clone()))?;

        // 7. Wire cancellation & server shutdown watcher.
        let (cancel_tx, cancel_rx) = watch::channel(CancelReason::None);
        let (watcher_stop, watcher_handle) = spawn_cancel_watcher(
            Arc::clone(&self.store),
            run.id.clone(),
            shutdown_rx,
            cancel_tx,
        );

        let timeout = Duration::from_secs(run.timeout_secs.clamp(1, 3600) as u64);

        // Optional `dbt deps` if packages.yml is unvendored & explicitly allowed.
        if needs_deps {
            let deps_res = run_dbt_subprocess(
                SubprocessSpec {
                    program: runtime.python_bin.clone(),
                    args: vec![
                        "-m".into(),
                        "dbt.cli.main".into(),
                        "deps".into(),
                        "--project-dir".into(),
                        project_dir.display().to_string(),
                        "--profiles-dir".into(),
                        profiles_dir.display().to_string(),
                        "--log-path".into(),
                        log_dir.display().to_string(),
                    ],
                    cwd: project_dir.clone(),
                    home_dir: run_dir.clone(),
                    venv_dir: runtime.venv_dir.clone(),
                    // packages.yml may reference secret env vars; deps needs none.
                    target_password: String::new(),
                    timeout,
                    grace_period: DEFAULT_GRACE_PERIOD,
                },
                cancel_rx.clone(),
            )
            .await
            .map_err(|e| (e, secret_plain.clone()))?;

            if deps_res.outcome != (SubprocessOutcome::Exited { code: 0 }) {
                let _ = watcher_stop.send(());
                let _ = watcher_handle.await;
                drop((profiles_guard, run_dir_guard));
                let (status, summary) = map_subprocess_outcome(deps_res.outcome, "dbt deps");
                self.store
                    .complete_dbt_run(&DbtRunCompletion {
                        run_id: run.id.clone(),
                        project_id: run.project_id.clone(),
                        status,
                        log_tail: deps_res.log_tail,
                        error_summary: summary,
                        finished_at: now_rfc3339_millis(),
                        manifest_snapshot: None,
                        node_results: Vec::new(),
                    })
                    .await
                    .map_err(|e| (DbtError::Engine(e), secret_plain.clone()))?;
                return Ok((status, secret_plain));
            }
        }

        // 8. Build main dbt command arguments (`FR-5`).
        let mut args: Vec<String> = vec![
            "-m".into(),
            "dbt.cli.main".into(),
            run.command.as_str().into(),
            "--project-dir".into(),
            project_dir.display().to_string(),
            "--profiles-dir".into(),
            profiles_dir.display().to_string(),
            "--target-path".into(),
            target_dir.display().to_string(),
            "--log-path".into(),
            log_dir.display().to_string(),
        ];
        if let Some(sel) = &run.select_expr {
            args.push("--select".into());
            args.push(sel.clone());
        }
        if let Some(excl) = &run.exclude_expr {
            args.push("--exclude".into());
            args.push(excl.clone());
        }
        if run.full_refresh && matches!(run.command, DbtCommand::Run | DbtCommand::Build) {
            args.push("--full-refresh".into());
        }

        let sub_res = run_dbt_subprocess(
            SubprocessSpec {
                program: runtime.python_bin.clone(),
                args,
                cwd: project_dir.clone(),
                home_dir: run_dir.clone(),
                venv_dir: runtime.venv_dir.clone(),
                target_password: secret_plain.clone(),
                timeout,
                grace_period: DEFAULT_GRACE_PERIOD,
            },
            cancel_rx,
        )
        .await
        .map_err(|e| (e, secret_plain.clone()))?;

        let _ = watcher_stop.send(());
        let _ = watcher_handle.await;

        // 9. Always parse manifest.json & run_results.json if emitted, even on non-zero exit (EC-4).
        let finished_at = now_rfc3339_millis();
        let manifest_path = target_dir.join("manifest.json");
        let run_results_path = target_dir.join("run_results.json");

        // Only replace the active manifest snapshot when dbt exited normally
        // (code 0 or non-zero test failure per EC-4); aborted runs must not
        // clobber the last known-good catalog (Important #10).
        let manifest_snapshot = if matches!(sub_res.outcome, SubprocessOutcome::Exited { .. })
            && manifest_path.is_file()
        {
            let pid = project.id.clone();
            let ts = finished_at.clone();
            let path = manifest_path.clone();
            match tokio::task::spawn_blocking(move || {
                let bytes = fs::read(&path).map_err(|e| format!("read error: {e}"))?;
                parse_manifest_json(&pid, &bytes, &ts).map_err(|e| e.to_string())
            })
            .await
            {
                Ok(Ok(mut m)) => {
                    m.redact(&secret_plain);
                    Some(DbtManifestSnapshot {
                        manifest_hash: m.manifest_hash,
                        updated_at: finished_at.clone(),
                        nodes: m.nodes,
                        columns: m.columns,
                    })
                }
                Ok(Err(err)) => {
                    tracing::warn!(
                        dbt_project_id = %run.project_id,
                        dbt_run_id = %run.id,
                        error = %redact_secret(&err, &secret_plain),
                        "failed to parse dbt manifest.json"
                    );
                    None
                }
                Err(err) => {
                    tracing::warn!(
                        dbt_project_id = %run.project_id,
                        dbt_run_id = %run.id,
                        error = %err,
                        "manifest parse task panicked"
                    );
                    None
                }
            }
        } else {
            None
        };

        let node_results = if run_results_path.is_file() {
            let rid = run.id.clone();
            let sec = secret_plain.clone();
            let path = run_results_path.clone();
            match tokio::task::spawn_blocking(move || {
                let bytes = fs::read(&path).map_err(|e| format!("read error: {e}"))?;
                let secrets: Vec<&str> = if sec.is_empty() {
                    Vec::new()
                } else {
                    vec![sec.as_str()]
                };
                parse_run_results_json(&rid, &bytes, &secrets).map_err(|e| e.to_string())
            })
            .await
            {
                Ok(Ok(res)) => res,
                Ok(Err(err)) => {
                    tracing::warn!(
                        dbt_project_id = %run.project_id,
                        dbt_run_id = %run.id,
                        error = %redact_secret(&err, &secret_plain),
                        "failed to parse dbt run_results.json"
                    );
                    Vec::new()
                }
                Err(err) => {
                    tracing::warn!(
                        dbt_project_id = %run.project_id,
                        dbt_run_id = %run.id,
                        error = %err,
                        "run_results parse task panicked"
                    );
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };

        let (status, error_summary) =
            map_subprocess_outcome(sub_res.outcome, &format!("dbt {}", run.command.as_str()));
        let error_summary = error_summary.map(|s| redact_secret(&s, &secret_plain));
        // Before the run turns terminal: a client that sees "finished" must not find
        // `profiles/` still on disk (AC-4).
        drop((profiles_guard, run_dir_guard));

        // 10. Auto-refresh `data_source_tables` on run/build/seed when any model ran or succeeded (FR-9, AC-3, Review Focus #4).
        // Before the run turns terminal, so "success" means the tables are visible.
        let is_materializing_cmd = matches!(
            run.command,
            DbtCommand::Run | DbtCommand::Build | DbtCommand::Seed
        );
        let any_model_succeeded = node_results.iter().any(|r| {
            matches!(r.resource_type.as_str(), "model" | "seed" | "snapshot")
                && matches!(r.status.to_ascii_lowercase().as_str(), "success" | "pass")
        });
        if is_materializing_cmd
            && (status == DbtRunStatus::Success
                || (status == DbtRunStatus::Failed && any_model_succeeded))
        {
            self.refresh_connector_catalog(&connector, secret, &finished_at)
                .await;
        }

        self.store
            .complete_dbt_run(&DbtRunCompletion {
                run_id: run.id.clone(),
                project_id: run.project_id.clone(),
                status,
                log_tail: sub_res.log_tail,
                error_summary,
                finished_at: finished_at.clone(),
                manifest_snapshot,
                node_results,
            })
            .await
            .map_err(|e| (DbtError::Engine(e), secret_plain.clone()))?;

        Ok((status, secret_plain))
    }

    async fn refresh_connector_catalog(
        &self,
        connector: &calma_store::ConnectorRecord,
        secret: calma_core::SecretString,
        discovered_at: &str,
    ) {
        let registry = EngineRegistry::with_default_engines();
        let Ok(engine) = registry.engine_for(&connector.connector_type) else {
            return;
        };
        let ctx = EngineContext::new(connector, secret, self.config.host_allowlist.as_ref());
        match engine.discover(&ctx).await {
            Ok(tables) => {
                let existing = match self.store.list_discovered_tables(&connector.id).await {
                    Ok(rows) => rows,
                    Err(err) => {
                        tracing::warn!(
                            connector_id = %connector.id,
                            error = %err,
                            "failed to load existing discovered tables before dbt catalog refresh"
                        );
                        return;
                    }
                };
                let mapped =
                    merge_discovered_tables(&connector.id, &existing, tables, discovered_at);
                if let Err(err) = self
                    .store
                    .replace_discovered_tables(&connector.id, &mapped)
                    .await
                {
                    tracing::warn!(
                        connector_id = %connector.id,
                        error = %err,
                        "failed to persist post-dbt discovered tables"
                    );
                }
            }
            Err(err) => {
                tracing::warn!(
                    connector_id = %connector.id,
                    error = ?err,
                    "failed to refresh connector catalog after dbt run"
                );
            }
        }
    }
}

struct RemoveDirOnDrop(std::path::PathBuf);

impl Drop for RemoveDirOnDrop {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_dir_all(&self.0) {
            if err.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(path = %self.0.display(), error = %err, "failed to remove dbt run dir");
            }
        }
    }
}

/// Merges freshly discovered warehouse tables with existing `data_source_tables`
/// rows, preserving stable table `id` and admin `is_queryable` ACLs (Critical #1).
pub fn merge_discovered_tables(
    connector_id: &str,
    existing: &[DiscoveredTable],
    incoming: Vec<calma_connector::DiscoveredTable>,
    updated_at: &str,
) -> Vec<DiscoveredTable> {
    let existing_by_key: std::collections::HashMap<(&str, &str), &DiscoveredTable> = existing
        .iter()
        .map(|t| ((t.schema_name.as_str(), t.name.as_str()), t))
        .collect();
    incoming
        .into_iter()
        .map(|t| {
            let prev = existing_by_key
                .get(&(t.schema_name.as_str(), t.name.as_str()))
                .copied();
            DiscoveredTable {
                id: prev
                    .map(|p| p.id.clone())
                    .unwrap_or_else(|| Uuid::new_v4().to_string()),
                connector_id: connector_id.to_string(),
                schema_name: t.schema_name,
                name: t.name,
                table_type: t.table_type,
                row_count: t.row_count,
                file_path: prev.and_then(|p| p.file_path.clone()),
                columns: t
                    .columns
                    .into_iter()
                    .map(|c| DiscoveredColumn {
                        name: c.name,
                        data_type: c.data_type,
                        nullable: c.nullable,
                        is_primary_key: c.is_primary_key,
                    })
                    .collect(),
                is_queryable: prev.map(|p| p.is_queryable).unwrap_or(true),
                updated_at: updated_at.to_string(),
            }
        })
        .collect()
}

fn map_subprocess_outcome(
    outcome: SubprocessOutcome,
    label: &str,
) -> (DbtRunStatus, Option<String>) {
    match outcome {
        SubprocessOutcome::Exited { code: 0 } => (DbtRunStatus::Success, None),
        SubprocessOutcome::Exited { code } => (
            DbtRunStatus::Failed,
            Some(format!("{label} exited with code {code}")),
        ),
        SubprocessOutcome::TimedOut => (
            DbtRunStatus::Failed,
            Some("DBT_RUN_TIMEOUT: dbt subprocess exceeded configured timeout".to_string()),
        ),
        SubprocessOutcome::Cancelled => (
            DbtRunStatus::Cancelled,
            Some("cancelled by user".to_string()),
        ),
        SubprocessOutcome::ServerShutdown => {
            (DbtRunStatus::Failed, Some("SERVER_SHUTDOWN".to_string()))
        }
    }
}

/// `Spec 03 EC-4`: a missing runtime is recorded with its code.
fn early_error_summary(err: &DbtError) -> String {
    match err {
        DbtError::RuntimeUnavailable(message) => format!("DBT_RUNTIME_UNAVAILABLE: {message}"),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod early_error_tests {
    use super::*;

    #[test]
    fn a_missing_runtime_is_recorded_with_its_code() {
        let err = DbtError::RuntimeUnavailable("no uv".into());
        assert_eq!(early_error_summary(&err), "DBT_RUNTIME_UNAVAILABLE: no uv");
    }
}
