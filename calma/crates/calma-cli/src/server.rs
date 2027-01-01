//! The runtime of the Calma binary: the HTTP server with its graceful
//! shutdown, the first-run bootstrap and the operational backup
//! (`FR-1`, `FR-3`, `FR-5`, `AC-1`, `AC-2`, `AC-3`, `NFR-11`).

use std::future::IntoFuture;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use calma_api::state::{now_rfc3339, LOGIN_RATE_WINDOW_SECS, MAX_LOGIN_FAILURES};
use calma_api::{build_api_router, hash_bootstrap_token, AppState};
use calma_auth::{hash_password, normalize_email, LoginRateLimiter};
use calma_core::{AppConfig, SecretCipher};
use calma_dbt::{DbtWorker, DbtWorkerConfig};
use calma_scheduler::{AlertSender, AlertWorker, Scheduler};
use calma_store::{QueryConsoleRepo, SqliteStore, User, UserRepo, UserRole};
use calma_sync::{SyncWorker, WorkerConfig};
use rand::{rngs::OsRng, RngCore};
use uuid::Uuid;

use crate::cli::{BootstrapAdminArgs, Role, MIN_PASSWORD_LEN};
use crate::embed;

/// The file name of the SQLite metadata store inside `CALMA_DATA_DIR`.
pub const DB_FILE_NAME: &str = "calma.db";

/// The number of random bytes of a one-time bootstrap token.
const BOOTSTRAP_TOKEN_BYTES: usize = 32;

/// How often background pruning sweeps expired query history (`Spec 04 OD-2`).
const QUERY_HISTORY_PRUNE_INTERVAL: Duration = Duration::from_secs(3_600);

/// The address the HTTP server listens on.
const LISTEN_ADDRESS: std::net::Ipv4Addr = std::net::Ipv4Addr::UNSPECIFIED;

/// The termination signal handlers of the process.
///
/// The handlers are installed **before** any work is done, so a `SIGTERM`
/// that arrives during the startup is handled gracefully instead of killing
/// the process with the default disposition (`NFR-11`).
pub struct ShutdownSignal {
    #[cfg(unix)]
    terminate: Option<tokio::signal::unix::Signal>,
}

impl ShutdownSignal {
    /// Install the signal handlers.
    ///
    /// Must be called from inside the tokio runtime.
    pub fn install() -> Self {
        #[cfg(unix)]
        {
            let terminate =
                match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                    Ok(signal) => Some(signal),
                    Err(err) => {
                        tracing::error!(error = %err, "failed to install the SIGTERM handler");
                        None
                    }
                };
            Self { terminate }
        }

        #[cfg(not(unix))]
        {
            Self {}
        }
    }

    /// Wait for `SIGTERM` or `SIGINT`.
    pub async fn wait(mut self) {
        let ctrl_c = async {
            let _ = tokio::signal::ctrl_c().await;
        };

        #[cfg(unix)]
        let terminate = async {
            match self.terminate.as_mut() {
                Some(signal) => {
                    signal.recv().await;
                }
                None => {
                    std::future::pending::<()>().await;
                }
            }
        };

        #[cfg(not(unix))]
        let terminate = std::future::pending::<()>();

        tokio::select! {
            _ = ctrl_c => tracing::info!("received SIGINT, draining"),
            _ = terminate => tracing::info!("received SIGTERM, draining"),
        }
    }
}

type WorkerTask = (
    tokio::sync::watch::Sender<bool>,
    tokio::task::JoinHandle<Result<(), String>>,
);

fn spawn_workers(config: &AppConfig, store: &SqliteStore) -> WorkerTask {
    let (worker_tx, sync_rx) = tokio::sync::watch::channel(false);
    let dbt_rx = worker_tx.subscribe();
    let scheduler_rx = worker_tx.subscribe();
    let alerts_rx = worker_tx.subscribe();
    let mut history_rx = worker_tx.subscribe();
    let history_store = store.clone();
    let scheduler = Scheduler::new(Arc::new(store.clone()));
    let cipher = Arc::new(SecretCipher::from_key_bytes(config.master_key));
    let alert_worker = AlertWorker::new(
        Arc::new(store.clone()),
        AlertSender::new(cipher.clone(), config.alert_host_allowlist.clone()),
    );
    let sync_worker = SyncWorker::new(
        Arc::new(store.clone()),
        Arc::clone(&cipher),
        config.host_allowlist.clone(),
        WorkerConfig::default(),
    );
    let dbt_worker = DbtWorker::new(
        Arc::new(store.clone()),
        config.clone(),
        cipher,
        DbtWorkerConfig::default(),
    );
    let handle = tokio::spawn(async move {
        let sync_fut = async {
            sync_worker
                .run(sync_rx)
                .await
                .map_err(|e| format!("the sync worker failed: {e}"))
        };
        let dbt_fut = async {
            dbt_worker
                .run(dbt_rx)
                .await
                .map_err(|e| format!("the dbt worker failed: {e}"))
        };
        let scheduler_fut = async {
            scheduler.run(scheduler_rx).await;
            Ok(())
        };
        let alerts_fut = async {
            alert_worker.run(alerts_rx).await;
            Ok(())
        };
        let history_prune_fut = async move {
            while !*history_rx.borrow() {
                if let Err(err) = history_store.prune_query_history(&now_rfc3339()).await {
                    tracing::warn!(error = %err, "failed to prune query history");
                }
                tokio::select! {
                    biased;
                    changed = history_rx.changed() => if changed.is_err() { break },
                    _ = tokio::time::sleep(QUERY_HISTORY_PRUNE_INTERVAL) => {}
                }
            }
            Ok(())
        };
        tokio::try_join!(
            sync_fut,
            dbt_fut,
            scheduler_fut,
            alerts_fut,
            history_prune_fut
        )?;
        Ok(())
    });
    (worker_tx, handle)
}

fn map_worker_join(res: Result<Result<(), String>, tokio::task::JoinError>) -> Result<(), String> {
    match res {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => Err(err),
        Err(err) => Err(format!("the background worker task panicked: {err}")),
    }
}

async fn drain_worker_task(
    worker_tx: Option<&tokio::sync::watch::Sender<bool>>,
    worker_handle: Option<&mut tokio::task::JoinHandle<Result<(), String>>>,
    shutdown_timeout_secs: u64,
) -> Result<(), String> {
    if let Some(tx) = worker_tx {
        let _ = tx.send(true);
    }
    let Some(handle) = worker_handle else {
        return Ok(());
    };
    match tokio::time::timeout(Duration::from_secs(shutdown_timeout_secs), &mut *handle).await {
        Ok(join_res) => map_worker_join(join_res),
        Err(_) => {
            handle.abort();
            Err(format!(
                "the graceful shutdown did not finish within {shutdown_timeout_secs} seconds"
            ))
        }
    }
}

/// Run `calma serve`.
///
/// The configuration is validated **before** the HTTP port is bound, so a
/// fail-closed production start never opens a socket (`AC-2`).
pub async fn serve(role: Role, port: Option<u16>, shutdown: ShutdownSignal) -> Result<(), String> {
    let mut config = AppConfig::from_env().map_err(|err| format!("configuration error: {err}"))?;
    if let Some(port) = port {
        config.port = port;
    }

    let store = open_store(&config).await?;

    match role {
        Role::Worker => {
            // The worker role initializes the metadata store and runs the sync,
            // dbt, and scheduler loops without binding an HTTP port (`FR-1`, `FR-19`, `Spec 02 FR-9`).
            let (worker_tx, mut worker_handle) = spawn_workers(&config, &store);

            tracing::info!(
                role = role.as_str(),
                data_dir = %config.data_dir.display(),
                "worker started"
            );

            let signal = shutdown.wait();
            tokio::pin!(signal);

            let result = tokio::select! {
                join_res = &mut worker_handle => map_worker_join(join_res),
                _ = &mut signal => {
                    tracing::info!("worker draining");
                    drain_worker_task(
                        Some(&worker_tx),
                        Some(&mut worker_handle),
                        config.shutdown_timeout_secs,
                    )
                    .await
                }
            };

            tracing::info!("worker draining; closing the metadata store");
            store.close().await;
            result
        }
        Role::All | Role::Api => {
            let bootstrap_token_hash = prepare_bootstrap_token(&config, &store).await?;

            let cipher = SecretCipher::from_key_bytes(config.master_key);
            let rate_limiter = LoginRateLimiter::new(MAX_LOGIN_FAILURES, LOGIN_RATE_WINDOW_SECS);
            let state = AppState::new(
                config.clone(),
                store.clone(),
                cipher,
                rate_limiter,
                bootstrap_token_hash,
            );

            // The API router owns every `/api/...` path (including its JSON
            // `404`); the embedded SPA answers everything else.
            //
            // The fallback is replaced *after* the request-logging middleware
            // was applied, so the SPA traffic is **not** logged by the API
            // middleware: the SPA handler assigns the request id, echoes it
            // to the client and logs it itself (`NFR-6`).
            let app: Router = build_api_router(state).fallback(embed::spa_handler);

            let listener = tokio::net::TcpListener::bind((LISTEN_ADDRESS, config.port))
                .await
                .map_err(|err| format!("failed to bind the HTTP port {}: {err}", config.port))?;

            let worker: Option<WorkerTask> = match role {
                Role::All => Some(spawn_workers(&config, &store)),
                Role::Api => None,
                Role::Worker => unreachable!(),
            };

            tracing::info!(
                role = role.as_str(),
                port = config.port,
                data_dir = %config.data_dir.display(),
                "calma is listening"
            );

            let result = serve_with_graceful_shutdown(
                listener,
                app,
                config.shutdown_timeout_secs,
                shutdown,
                worker,
            )
            .await;

            tracing::info!("shutdown complete; closing the metadata store");
            store.close().await;
            result
        }
    }
}

/// Serve the application until `SIGTERM`/`SIGINT` arrives.
///
/// The server runs **indefinitely**: the shutdown budget
/// (`shutdown_timeout_secs`, 10 s by default) bounds only the *drain* that
/// follows the termination signal, never the uptime (`NFR-11`).
///
/// The exit code of the process is `0` for a graceful shutdown (the drain
/// finished within the budget) and `1` for a drain timeout — an abnormal
/// path that is only reachable **after** a termination signal arrived.
async fn serve_with_graceful_shutdown(
    listener: tokio::net::TcpListener,
    app: Router,
    shutdown_timeout_secs: u64,
    shutdown: ShutdownSignal,
    worker: Option<WorkerTask>,
) -> Result<(), String> {
    // The trigger of the graceful shutdown. It is resolved only when the
    // termination signal arrives, so the server keeps serving until then.
    let (drain_tx, drain_rx) = tokio::sync::oneshot::channel::<()>();
    let (worker_tx, mut worker_handle) = match worker {
        Some((tx, handle)) => (Some(tx), Some(handle)),
        None => (None, None),
    };

    // The `ConnectInfo` is mandatory: without it the per-IP login rate limit
    // would put every client into the `127.0.0.1` bucket (`EC-12`).
    //
    // `axum` returns an `IntoFuture` here, not a `Future`: the server
    // future is polled in place — next to the signal future — and never
    // spawned into its own task.
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let _ = drain_rx.await;
    })
    .into_future();
    tokio::pin!(server);

    let signal = shutdown.wait();
    tokio::pin!(signal);

    // The server, optional worker, and termination signal are polled
    // concurrently: while waiting for the signal, both HTTP serving and sync
    // polling must keep running.
    enum Trigger {
        /// The server stopped on its own (an accept error).
        Server(std::io::Result<()>),
        /// The background worker stopped on its own.
        Worker(Result<Result<(), String>, tokio::task::JoinError>),
        /// A termination signal arrived.
        Signal,
    }

    let trigger = {
        let worker_done = async {
            match worker_handle.as_mut() {
                Some(handle) => handle.await,
                None => std::future::pending().await,
            }
        };
        tokio::pin!(worker_done);

        tokio::select! {
            result = &mut server => Trigger::Server(result),
            result = &mut worker_done => Trigger::Worker(result),
            _ = &mut signal => Trigger::Signal,
        }
    };

    match trigger {
        Trigger::Server(result) => {
            let drain_res = drain_worker_task(
                worker_tx.as_ref(),
                worker_handle.as_mut(),
                shutdown_timeout_secs,
            )
            .await;
            result.map_err(|err| format!("the HTTP server failed: {err}"))?;
            drain_res
        }
        Trigger::Worker(join_res) => {
            let _ = drain_tx.send(());
            let _ =
                tokio::time::timeout(Duration::from_secs(shutdown_timeout_secs), &mut server).await;
            match map_worker_join(join_res) {
                Ok(()) => Err("the sync worker exited unexpectedly".to_string()),
                Err(err) => Err(err),
            }
        }
        Trigger::Signal => {
            // The signal arrived: only now does the shared drain budget start.
            let _ = drain_tx.send(());
            if let Some(tx) = &worker_tx {
                let _ = tx.send(true);
            }

            let drain_res =
                tokio::time::timeout(Duration::from_secs(shutdown_timeout_secs), async {
                    let server_fut = &mut server;
                    let worker_fut = async {
                        match worker_handle.as_mut() {
                            Some(handle) => Some(handle.await),
                            None => None,
                        }
                    };
                    tokio::join!(server_fut, worker_fut)
                })
                .await;

            match drain_res {
                Ok((server_res, worker_res)) => {
                    server_res.map_err(|err| format!("the HTTP server failed: {err}"))?;
                    if let Some(join_res) = worker_res {
                        map_worker_join(join_res)?;
                    }
                    Ok(())
                }
                Err(_) => {
                    if let Some(handle) = &worker_handle {
                        handle.abort();
                    }
                    Err(format!(
                        "the graceful shutdown did not finish within {shutdown_timeout_secs} seconds"
                    ))
                }
            }
        }
    }
}

/// Open the SQLite metadata store of the configured data directory.
async fn open_store(config: &AppConfig) -> Result<SqliteStore, String> {
    let db_path = config.data_dir.join(DB_FILE_NAME);
    SqliteStore::connect(&db_path).await.map_err(|err| {
        format!(
            "failed to open the metadata store '{}': {err}",
            db_path.display()
        )
    })
}

/// Determine the SHA-256 digest of the one-time bootstrap token (`FR-5`).
///
/// * an explicitly configured `CALMA_BOOTSTRAP_TOKEN` is hashed and never
///   printed,
/// * an empty `users` table without a configured token yields a freshly
///   generated token that is printed **once** to stdout,
/// * a populated `users` table disables the bootstrap entirely.
async fn prepare_bootstrap_token(
    config: &AppConfig,
    store: &SqliteStore,
) -> Result<Option<String>, String> {
    if let Some(token) = config.bootstrap_token.as_ref() {
        tracing::info!("using the bootstrap token from CALMA_BOOTSTRAP_TOKEN");
        return Ok(Some(hash_bootstrap_token(token.expose())));
    }

    let users = store
        .list_users(None, 0)
        .await
        .map_err(|err| format!("failed to read the users table: {err}"))?;
    if !users.is_empty() {
        return Ok(None);
    }

    let token = generate_bootstrap_token()?;
    let hash = hash_bootstrap_token(&token);

    // The plain token exists only in this message; the server keeps only its
    // SHA-256 digest.
    println!("calma: first-run bootstrap token (printed once): {token}");

    Ok(Some(hash))
}

/// Generate a random one-time bootstrap token.
///
/// The entropy comes from the operating system CSPRNG; there is deliberately
/// no fallback to a weaker source (`FR-5`).
fn generate_bootstrap_token() -> Result<String, String> {
    let mut bytes = [0u8; BOOTSTRAP_TOKEN_BYTES];
    if let Err(err) = OsRng.try_fill_bytes(&mut bytes) {
        return Err(format!(
            "the operating system random number generator is unavailable: {err}"
        ));
    }
    Ok(hex::encode(bytes))
}

/// Run `calma bootstrap-admin` (`FR-5`, `AC-3`).
///
/// The command refuses to run when the `users` table is not empty: an
/// existing administrator is never overwritten (`AC-3`).
pub async fn bootstrap_admin(args: &BootstrapAdminArgs) -> Result<(), String> {
    let email = normalize_email(&args.email);
    if email.is_empty() {
        return Err("the email address must not be empty".to_string());
    }
    if !email.contains('@') {
        return Err(format!("'{email}' is not a valid email address"));
    }
    if args.password.chars().count() < MIN_PASSWORD_LEN {
        return Err(format!(
            "the password must be at least {MIN_PASSWORD_LEN} characters long"
        ));
    }

    let name = args
        .name
        .as_ref()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| default_display_name(&email));

    let config = AppConfig::from_env().map_err(|err| format!("configuration error: {err}"))?;
    let store = open_store(&config).await?;

    let users = store
        .list_users(None, 0)
        .await
        .map_err(|err| format!("failed to read the users table: {err}"))?;
    if !users.is_empty() {
        return Err(format!(
            "the users table is not empty ({} account(s) already exist); refusing to create \
             another administrator — use the API to manage the existing accounts",
            users.len()
        ));
    }

    // The password is stored as an argon2id hash; the plaintext is never
    // written to the database, a log or an error message (`NFR-1`).
    let password_hash = hash_password(&args.password)
        .map_err(|err| format!("failed to hash the password: {err}"))?;

    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let user = User {
        id: Uuid::new_v4().to_string(),
        email: email.clone(),
        name,
        password_hash,
        role: UserRole::Admin,
        disabled: false,
        created_at: now.clone(),
        updated_at: now,
    };

    store
        .create_user(&user)
        .await
        .map_err(|err| format!("failed to create the administrator: {err}"))?;
    store.close().await;

    println!("calma: administrator '{email}' created");
    Ok(())
}

/// Derive a display name from the email address.
fn default_display_name(email: &str) -> String {
    match email.split_once('@') {
        Some((local, _)) if !local.is_empty() => local.to_string(),
        _ => email.to_string(),
    }
}

/// Run `calma backup --output <path>` (`NFR-11`, `AC-1`).
///
/// The backup is an online `VACUUM INTO` snapshot: it is consistent even
/// while the server writes to the WAL, and it never overwrites an existing
/// file (Review Focus #5).
pub async fn backup(output: &Path) -> Result<(), String> {
    let config = AppConfig::from_env().map_err(|err| format!("configuration error: {err}"))?;
    let db_path = config.data_dir.join(DB_FILE_NAME);
    if !db_path.exists() {
        return Err(format!(
            "the metadata store '{}' does not exist; start Calma before taking a backup",
            db_path.display()
        ));
    }

    let store = open_store(&config).await?;
    let result = store.backup_to(output).await;
    store.close().await;

    result.map_err(|err| match err.code {
        calma_core::ErrorCode::ValidationError => format!("backup refused: {}", err.message),
        _ => format!("backup failed: {}", err.message),
    })?;

    println!("calma: backup written to '{}'", output.display());
    Ok(())
}
