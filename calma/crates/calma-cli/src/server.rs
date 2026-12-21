//! The runtime of the Calma binary: the HTTP server with its graceful
//! shutdown, the first-run bootstrap and the operational backup
//! (`FR-1`, `FR-3`, `FR-5`, `AC-1`, `AC-2`, `AC-3`, `NFR-11`).

use std::future::IntoFuture;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use axum::Router;
use calma_api::state::{LOGIN_RATE_WINDOW_SECS, MAX_LOGIN_FAILURES};
use calma_api::{build_api_router, hash_bootstrap_token, AppState};
use calma_auth::{hash_password, normalize_email, LoginRateLimiter};
use calma_core::{AppConfig, SecretCipher};
use calma_store::{SqliteStore, User, UserRepo, UserRole};
use rand::{rngs::OsRng, RngCore};
use uuid::Uuid;

use crate::cli::{BootstrapAdminArgs, Role, MIN_PASSWORD_LEN};
use crate::embed;

/// The file name of the SQLite metadata store inside `CALMA_DATA_DIR`.
pub const DB_FILE_NAME: &str = "calma.db";

/// The number of random bytes of a one-time bootstrap token.
const BOOTSTRAP_TOKEN_BYTES: usize = 32;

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
            // The worker role initializes the metadata store but never binds
            // an HTTP port (`FR-1`).
            tracing::info!(
                role = role.as_str(),
                data_dir = %config.data_dir.display(),
                "worker started"
            );
            shutdown.wait().await;
            tracing::info!("worker draining; closing the metadata store");
            store.close().await;
            Ok(())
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

            tracing::info!(
                role = role.as_str(),
                port = config.port,
                data_dir = %config.data_dir.display(),
                "calma is listening"
            );

            serve_with_graceful_shutdown(listener, app, config.shutdown_timeout_secs, shutdown)
                .await?;

            tracing::info!("shutdown complete; closing the metadata store");
            store.close().await;
            Ok(())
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
) -> Result<(), String> {
    // The trigger of the graceful shutdown. It is resolved only when the
    // termination signal arrives, so the server keeps serving until then.
    let (drain_tx, drain_rx) = tokio::sync::oneshot::channel::<()>();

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

    // The server and the termination signal are polled concurrently: while
    // the process waits for the signal, the server must keep accepting
    // connections. Awaiting the signal *before* the server would stall the
    // whole runtime and the server would never answer a request.
    enum Trigger {
        /// The server stopped on its own (an accept error).
        Server(std::io::Result<()>),
        /// A termination signal arrived.
        Signal,
    }

    let trigger = tokio::select! {
        result = &mut server => Trigger::Server(result),
        _ = &mut signal => Trigger::Signal,
    };

    match trigger {
        Trigger::Server(result) => result.map_err(|err| format!("the HTTP server failed: {err}")),
        Trigger::Signal => {
            // The signal arrived: only now does the drain budget start.
            let _ = drain_tx.send(());

            match tokio::time::timeout(Duration::from_secs(shutdown_timeout_secs), &mut server)
                .await
            {
                Ok(result) => result.map_err(|err| format!("the HTTP server failed: {err}")),
                Err(_) => Err(format!(
                    "the graceful shutdown did not finish within {shutdown_timeout_secs} seconds"
                )),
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
