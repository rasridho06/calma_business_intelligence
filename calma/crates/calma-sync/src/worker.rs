//! Background sync worker: atomic run claiming, lease heartbeats, stale-run
//! crash recovery (`WORKER_LOST`), and graceful shutdown (`FR-19`, `NFR-11`).

use std::sync::Arc;
use std::time::Duration;

use calma_core::{HostAllowlist, SecretCipher};
use calma_store::{ConnectorRepo, SyncRepo, SyncRun};
use chrono::{DateTime, SecondsFormat, Utc};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::error::SyncError;
use crate::executor::SyncExecutor;

const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(1);
const DEFAULT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
const DEFAULT_STALE_THRESHOLD: Duration = Duration::from_secs(30);

/// Timing and identity configuration for [`SyncWorker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerConfig {
    pub worker_id: String,
    pub poll_interval: Duration,
    pub heartbeat_interval: Duration,
    pub stale_threshold: Duration,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            worker_id: format!("worker-{}", Uuid::new_v4()),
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

fn spawn_heartbeat<S>(
    store: Arc<S>,
    run_id: String,
    worker_id: String,
    interval: Duration,
) -> (oneshot::Sender<()>, JoinHandle<()>)
where
    S: SyncRepo + Send + Sync + 'static,
{
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                _ = &mut stop_rx => break,
                _ = tokio::time::sleep(interval) => {
                    let now = now_rfc3339_millis();
                    match store.heartbeat_sync_run(&run_id, &worker_id, &now).await {
                        Ok(true) => {}
                        Ok(false) => {
                            tracing::warn!(
                                run_id = %run_id,
                                worker_id = %worker_id,
                                "sync run heartbeat rejected; stopping heartbeat"
                            );
                            break;
                        }
                        Err(err) => {
                            tracing::warn!(
                                run_id = %run_id,
                                worker_id = %worker_id,
                                error = %err,
                                "failed to renew sync run heartbeat"
                            );
                        }
                    }
                }
            }
        }
    });
    (stop_tx, handle)
}

async fn reap_stale_once<S: SyncRepo>(
    store: &S,
    worker_id: &str,
    stale_threshold: chrono::Duration,
) {
    let now_dt = Utc::now();
    let stale_before = format_rfc3339_millis(now_dt - stale_threshold);
    let now = format_rfc3339_millis(now_dt);
    match store.reap_stale_runs(&stale_before, &now).await {
        Ok(ids) if !ids.is_empty() => {
            tracing::warn!(
                worker_id = %worker_id,
                reaped_count = ids.len(),
                reaped_run_ids = ?ids,
                "reaped stale sync runs as WORKER_LOST"
            );
        }
        Ok(_) => {}
        Err(err) => {
            tracing::warn!(
                worker_id = %worker_id,
                error = %err,
                "failed to reap stale sync runs"
            );
        }
    }
}

fn spawn_reaper<S>(
    store: Arc<S>,
    worker_id: String,
    interval: Duration,
    stale_threshold: chrono::Duration,
) -> (oneshot::Sender<()>, JoinHandle<()>)
where
    S: SyncRepo + Send + Sync + 'static,
{
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                _ = &mut stop_rx => break,
                _ = tokio::time::sleep(interval) => {
                    reap_stale_once(&*store, &worker_id, stale_threshold).await;
                }
            }
        }
    });
    (stop_tx, handle)
}

/// Polls SQLite for queued sync runs, renews leases while executing, and reaps
/// stale `running` rows as `failed` (`WORKER_LOST`).
pub struct SyncWorker<S>
where
    S: SyncRepo + ConnectorRepo + Send + Sync + 'static,
{
    store: Arc<S>,
    executor: SyncExecutor<S>,
    config: WorkerConfig,
}

impl<S> SyncWorker<S>
where
    S: SyncRepo + ConnectorRepo + Send + Sync + 'static,
{
    /// Construct a new worker sharing the metadata store, secret cipher, and
    /// optional outbound host allowlist.
    pub fn new(
        store: Arc<S>,
        cipher: Arc<SecretCipher>,
        allowlist: Option<HostAllowlist>,
        config: WorkerConfig,
    ) -> Self {
        let executor = SyncExecutor::new(store.clone(), cipher, allowlist);
        Self {
            store,
            executor,
            config,
        }
    }

    async fn execute_with_heartbeat(&self, run: &SyncRun) {
        let (stop_tx, hb_handle) = spawn_heartbeat(
            self.store.clone(),
            run.id.clone(),
            self.config.worker_id.clone(),
            self.config.heartbeat_interval,
        );

        let result = self.executor.execute_run(run).await;

        let _ = stop_tx.send(());
        let _ = hb_handle.await;

        if let Err(err) = result {
            tracing::error!(
                worker_id = %self.config.worker_id,
                run_id = %run.id,
                pipeline_id = %run.pipeline_id,
                error = %err,
                "sync run failed"
            );
        }
    }

    /// Run the worker loop until `shutdown` receives `true` (or its sender drops).
    pub async fn run(self, mut shutdown: watch::Receiver<bool>) -> Result<(), SyncError> {
        if self.config.worker_id.trim().is_empty() {
            return Err(SyncError::Validation(
                "worker_id must not be empty".to_string(),
            ));
        }
        if self.config.poll_interval.is_zero() {
            return Err(SyncError::Validation(
                "poll_interval must be greater than zero".to_string(),
            ));
        }
        if self.config.heartbeat_interval.is_zero() {
            return Err(SyncError::Validation(
                "heartbeat_interval must be greater than zero".to_string(),
            ));
        }
        if self.config.stale_threshold.is_zero() {
            return Err(SyncError::Validation(
                "stale_threshold must be greater than zero".to_string(),
            ));
        }
        let stale_threshold = chrono::Duration::from_std(self.config.stale_threshold)
            .map_err(|e| SyncError::Validation(format!("invalid stale_threshold: {e}")))?;

        if *shutdown.borrow() {
            return Ok(());
        }

        tracing::info!(
            worker_id = %self.config.worker_id,
            poll_interval_ms = self.config.poll_interval.as_millis() as u64,
            heartbeat_interval_ms = self.config.heartbeat_interval.as_millis() as u64,
            stale_threshold_ms = self.config.stale_threshold.as_millis() as u64,
            "sync worker loop started"
        );

        // Immediately recover any runs left behind by a crashed worker (`AC-14`),
        // then keep reaping concurrently even while executing a long sync run.
        reap_stale_once(&*self.store, &self.config.worker_id, stale_threshold).await;
        let (reap_stop_tx, reap_handle) = spawn_reaper(
            self.store.clone(),
            self.config.worker_id.clone(),
            self.config.heartbeat_interval,
            stale_threshold,
        );

        loop {
            if *shutdown.borrow() {
                break;
            }

            let claimed = self
                .store
                .claim_next_queued_run(&self.config.worker_id, &now_rfc3339_millis())
                .await;

            match claimed {
                Ok(Some(run)) => {
                    self.execute_with_heartbeat(&run).await;
                    continue;
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(
                        worker_id = %self.config.worker_id,
                        error = %err,
                        "failed to claim next queued sync run"
                    );
                }
            }

            tokio::select! {
                biased;
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                _ = tokio::time::sleep(self.config.poll_interval) => {}
            }
        }

        let _ = reap_stop_tx.send(());
        let _ = reap_handle.await;

        tracing::info!(worker_id = %self.config.worker_id, "sync worker loop stopped");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use calma_core::{ErrorCode, SecretCipher};
    use calma_store::{
        ConnectorRecord, ConnectorRepo, CursorType, SchemaPolicy, SqliteStore, SyncMode,
        SyncPipeline, SyncRepo, SyncRunStatus, User, UserRepo, UserRole,
    };
    use chrono::{SecondsFormat, Utc};
    use tempfile::TempDir;
    use tokio::sync::watch;

    use super::{spawn_heartbeat, SyncWorker, WorkerConfig};

    fn rfc3339_millis(dt: chrono::DateTime<Utc>) -> String {
        dt.to_rfc3339_opts(SecondsFormat::Millis, true)
    }

    async fn setup_store() -> (TempDir, Arc<SqliteStore>) {
        let dir = TempDir::new().expect("create temp dir");
        let store = SqliteStore::connect(&dir.path().join("calma.db"))
            .await
            .expect("open sqlite store");
        (dir, Arc::new(store))
    }

    async fn seed_pipeline(store: &SqliteStore, last_cursor_value: Option<&str>) -> SyncPipeline {
        let now = rfc3339_millis(Utc::now());
        let user = User {
            id: "u1".to_string(),
            email: "admin@example.com".to_string(),
            name: "Admin".to_string(),
            password_hash: "hash".to_string(),
            role: UserRole::Admin,
            disabled: false,
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        store.create_user(&user).await.expect("create user");

        let pg = ConnectorRecord {
            id: "conn-pg".to_string(),
            name: "pg".to_string(),
            connector_type: "postgres".to_string(),
            host: Some("127.0.0.1".to_string()),
            port: Some(5432),
            database_name: Some("app".to_string()),
            schema_name: Some("public".to_string()),
            username: Some("calma".to_string()),
            password_ciphertext: None,
            password_nonce: None,
            key_id: Some("k1".to_string()),
            tls: false,
            status: "ok".to_string(),
            last_error: None,
            last_tested_at: None,
            created_by: "u1".to_string(),
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        let ch = ConnectorRecord {
            id: "conn-ch".to_string(),
            name: "ch".to_string(),
            connector_type: "clickhouse".to_string(),
            host: Some("127.0.0.1".to_string()),
            port: Some(8123),
            database_name: Some("analytics".to_string()),
            schema_name: None,
            username: Some("default".to_string()),
            password_ciphertext: None,
            password_nonce: None,
            key_id: Some("k1".to_string()),
            tls: false,
            status: "ok".to_string(),
            last_error: None,
            last_tested_at: None,
            created_by: "u1".to_string(),
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        store.create_connector(&pg).await.expect("create pg");
        store.create_connector(&ch).await.expect("create ch");

        let pipeline = SyncPipeline {
            id: "pipe-1".to_string(),
            name: "orders-sync".to_string(),
            source_connector_id: "conn-pg".to_string(),
            source_schema: "public".to_string(),
            source_table: "orders".to_string(),
            target_connector_id: "conn-ch".to_string(),
            target_database: "analytics".to_string(),
            target_table: "orders".to_string(),
            primary_key: vec!["id".to_string()],
            mode: SyncMode::Incremental,
            cursor_column: Some("updated_at".to_string()),
            cursor_type: Some(CursorType::Timestamp),
            last_cursor_value: last_cursor_value.map(str::to_string),
            schema_policy: SchemaPolicy::PauseAndWarn,
            target_schema_snapshot_json: None,
            batch_size: 1000,
            cursor_lookback_seconds: 0,
            cursor_safety_lag_seconds: 0,
            exclude_columns: Vec::new(),
            description: String::new(),
            owner_id: "u1".to_string(),
            created_by: "u1".to_string(),
            created_at: now.clone(),
            updated_at: now,
        };
        store
            .create_sync_pipeline(&pipeline)
            .await
            .expect("create pipeline");
        pipeline
    }

    #[test]
    fn worker_config_defaults_match_spec() {
        let cfg = WorkerConfig::default();
        assert!(!cfg.worker_id.is_empty());
        assert_eq!(cfg.poll_interval, Duration::from_secs(1));
        assert_eq!(cfg.heartbeat_interval, Duration::from_secs(10));
        assert_eq!(cfg.stale_threshold, Duration::from_secs(30));
    }

    #[tokio::test]
    async fn startup_reaps_stale_running_run_preserves_cursor_and_frees_pipeline() {
        let (_dir, store) = setup_store().await;
        let cursor = "2026-12-20T12:34:56.000Z";
        let pipeline = seed_pipeline(&store, Some(cursor)).await;

        let stale_at = rfc3339_millis(Utc::now() - chrono::Duration::seconds(120));
        store
            .enqueue_sync_run(&pipeline.id, "u1", &stale_at)
            .await
            .expect("enqueue stale run");
        let claimed = store
            .claim_next_queued_run("dead-worker", &stale_at)
            .await
            .expect("claim stale run")
            .expect("run present");

        let busy_err = store
            .enqueue_sync_run(&pipeline.id, "u1", &rfc3339_millis(Utc::now()))
            .await
            .expect_err("active run must block duplicate enqueue");
        assert_eq!(busy_err.code, ErrorCode::SyncAlreadyRunning);

        let (tx, rx) = watch::channel(false);
        let cipher = Arc::new(SecretCipher::from_key_bytes([9u8; 32]));
        let worker = SyncWorker::new(
            store.clone(),
            cipher,
            None,
            WorkerConfig {
                worker_id: "recovery-worker".to_string(),
                poll_interval: Duration::from_millis(50),
                heartbeat_interval: Duration::from_millis(100),
                stale_threshold: Duration::from_secs(30),
            },
        );
        let handle = tokio::spawn(worker.run(rx));

        let reaped = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let row = store
                    .get_sync_run(&claimed.id)
                    .await
                    .expect("get run")
                    .expect("run exists");
                if row.status == SyncRunStatus::Failed {
                    break row;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("stale run should be reaped on startup");

        assert_eq!(reaped.status, SyncRunStatus::Failed);
        assert_eq!(reaped.error_summary.as_deref(), Some("WORKER_LOST"));
        assert!(reaped.finished_at.is_some());

        let reloaded = store
            .get_sync_pipeline(&pipeline.id)
            .await
            .expect("get pipeline")
            .expect("pipeline exists");
        assert_eq!(reloaded.last_cursor_value.as_deref(), Some(cursor));

        let _ = tx.send(true);
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("worker exit timeout")
            .expect("worker join")
            .expect("worker ok");

        let next = store
            .enqueue_sync_run(&pipeline.id, "u1", &rfc3339_millis(Utc::now()))
            .await
            .expect("reaped run must release partial unique index");
        assert_eq!(next.run_seq, 2);
        assert_eq!(next.status, SyncRunStatus::Queued);
        store.close().await;
    }

    #[tokio::test]
    async fn heartbeat_refreshes_while_active_and_stops_cleanly_after_completion() {
        let (_dir, store) = setup_store().await;
        let pipeline = seed_pipeline(&store, None).await;
        let now = rfc3339_millis(Utc::now());
        store
            .enqueue_sync_run(&pipeline.id, "u1", &now)
            .await
            .expect("enqueue");
        let claimed = store
            .claim_next_queued_run("hb-worker", &now)
            .await
            .expect("claim")
            .expect("run");
        let initial_hb = claimed.heartbeat_at.clone().expect("initial heartbeat");

        let (stop_tx, hb_handle) = spawn_heartbeat(
            store.clone(),
            claimed.id.clone(),
            "hb-worker".to_string(),
            Duration::from_millis(25),
        );

        tokio::time::sleep(Duration::from_millis(120)).await;
        let active_hb = store
            .get_sync_run(&claimed.id)
            .await
            .expect("get run")
            .expect("exists")
            .heartbeat_at
            .expect("active heartbeat");
        assert!(
            active_hb > initial_hb,
            "expected heartbeat_at to advance while active: initial={initial_hb}, active={active_hb}"
        );

        let _ = stop_tx.send(());
        tokio::time::timeout(Duration::from_secs(1), hb_handle)
            .await
            .expect("heartbeat task must stop promptly")
            .expect("heartbeat join");

        // Keep status as 'running' to prove ticks actually stopped instead of
        // merely failing the `WHERE status = 'running'` predicate.
        let hb_at_stop = store
            .get_sync_run(&claimed.id)
            .await
            .expect("get run")
            .expect("exists")
            .heartbeat_at
            .expect("stopped heartbeat");
        tokio::time::sleep(Duration::from_millis(120)).await;
        let hb_later = store
            .get_sync_run(&claimed.id)
            .await
            .expect("get run")
            .expect("exists")
            .heartbeat_at
            .expect("later heartbeat");
        assert_eq!(hb_later, hb_at_stop, "heartbeat must stop after completion");
        store.close().await;
    }

    #[tokio::test]
    async fn heartbeat_stops_cleanly_when_run_is_no_longer_owned() {
        let (_dir, store) = setup_store().await;
        let pipeline = seed_pipeline(&store, None).await;
        let now = rfc3339_millis(Utc::now());
        store
            .enqueue_sync_run(&pipeline.id, "u1", &now)
            .await
            .expect("enqueue");
        let claimed = store
            .claim_next_queued_run("hb-worker", &now)
            .await
            .expect("claim")
            .expect("run");

        let (_stop_tx, hb_handle) = spawn_heartbeat(
            store.clone(),
            claimed.id.clone(),
            "hb-worker".to_string(),
            Duration::from_millis(25),
        );

        // Simulate reaper finalizing the run while worker heartbeat is active.
        let future = rfc3339_millis(Utc::now() + chrono::Duration::seconds(60));
        let reaped = store
            .reap_stale_runs(&future, &rfc3339_millis(Utc::now()))
            .await
            .expect("reap");
        assert_eq!(reaped, vec![claimed.id.clone()]);

        tokio::time::timeout(Duration::from_secs(1), hb_handle)
            .await
            .expect("heartbeat must stop when heartbeat_sync_run returns Ok(false)")
            .expect("heartbeat join");
        store.close().await;
    }

    #[tokio::test]
    async fn shutdown_signal_stops_polling_and_exits_promptly() {
        let (_dir, store) = setup_store().await;
        let (tx, rx) = watch::channel(false);
        let cipher = Arc::new(SecretCipher::from_key_bytes([9u8; 32]));
        let worker = SyncWorker::new(
            store.clone(),
            cipher,
            None,
            WorkerConfig {
                worker_id: "shutdown-worker".to_string(),
                poll_interval: Duration::from_secs(10),
                heartbeat_interval: Duration::from_secs(10),
                stale_threshold: Duration::from_secs(30),
            },
        );
        let handle = tokio::spawn(worker.run(rx));

        tokio::time::sleep(Duration::from_millis(50)).await;
        tx.send(true).expect("send shutdown");

        let res = tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .expect("worker must exit promptly on shutdown")
            .expect("worker join");
        assert_eq!(res, Ok(()));
        store.close().await;
    }

    #[tokio::test]
    async fn periodic_reaper_reaps_newly_stale_runs_and_stops_cleanly_on_shutdown() {
        let (_dir, store) = setup_store().await;
        let pipeline = seed_pipeline(&store, None).await;
        let (tx, rx) = watch::channel(false);
        let cipher = Arc::new(SecretCipher::from_key_bytes([9u8; 32]));
        let worker = SyncWorker::new(
            store.clone(),
            cipher,
            None,
            WorkerConfig {
                worker_id: "reaper-worker".to_string(),
                // Long poll interval proves reaping runs on the background reaper
                // task rather than relying on the poll loop waking up.
                poll_interval: Duration::from_secs(10),
                heartbeat_interval: Duration::from_millis(25),
                stale_threshold: Duration::from_secs(30),
            },
        );
        let handle = tokio::spawn(worker.run(rx));

        tokio::time::sleep(Duration::from_millis(40)).await;
        let stale_at = rfc3339_millis(Utc::now() - chrono::Duration::seconds(120));
        store
            .enqueue_sync_run(&pipeline.id, "u1", &stale_at)
            .await
            .expect("enqueue first stale run");
        let first = store
            .claim_next_queued_run("dead-worker-1", &stale_at)
            .await
            .expect("claim first stale run")
            .expect("first run present");

        let reaped = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let row = store
                    .get_sync_run(&first.id)
                    .await
                    .expect("get first run")
                    .expect("first run exists");
                if row.status == SyncRunStatus::Failed {
                    break row;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("background reaper must reap stale run periodically");
        assert_eq!(reaped.error_summary.as_deref(), Some("WORKER_LOST"));

        tx.send(true).expect("send shutdown");
        let res = tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .expect("worker and reaper must stop promptly")
            .expect("worker join");
        assert_eq!(res, Ok(()));

        // Seed another stale run after shutdown to prove no orphan reaper ticks remain.
        store
            .enqueue_sync_run(&pipeline.id, "u1", &stale_at)
            .await
            .expect("enqueue second stale run");
        let second = store
            .claim_next_queued_run("dead-worker-2", &stale_at)
            .await
            .expect("claim second stale run")
            .expect("second run present");
        tokio::time::sleep(Duration::from_millis(120)).await;
        let after = store
            .get_sync_run(&second.id)
            .await
            .expect("get second run")
            .expect("second run exists");
        assert_eq!(
            after.status,
            SyncRunStatus::Running,
            "reaper must not keep ticking after SyncWorker::run returns"
        );
        store.close().await;
    }
}
