//! The shared, cloneable application state of the Calma API.

use std::sync::Arc;

use calma_auth::LoginRateLimiter;
use calma_core::{AppConfig, SecretCipher};
use calma_scheduler::AlertSender;
use calma_store::SqliteStore;
use sha2::{Digest, Sha256};

/// Maximum number of failed logins per email address **and** per client IP
/// inside the rate-limit window (`FR-4`, `EC-12`).
pub const MAX_LOGIN_FAILURES: usize = 5;

/// The login rate-limit window in seconds (15 minutes, `FR-4`).
pub const LOGIN_RATE_WINDOW_SECS: u64 = 900;

/// Everything a request handler needs.
///
/// The state is `Arc`-backed and therefore cheap to clone into every axum
/// handler (`AppState` is `Clone`).
#[derive(Clone)]
pub struct AppState {
    config: Arc<AppConfig>,
    store: Arc<SqliteStore>,
    cipher: Arc<SecretCipher>,
    alerts: AlertSender,
    rate_limiter: Arc<LoginRateLimiter>,
    /// SHA-256 hex digest of the one-time bootstrap token (`FR-5`).
    ///
    /// `None` means "bootstrap is not available" — the plain token is never
    /// kept in memory beyond the configuration itself.
    bootstrap_token_hash: Option<String>,
    /// In-process lock serializing workspace read-validate-write critical sections.
    workspace_write_lock: Arc<tokio::sync::Mutex<()>>,
}

impl AppState {
    /// Build the shared state.
    pub fn new(
        config: AppConfig,
        store: SqliteStore,
        cipher: SecretCipher,
        rate_limiter: LoginRateLimiter,
        bootstrap_token_hash: Option<String>,
    ) -> Self {
        let cipher = Arc::new(cipher);
        Self {
            alerts: AlertSender::new(cipher.clone(), config.alert_host_allowlist.clone()),
            config: Arc::new(config),
            store: Arc::new(store),
            cipher,
            rate_limiter: Arc::new(rate_limiter),
            bootstrap_token_hash,
            workspace_write_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// The immutable runtime configuration.
    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    /// The metadata store.
    pub fn store(&self) -> &SqliteStore {
        &self.store
    }

    /// The `AES-256-GCM` cipher for connector secrets.
    pub fn cipher(&self) -> &SecretCipher {
        &self.cipher
    }

    /// Encrypts alert destinations and sends their test message.
    pub fn alerts(&self) -> &AlertSender {
        &self.alerts
    }

    /// The login rate limiter.
    pub fn rate_limiter(&self) -> &LoginRateLimiter {
        &self.rate_limiter
    }

    /// The SHA-256 hex digest of the one-time bootstrap token, if any.
    pub fn bootstrap_token_hash(&self) -> Option<&str> {
        self.bootstrap_token_hash.as_deref()
    }

    /// Serialize read-validate-write workspace mutations across VCS commits,
    /// rollbacks, dashboard publish/unpublish, and connector deletion.
    pub(crate) async fn lock_workspace_write(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.workspace_write_lock.lock().await
    }
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("config", &self.config)
            .field("store", &"SqliteStore")
            .field("cipher", &self.cipher)
            .field("rate_limiter", &self.rate_limiter)
            .field("bootstrap_token_hash", &self.bootstrap_token_hash)
            .finish()
    }
}

/// The current UTC time in the house timestamp format (RFC 3339, millis, `Z`).
///
/// The format matches the timestamps written by the store layer
/// (`2026-12-20T00:00:00Z`).
pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Hash a bootstrap token with SHA-256 (lowercase hex).
///
/// The server keeps only this digest; the plain token is compared against it
/// in constant time (`FR-5`).
pub fn hash_bootstrap_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}
