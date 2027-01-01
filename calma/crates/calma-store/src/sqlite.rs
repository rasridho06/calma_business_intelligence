//! SQLite (WAL) implementation of the repository traits.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use calma_core::{ApiError, ErrorCode};
use serde_json::json;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, Sqlite, SqlitePool};

use crate::history::{self, Tx};
use crate::models::{
    compute_tree_content_hash, AssetBlobRecord, AssetChangeHistoryRow, AssetChangeSummary,
    AssetKind, AuditEvent, ChangeAction, ConnectorRecord, ContractCheckRunRecord,
    ContractTargetType, ContractViolationRecord, CursorType, DbtCommand, DbtNodeColumnRecord,
    DbtNodeRecord, DbtProjectRecord, DbtProjectSummary, DbtResourceType, DbtRunCompletion,
    DbtRunNodeResultRecord, DbtRunRecord, DbtRunStatus, DbtSourceMode, DiscoveredColumn,
    DiscoveredTable, MaterializedAssetRow, NewDbtRun, NewWorkspaceCommit,
    PublishedDashboardSummary, RunKind, SchemaPolicy, Session, SyncMode, SyncPipeline, SyncRun,
    SyncRunCompletion, SyncRunStatus, TreeEntry, User, UserRole, WorkspaceCommitRecord,
};
use crate::schedule;
use crate::traits::{
    AuditRepo, ConnectorRepo, ContractRepo, DashboardReadRepo, DbtRepo, SessionRepo, SyncRepo,
    UserRepo, WorkspaceRepo,
};

/// Busy timeout applied to every connection (`FR-2`, `EC-8`).
const BUSY_TIMEOUT: Duration = Duration::from_millis(5000);

/// Maximum number of pooled connections.
const MAX_CONNECTIONS: u32 = 5;

/// Maps a `sqlx` error onto the Calma error envelope.
pub(crate) fn db_error(err: sqlx::Error) -> ApiError {
    match &err {
        sqlx::Error::RowNotFound => ApiError::new(404, ErrorCode::NotFound, "record not found"),
        sqlx::Error::Database(db) if db.is_unique_violation() => {
            ApiError::new(409, ErrorCode::Conflict, "record already exists")
        }
        sqlx::Error::Database(db) if db.is_foreign_key_violation() => {
            ApiError::new(409, ErrorCode::Conflict, "referenced record does not exist")
        }
        // A SQLite CHECK violation (e.g. `role IN (...)`, `type IN (...)`) means
        // the caller supplied a value outside the allowed domain, so it is a
        // validation error rather than an upstream failure.
        sqlx::Error::Database(db) if db.is_check_violation() => ApiError::new(
            400,
            ErrorCode::ValidationError,
            format!("constraint violation: {err}"),
        ),
        _ => ApiError::new(
            500,
            ErrorCode::UpstreamError,
            format!("database error: {err}"),
        ),
    }
}

/// Creates a directory (and its missing parents) with restrictive permissions
/// (`0o700` on Unix) so backups are not world-readable.
fn create_private_dir_all(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(path)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path)
    }
}

/// The SQLite WAL metadata store (`FR-2`).
#[derive(Debug, Clone)]
pub struct SqliteStore {
    pool: SqlitePool,
}

impl SqliteStore {
    /// Starts a transaction that holds the write lock from the beginning, so
    /// what it reads cannot change before it writes.
    pub(crate) async fn begin_write(&self) -> Result<Tx<'static>, ApiError> {
        self.pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)
    }

    /// Opens (creating it if needed) the SQLite database at `db_path` and runs
    /// the embedded migrations.
    pub async fn connect(db_path: &Path) -> Result<Self, ApiError> {
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                std::fs::create_dir_all(parent).map_err(|err| {
                    ApiError::new(
                        500,
                        ErrorCode::UpstreamError,
                        format!("failed to create database directory: {err}"),
                    )
                })?;
            }
        }

        let options = SqliteConnectOptions::new()
            .filename(db_path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .foreign_keys(true)
            .busy_timeout(BUSY_TIMEOUT);

        let pool = SqlitePoolOptions::new()
            .max_connections(MAX_CONNECTIONS)
            .connect_with(options)
            .await
            .map_err(db_error)?;

        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .map_err(|err| {
                ApiError::new(
                    500,
                    ErrorCode::SchemaDrift,
                    format!("database migration failed: {err}"),
                )
            })?;

        Ok(Self { pool })
    }

    /// The underlying connection pool.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Health probe used by `GET /api/v1/health` (`NFR-6`).
    pub async fn ping(&self) -> Result<(), ApiError> {
        sqlx::query_scalar::<_, i64>("SELECT 1")
            .fetch_one(&self.pool)
            .await
            .map(|_| ())
            .map_err(db_error)
    }

    /// Creates an online backup of the database via `VACUUM INTO` (`NFR-11`).
    ///
    /// The target must not exist: an existing file is never overwritten
    /// (Review Focus #5). The parent directory is created when missing.
    pub async fn backup_to(&self, output: &Path) -> Result<(), ApiError> {
        if output.exists() {
            return Err(ApiError::new(
                400,
                ErrorCode::ValidationError,
                format!("backup target already exists: {}", output.display()),
            ));
        }

        if let Some(parent) = output.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                create_private_dir_all(parent).map_err(|err| {
                    ApiError::new(
                        500,
                        ErrorCode::UpstreamError,
                        format!("failed to create backup directory: {err}"),
                    )
                })?;
            }
        }

        let target = output.to_string_lossy().to_string();
        sqlx::query("VACUUM INTO ?")
            .bind(target)
            .execute(&self.pool)
            .await
            .map_err(db_error)?;

        Ok(())
    }

    /// Closes the pool cleanly on shutdown (`FR-1`).
    pub async fn close(&self) {
        self.pool.close().await;
    }
}

fn user_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<User, sqlx::Error> {
    let role: String = row.try_get("role")?;
    Ok(User {
        id: row.try_get("id")?,
        email: row.try_get("email")?,
        name: row.try_get("name")?,
        password_hash: row.try_get("password_hash")?,
        role: role.parse::<UserRole>().map_err(|err: ApiError| {
            sqlx::Error::Decode(Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                err.message,
            )))
        })?,
        disabled: row.try_get("disabled")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn session_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<Session, sqlx::Error> {
    Ok(Session {
        id: row.try_get("id")?,
        user_id: row.try_get("user_id")?,
        expires_at: row.try_get("expires_at")?,
        created_at: row.try_get("created_at")?,
    })
}

fn audit_event_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<AuditEvent, sqlx::Error> {
    Ok(AuditEvent {
        id: row.try_get("id")?,
        actor_id: row.try_get("actor_id")?,
        action: row.try_get("action")?,
        target_type: row.try_get("target_type")?,
        target_id: row.try_get("target_id")?,
        details_json: row.try_get("details_json")?,
        created_at: row.try_get("created_at")?,
    })
}

/// Reads an object that is not deleted. Works on the pool and in a transaction.
async fn live_connector<'e>(
    db: impl sqlx::Executor<'e, Database = Sqlite>,
    id: &str,
) -> Result<Option<ConnectorRecord>, ApiError> {
    let row = sqlx::query("SELECT * FROM connectors WHERE id = ? AND deleted_at IS NULL")
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(db_error)?;
    row.map(|row| connector_from_row(&row).map_err(db_error))
        .transpose()
}

async fn live_pipeline<'e>(
    db: impl sqlx::Executor<'e, Database = Sqlite>,
    id: &str,
) -> Result<Option<SyncPipeline>, ApiError> {
    let row = sqlx::query("SELECT * FROM sync_pipelines WHERE id = ? AND deleted_at IS NULL")
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(db_error)?;
    row.map(|row| sync_pipeline_from_row(&row).map_err(db_error))
        .transpose()
}

pub(crate) async fn live_project<'e>(
    db: impl sqlx::Executor<'e, Database = Sqlite>,
    id: &str,
) -> Result<Option<DbtProjectRecord>, ApiError> {
    let row = sqlx::query("SELECT * FROM dbt_projects WHERE id = ? AND deleted_at IS NULL")
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(db_error)?;
    row.as_ref().map(dbt_project_from_row).transpose()
}

fn connector_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<ConnectorRecord, sqlx::Error> {
    Ok(ConnectorRecord {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        connector_type: row.try_get("type")?,
        host: row.try_get("host")?,
        port: row.try_get("port")?,
        database_name: row.try_get("database_name")?,
        schema_name: row.try_get("schema_name")?,
        username: row.try_get("username")?,
        password_ciphertext: row.try_get("password_ciphertext")?,
        password_nonce: row.try_get("password_nonce")?,
        key_id: row.try_get("key_id")?,
        tls: row.try_get("tls")?,
        status: row.try_get("status")?,
        last_error: row.try_get("last_error")?,
        last_tested_at: row.try_get("last_tested_at")?,
        created_by: row.try_get("created_by")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

/// `(models_succeeded, models_failed, tests_passed, tests_failed)`. Unit tests
/// count as tests; hook `operation`s count as neither.
fn tally_run_node_results(results: &[DbtRunNodeResultRecord]) -> (i64, i64, i64, i64) {
    let (mut ok, mut failed, mut tests_ok, mut tests_failed) = (0, 0, 0, 0);
    for res in results {
        let status = res.status.to_ascii_lowercase();
        match res.resource_type.as_str() {
            "operation" => {}
            "test" | "unit_test" => match status.as_str() {
                "pass" | "success" | "warn" => tests_ok += 1,
                "fail" | "error" => tests_failed += 1,
                _ => {}
            },
            _ => match status.as_str() {
                "success" | "pass" => ok += 1,
                "error" | "fail" => failed += 1,
                _ => {}
            },
        }
    }
    (ok, failed, tests_ok, tests_failed)
}

#[async_trait]
impl UserRepo for SqliteStore {
    async fn create_user(&self, user: &User) -> Result<(), ApiError> {
        sqlx::query(
            "INSERT INTO users (id, email, name, password_hash, role, disabled, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&user.id)
        .bind(&user.email)
        .bind(&user.name)
        .bind(&user.password_hash)
        .bind(user.role.as_str())
        .bind(user.disabled)
        .bind(&user.created_at)
        .bind(&user.updated_at)
        .execute(&self.pool)
        .await
        .map_err(db_error)?;

        Ok(())
    }

    async fn get_user_by_id(&self, id: &str) -> Result<Option<User>, ApiError> {
        let row = sqlx::query(
            "SELECT id, email, name, password_hash, role, disabled, created_at, updated_at
             FROM users WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db_error)?;

        row.map(|row| user_from_row(&row).map_err(db_error))
            .transpose()
    }

    async fn get_user_by_email(&self, email: &str) -> Result<Option<User>, ApiError> {
        let row = sqlx::query(
            "SELECT id, email, name, password_hash, role, disabled, created_at, updated_at
             FROM users WHERE email = ?",
        )
        .bind(email)
        .fetch_optional(&self.pool)
        .await
        .map_err(db_error)?;

        row.map(|row| user_from_row(&row).map_err(db_error))
            .transpose()
    }

    async fn list_users(&self, limit: Option<i64>, offset: i64) -> Result<Vec<User>, ApiError> {
        let mut builder = sqlx::query_builder::QueryBuilder::<Sqlite>::new(
            "SELECT id, email, name, password_hash, role, disabled, created_at, updated_at
             FROM users ORDER BY created_at, id",
        );

        if let Some(limit) = limit {
            builder.push(" LIMIT ").push_bind(limit);
        } else if offset > 0 {
            // SQLite needs a `LIMIT` before an `OFFSET`; `-1` means "no limit".
            builder.push(" LIMIT -1");
        }
        if offset > 0 {
            builder.push(" OFFSET ").push_bind(offset);
        }

        let rows = builder
            .build()
            .fetch_all(&self.pool)
            .await
            .map_err(db_error)?;

        rows.iter()
            .map(|row| user_from_row(row).map_err(db_error))
            .collect()
    }

    async fn update_user(&self, user: &User) -> Result<(), ApiError> {
        let result = sqlx::query(
            "UPDATE users
             SET email = ?, name = ?, password_hash = ?, role = ?, disabled = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(&user.email)
        .bind(&user.name)
        .bind(&user.password_hash)
        .bind(user.role.as_str())
        .bind(user.disabled)
        .bind(&user.updated_at)
        .bind(&user.id)
        .execute(&self.pool)
        .await
        .map_err(db_error)?;

        if result.rows_affected() == 0 {
            return Err(ApiError::new(
                404,
                ErrorCode::NotFound,
                format!("user not found: {}", user.id),
            ));
        }

        Ok(())
    }

    async fn delete_user(&self, id: &str) -> Result<bool, ApiError> {
        let result = sqlx::query("DELETE FROM users WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(db_error)?;

        Ok(result.rows_affected() > 0)
    }
}

#[async_trait]
impl SessionRepo for SqliteStore {
    async fn create_session(&self, session: &Session) -> Result<(), ApiError> {
        sqlx::query(
            "INSERT INTO sessions (id, user_id, expires_at, created_at) VALUES (?, ?, ?, ?)",
        )
        .bind(&session.id)
        .bind(&session.user_id)
        .bind(&session.expires_at)
        .bind(&session.created_at)
        .execute(&self.pool)
        .await
        .map_err(db_error)?;

        Ok(())
    }

    async fn get_session(&self, id: &str) -> Result<Option<Session>, ApiError> {
        let row =
            sqlx::query("SELECT id, user_id, expires_at, created_at FROM sessions WHERE id = ?")
                .bind(id)
                .fetch_optional(&self.pool)
                .await
                .map_err(db_error)?;

        row.map(|row| session_from_row(&row).map_err(db_error))
            .transpose()
    }

    async fn delete_session(&self, id: &str) -> Result<bool, ApiError> {
        let result = sqlx::query("DELETE FROM sessions WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(db_error)?;

        Ok(result.rows_affected() > 0)
    }

    async fn revoke_user_sessions(&self, user_id: &str) -> Result<u64, ApiError> {
        let result = sqlx::query("DELETE FROM sessions WHERE user_id = ?")
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map_err(db_error)?;

        Ok(result.rows_affected())
    }
}

#[async_trait]
impl AuditRepo for SqliteStore {
    async fn insert_audit_event(&self, event: &AuditEvent) -> Result<(), ApiError> {
        sqlx::query(
            "INSERT INTO audit_events
                 (id, actor_id, action, target_type, target_id, details_json, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&event.id)
        .bind(&event.actor_id)
        .bind(&event.action)
        .bind(&event.target_type)
        .bind(&event.target_id)
        .bind(&event.details_json)
        .bind(&event.created_at)
        .execute(&self.pool)
        .await
        .map_err(db_error)?;

        Ok(())
    }

    async fn list_audit_events(&self, limit: Option<i64>) -> Result<Vec<AuditEvent>, ApiError> {
        let rows = match limit {
            Some(limit) => sqlx::query(
                "SELECT id, actor_id, action, target_type, target_id, details_json, created_at
                     FROM audit_events ORDER BY created_at DESC, id DESC LIMIT ?",
            )
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .map_err(db_error)?,
            None => sqlx::query(
                "SELECT id, actor_id, action, target_type, target_id, details_json, created_at
                     FROM audit_events ORDER BY created_at DESC, id DESC",
            )
            .fetch_all(&self.pool)
            .await
            .map_err(db_error)?,
        };

        rows.iter()
            .map(|row| audit_event_from_row(row).map_err(db_error))
            .collect()
    }
}

#[async_trait]
impl ConnectorRepo for SqliteStore {
    async fn create_connector(&self, connector: &ConnectorRecord) -> Result<(), ApiError> {
        let mut tx = self.begin_write().await?;
        sqlx::query(
            "INSERT INTO connectors (
                 id, name, type, host, port, database_name, schema_name, username,
                 password_ciphertext, password_nonce, key_id, tls, status, last_error,
                 last_tested_at, created_by, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&connector.id)
        .bind(&connector.name)
        .bind(&connector.connector_type)
        .bind(&connector.host)
        .bind(connector.port)
        .bind(&connector.database_name)
        .bind(&connector.schema_name)
        .bind(&connector.username)
        .bind(&connector.password_ciphertext)
        .bind(&connector.password_nonce)
        .bind(&connector.key_id)
        .bind(connector.tls)
        .bind(&connector.status)
        .bind(&connector.last_error)
        .bind(&connector.last_tested_at)
        .bind(&connector.created_by)
        .bind(&connector.created_at)
        .bind(&connector.updated_at)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        history::record(
            &mut tx,
            &connector.created_by,
            "connector.create",
            "connector",
            &connector.id,
            history::full(history::connector_definition(connector)),
        )
        .await?;
        tx.commit().await.map_err(db_error)
    }

    async fn get_connector(&self, id: &str) -> Result<Option<ConnectorRecord>, ApiError> {
        live_connector(&self.pool, id).await
    }

    async fn list_connectors(&self) -> Result<Vec<ConnectorRecord>, ApiError> {
        let rows = sqlx::query(
            "SELECT * FROM connectors WHERE deleted_at IS NULL ORDER BY created_at, id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;

        rows.iter()
            .map(|row| connector_from_row(row).map_err(db_error))
            .collect()
    }

    async fn update_connector(
        &self,
        connector: &ConnectorRecord,
        actor_id: &str,
    ) -> Result<(), ApiError> {
        let mut tx = self.begin_write().await?;
        let Some(before) = live_connector(&mut *tx, &connector.id).await? else {
            return Err(connector_not_found(&connector.id));
        };

        sqlx::query(
            "UPDATE connectors
             SET name = ?, type = ?, host = ?, port = ?, database_name = ?, schema_name = ?,
                 username = ?, password_ciphertext = ?, password_nonce = ?, key_id = ?, tls = ?,
                 updated_at = ?
             WHERE id = ? AND deleted_at IS NULL",
        )
        .bind(&connector.name)
        .bind(&connector.connector_type)
        .bind(&connector.host)
        .bind(connector.port)
        .bind(&connector.database_name)
        .bind(&connector.schema_name)
        .bind(&connector.username)
        .bind(&connector.password_ciphertext)
        .bind(&connector.password_nonce)
        .bind(&connector.key_id)
        .bind(connector.tls)
        .bind(&connector.updated_at)
        .bind(&connector.id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        let changes = history::changes(
            &history::connector_definition(&before),
            &history::connector_definition(connector),
        );
        let password_changed = before.password_ciphertext != connector.password_ciphertext;
        if !changes.is_empty() || password_changed {
            history::record(
                &mut tx,
                actor_id,
                "connector.update",
                "connector",
                &connector.id,
                json!({
                    "name": connector.name,
                    "changes": changes,
                    "passwordChanged": password_changed,
                }),
            )
            .await?;
        }
        tx.commit().await.map_err(db_error)
    }

    async fn set_connector_status(
        &self,
        id: &str,
        last_error: Option<&str>,
        tested_at: &str,
    ) -> Result<(), ApiError> {
        let result = sqlx::query(
            "UPDATE connectors
             SET status = ?, last_error = ?, last_tested_at = ?, updated_at = ?
             WHERE id = ? AND deleted_at IS NULL",
        )
        .bind(if last_error.is_some() {
            "error"
        } else {
            "connected"
        })
        .bind(last_error)
        .bind(tested_at)
        .bind(tested_at)
        .bind(id)
        .execute(&self.pool)
        .await
        .map_err(db_error)?;
        if result.rows_affected() == 0 {
            return Err(connector_not_found(id));
        }
        Ok(())
    }

    async fn delete_connector(&self, id: &str, actor_id: &str) -> Result<bool, ApiError> {
        let mut tx = self.begin_write().await?;
        let Some(connector) = live_connector(&mut *tx, id).await? else {
            return Ok(false);
        };

        // The row stays, so the foreign keys no longer protect live references.
        let used: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sync_pipelines
                           WHERE (source_connector_id = ?1 OR target_connector_id = ?1)
                             AND deleted_at IS NULL)
                 OR EXISTS(SELECT 1 FROM dbt_projects
                           WHERE target_connector_id = ?1 AND deleted_at IS NULL)
                 OR EXISTS(SELECT 1 FROM datasets WHERE connector_id = ?1)",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db_error)?;
        if used {
            return Err(ApiError::new(
                409,
                ErrorCode::Conflict,
                "connector is still referenced by sync pipelines, datasets, or dbt projects",
            ));
        }

        sqlx::query("DELETE FROM data_source_tables WHERE connector_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        // Connectors are soft-deleted, so SQLite's ON DELETE SET NULL never fires.
        // Keep history and saved queries marked as having no connector (`Spec 04 FR-19`).
        sqlx::query("UPDATE query_history SET connector_id = NULL WHERE connector_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        sqlx::query("UPDATE saved_queries SET connector_id = NULL WHERE connector_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        sqlx::query(
            "UPDATE connectors
             SET password_ciphertext = NULL, password_nonce = NULL, key_id = NULL
             WHERE id = ?",
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
        history::mark_deleted(&mut tx, "connectors", id).await?;
        history::record(
            &mut tx,
            actor_id,
            "connector.delete",
            "connector",
            id,
            history::full(history::connector_definition(&connector)),
        )
        .await?;
        tx.commit().await.map_err(db_error)?;
        Ok(true)
    }

    async fn register_uploaded_table(
        &self,
        table: &DiscoveredTable,
        actor_id: &str,
    ) -> Result<Option<String>, ApiError> {
        let mut tx = self.begin_write().await?;
        let Some(connector) = live_connector(&mut *tx, &table.connector_id).await? else {
            return Err(connector_not_found(&table.connector_id));
        };

        let replaced: Option<(Option<String>, Option<i64>)> = sqlx::query_as(
            "DELETE FROM data_source_tables
             WHERE connector_id = ? AND schema_name = ? AND name = ?
             RETURNING file_path, row_count",
        )
        .bind(&table.connector_id)
        .bind(&table.schema_name)
        .bind(&table.name)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_error)?;
        let (old_path, old_rows) = replaced.unwrap_or_default();
        insert_discovered_table(&mut tx, &table.connector_id, table).await?;

        sqlx::query(
            "UPDATE connectors
             SET status = 'connected', last_error = NULL, last_tested_at = ?1, updated_at = ?1
             WHERE id = ?2",
        )
        .bind(&table.updated_at)
        .bind(&table.connector_id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        history::record(
            &mut tx,
            actor_id,
            "connector.upload",
            "connector",
            &table.connector_id,
            json!({
                "name": connector.name,
                "tableName": table.name,
                "rowCount": table.row_count,
                "changes": [history::change(
                    format!("{}.{}.rowCount", table.schema_name, table.name),
                    json!(old_rows),
                    json!(table.row_count),
                )],
            }),
        )
        .await?;
        tx.commit().await.map_err(db_error)?;
        Ok(old_path)
    }

    async fn replace_discovered_tables(
        &self,
        connector_id: &str,
        tables: &[DiscoveredTable],
    ) -> Result<(), ApiError> {
        let mut transaction = self.begin_write().await?;
        history::ensure_connector_live(&mut transaction, connector_id).await?;

        sqlx::query("DELETE FROM data_source_tables WHERE connector_id = ?")
            .bind(connector_id)
            .execute(&mut *transaction)
            .await
            .map_err(db_error)?;

        for table in tables {
            insert_discovered_table(&mut transaction, connector_id, table).await?;
        }

        transaction.commit().await.map_err(db_error)
    }

    async fn list_discovered_tables(
        &self,
        connector_id: &str,
    ) -> Result<Vec<DiscoveredTable>, ApiError> {
        let rows = sqlx::query(
            "SELECT id, connector_id, schema_name, name, table_type, file_path,
                    is_queryable, row_count, columns_json, updated_at
             FROM data_source_tables
             WHERE connector_id = ?
             ORDER BY schema_name, name",
        )
        .bind(connector_id)
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;

        rows.iter()
            .map(|row| discovered_table_from_row(row).map_err(db_error))
            .collect()
    }

    async fn set_table_queryable(
        &self,
        connector_id: &str,
        table_id: &str,
        is_queryable: bool,
        actor_id: &str,
    ) -> Result<bool, ApiError> {
        let mut tx = self.begin_write().await?;
        let table: Option<(String, String, bool)> = sqlx::query_as(
            "SELECT c.name, t.schema_name || '.' || t.name, t.is_queryable
             FROM data_source_tables t
             JOIN connectors c ON c.id = t.connector_id AND c.deleted_at IS NULL
             WHERE t.id = ? AND t.connector_id = ?",
        )
        .bind(table_id)
        .bind(connector_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_error)?;
        let Some((connector_name, table_name, before)) = table else {
            return Ok(false);
        };
        if before == is_queryable {
            return Ok(true);
        }

        sqlx::query("UPDATE data_source_tables SET is_queryable = ? WHERE id = ?")
            .bind(is_queryable)
            .bind(table_id)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        history::record(
            &mut tx,
            actor_id,
            "connector.table.toggle",
            "data_source_table",
            table_id,
            json!({
                "name": connector_name,
                "connectorId": connector_id,
                "isQueryable": is_queryable,
                "changes": [history::change(
                    format!("{table_name}.isQueryable"),
                    json!(before),
                    json!(is_queryable),
                )],
            }),
        )
        .await?;
        tx.commit().await.map_err(db_error)?;
        Ok(true)
    }
}

fn connector_not_found(id: &str) -> ApiError {
    ApiError::new(
        404,
        ErrorCode::NotFound,
        format!("connector not found: {id}"),
    )
}

async fn insert_discovered_table(
    tx: &mut Tx<'_>,
    connector_id: &str,
    table: &DiscoveredTable,
) -> Result<(), ApiError> {
    let columns_json = serde_json::to_string(&table.columns).map_err(|err| {
        ApiError::new(
            500,
            ErrorCode::InternalError,
            format!("the discovered columns could not be serialized: {err}"),
        )
    })?;

    sqlx::query(
        "INSERT INTO data_source_tables (
             id, connector_id, schema_name, name, table_type, file_path,
             is_queryable, row_count, columns_json, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&table.id)
    .bind(connector_id)
    .bind(&table.schema_name)
    .bind(&table.name)
    .bind(&table.table_type)
    .bind(&table.file_path)
    .bind(table.is_queryable)
    .bind(table.row_count)
    .bind(columns_json)
    .bind(&table.updated_at)
    .execute(&mut **tx)
    .await
    .map_err(db_error)?;
    Ok(())
}

/// Reads a `data_source_tables` row into its model.
fn discovered_table_from_row(
    row: &sqlx::sqlite::SqliteRow,
) -> Result<DiscoveredTable, sqlx::Error> {
    let columns_json: String = row.try_get("columns_json")?;
    let columns: Vec<DiscoveredColumn> =
        serde_json::from_str(&columns_json).map_err(|err| sqlx::Error::Decode(Box::new(err)))?;

    Ok(DiscoveredTable {
        id: row.try_get("id")?,
        connector_id: row.try_get("connector_id")?,
        schema_name: row.try_get("schema_name")?,
        name: row.try_get("name")?,
        table_type: row.try_get("table_type")?,
        file_path: row.try_get("file_path")?,
        is_queryable: row.try_get("is_queryable")?,
        row_count: row.try_get("row_count")?,
        columns,
        updated_at: row.try_get("updated_at")?,
    })
}

#[async_trait]
impl DashboardReadRepo for SqliteStore {
    async fn list_published_dashboards(&self) -> Result<Vec<PublishedDashboardSummary>, ApiError> {
        let rows = sqlx::query(
            "SELECT d.id,
                    COALESCE(json_extract(b.canonical_json, '$.title'), d.name) AS name,
                    d.published_commit_id,
                    d.updated_at
             FROM dashboards d
             LEFT JOIN commit_tree_entries cte
               ON cte.commit_id = d.published_commit_id
              AND cte.asset_type = 'dashboard'
              AND cte.asset_id = d.id
             LEFT JOIN asset_blobs b
               ON b.hash = cte.blob_hash
             WHERE d.published_commit_id IS NOT NULL
             ORDER BY d.updated_at DESC, d.id DESC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;

        rows.iter()
            .map(|row| {
                Ok(PublishedDashboardSummary {
                    id: row.try_get("id")?,
                    name: row.try_get("name")?,
                    published_commit_id: row.try_get("published_commit_id")?,
                    updated_at: row.try_get("updated_at")?,
                })
            })
            .collect::<Result<Vec<PublishedDashboardSummary>, sqlx::Error>>()
            .map_err(db_error)
    }
}

fn decode_api_err(err: ApiError) -> sqlx::Error {
    sqlx::Error::Decode(Box::new(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        err.message,
    )))
}

fn encode_string_list(values: &[String], field: &str) -> Result<String, ApiError> {
    serde_json::to_string(values).map_err(|err| {
        ApiError::new(
            500,
            ErrorCode::InternalError,
            format!("failed to serialize {field}: {err}"),
        )
    })
}

fn sync_pipeline_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<SyncPipeline, sqlx::Error> {
    let primary_key_json: String = row.try_get("primary_key_json")?;
    let exclude_columns_json: String = row.try_get("exclude_columns_json")?;
    let mode: String = row.try_get("mode")?;
    let cursor_type: Option<String> = row.try_get("cursor_type")?;
    let schema_policy: String = row.try_get("schema_policy")?;

    Ok(SyncPipeline {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        source_connector_id: row.try_get("source_connector_id")?,
        source_schema: row.try_get("source_schema")?,
        source_table: row.try_get("source_table")?,
        target_connector_id: row.try_get("target_connector_id")?,
        target_database: row.try_get("target_database")?,
        target_table: row.try_get("target_table")?,
        primary_key: serde_json::from_str(&primary_key_json)
            .map_err(|err| sqlx::Error::Decode(Box::new(err)))?,
        mode: mode.parse::<SyncMode>().map_err(decode_api_err)?,
        cursor_column: row.try_get("cursor_column")?,
        cursor_type: cursor_type
            .map(|value| value.parse::<CursorType>().map_err(decode_api_err))
            .transpose()?,
        last_cursor_value: row.try_get("last_cursor_value")?,
        schema_policy: schema_policy
            .parse::<SchemaPolicy>()
            .map_err(decode_api_err)?,
        target_schema_snapshot_json: row.try_get("target_schema_snapshot_json")?,
        batch_size: row.try_get("batch_size")?,
        cursor_lookback_seconds: row.try_get("cursor_lookback_seconds")?,
        cursor_safety_lag_seconds: row.try_get("cursor_safety_lag_seconds")?,
        exclude_columns: serde_json::from_str(&exclude_columns_json)
            .map_err(|err| sqlx::Error::Decode(Box::new(err)))?,
        description: row.try_get("description")?,
        owner_id: row.try_get("owner_id")?,
        created_by: row.try_get("created_by")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn sync_run_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<SyncRun, sqlx::Error> {
    let status: String = row.try_get("status")?;
    Ok(SyncRun {
        id: row.try_get("id")?,
        pipeline_id: row.try_get("pipeline_id")?,
        run_seq: row.try_get("run_seq")?,
        status: status.parse::<SyncRunStatus>().map_err(decode_api_err)?,
        rows_read: row.try_get("rows_read")?,
        rows_written: row.try_get("rows_written")?,
        bytes_written: row.try_get("bytes_written")?,
        rows_skipped_null_cursor: row.try_get("rows_skipped_null_cursor")?,
        worker_id: row.try_get("worker_id")?,
        heartbeat_at: row.try_get("heartbeat_at")?,
        cursor_before: row.try_get("cursor_before")?,
        cursor_after: row.try_get("cursor_after")?,
        error_summary: row.try_get("error_summary")?,
        triggered_by: row.try_get("triggered_by")?,
        started_at: row.try_get("started_at")?,
        finished_at: row.try_get("finished_at")?,
        created_at: row.try_get("created_at")?,
    })
}

/// Queues a sync run. `fire` is the schedule fire and the attempt that ask for it.
pub(crate) async fn insert_sync_run(
    tx: &mut Tx<'_>,
    pipeline_id: &str,
    triggered_by: &str,
    now: &str,
    fire: Option<(&str, i64)>,
) -> Result<SyncRun, ApiError> {
    let Some(pipeline) = live_pipeline(&mut **tx, pipeline_id).await? else {
        return Err(ApiError::new(
            404,
            ErrorCode::NotFound,
            format!("sync pipeline not found: {pipeline_id}"),
        ));
    };
    let settings = history::pipeline_definition(tx, &pipeline).await?;
    let definition_json = history::run_definition(
        tx,
        Some(&pipeline.source_connector_id),
        &pipeline.target_connector_id,
        settings,
    )
    .await?;

    let next_seq: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(run_seq), 0) + 1 FROM sync_runs WHERE pipeline_id = ?",
    )
    .bind(pipeline_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(db_error)?;

    let run_id = uuid::Uuid::new_v4().to_string();
    let row = sqlx::query(
        "INSERT INTO sync_runs (
             id, pipeline_id, run_seq, status, rows_read, rows_written, bytes_written,
             rows_skipped_null_cursor, worker_id, heartbeat_at, cursor_before, cursor_after,
             error_summary, triggered_by, started_at, finished_at, created_at, definition_json,
             schedule_fire_id, schedule_attempt)
         VALUES (?, ?, ?, 'queued', 0, 0, 0, 0, NULL, NULL, ?, NULL, NULL, ?, NULL, NULL, ?, ?,
                 ?, ?)
         RETURNING id, pipeline_id, run_seq, status, rows_read, rows_written,
                   bytes_written, rows_skipped_null_cursor, worker_id, heartbeat_at,
                   cursor_before, cursor_after, error_summary, triggered_by, started_at,
                   finished_at, created_at",
    )
    .bind(&run_id)
    .bind(pipeline_id)
    .bind(next_seq)
    .bind(&pipeline.last_cursor_value)
    .bind(triggered_by)
    .bind(now)
    .bind(definition_json)
    .bind(fire.map(|(id, _)| id))
    .bind(fire.map(|(_, attempt)| attempt))
    .fetch_one(&mut **tx)
    .await
    .map_err(|err| match &err {
        sqlx::Error::Database(db)
            if db.is_unique_violation()
                && db.message().contains("sync_runs.pipeline_id")
                && !db.message().contains("run_seq") =>
        {
            ApiError::new(
                409,
                ErrorCode::SyncAlreadyRunning,
                format!("sync pipeline already has an active run: {pipeline_id}"),
            )
        }
        _ => db_error(err),
    })?;

    sync_run_from_row(&row).map_err(db_error)
}

#[async_trait]
impl SyncRepo for SqliteStore {
    async fn create_sync_pipeline(&self, pipeline: &SyncPipeline) -> Result<(), ApiError> {
        let primary_key_json = encode_string_list(&pipeline.primary_key, "primary_key")?;
        let exclude_columns_json =
            encode_string_list(&pipeline.exclude_columns, "exclude_columns")?;

        let mut tx = self.begin_write().await?;
        history::ensure_connector_live(&mut tx, &pipeline.source_connector_id).await?;
        history::ensure_connector_live(&mut tx, &pipeline.target_connector_id).await?;
        sqlx::query(
            "INSERT INTO sync_pipelines (
                 id, name, source_connector_id, source_schema, source_table,
                 target_connector_id, target_database, target_table, primary_key_json, mode,
                 cursor_column, cursor_type, last_cursor_value, schema_policy,
                 target_schema_snapshot_json, batch_size, cursor_lookback_seconds,
                 cursor_safety_lag_seconds, exclude_columns_json, created_by, created_at, updated_at,
                 description, owner_id)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&pipeline.id)
        .bind(&pipeline.name)
        .bind(&pipeline.source_connector_id)
        .bind(&pipeline.source_schema)
        .bind(&pipeline.source_table)
        .bind(&pipeline.target_connector_id)
        .bind(&pipeline.target_database)
        .bind(&pipeline.target_table)
        .bind(primary_key_json)
        .bind(pipeline.mode.as_str())
        .bind(&pipeline.cursor_column)
        .bind(pipeline.cursor_type.map(|t| t.as_str()))
        .bind(&pipeline.last_cursor_value)
        .bind(pipeline.schema_policy.as_str())
        .bind(&pipeline.target_schema_snapshot_json)
        .bind(pipeline.batch_size)
        .bind(pipeline.cursor_lookback_seconds)
        .bind(pipeline.cursor_safety_lag_seconds)
        .bind(exclude_columns_json)
        .bind(&pipeline.created_by)
        .bind(&pipeline.created_at)
        .bind(&pipeline.updated_at)
        .bind(&pipeline.description)
        .bind(&pipeline.owner_id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        let definition = history::pipeline_definition(&mut tx, pipeline).await?;
        history::record(
            &mut tx,
            &pipeline.created_by,
            "sync_pipeline.create",
            "sync_pipeline",
            &pipeline.id,
            history::full(definition),
        )
        .await?;
        tx.commit().await.map_err(db_error)
    }

    async fn get_sync_pipeline(&self, id: &str) -> Result<Option<SyncPipeline>, ApiError> {
        live_pipeline(&self.pool, id).await
    }

    async fn list_sync_pipelines(&self) -> Result<Vec<SyncPipeline>, ApiError> {
        let rows = sqlx::query(
            "SELECT * FROM sync_pipelines WHERE deleted_at IS NULL ORDER BY created_at, id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;

        rows.iter()
            .map(|row| sync_pipeline_from_row(row).map_err(db_error))
            .collect()
    }

    async fn list_sync_pipelines_for_connector(
        &self,
        connector_id: &str,
    ) -> Result<Vec<String>, ApiError> {
        sqlx::query_scalar::<_, String>(
            "SELECT id FROM sync_pipelines
             WHERE (source_connector_id = ? OR target_connector_id = ?) AND deleted_at IS NULL
             ORDER BY created_at, id",
        )
        .bind(connector_id)
        .bind(connector_id)
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)
    }

    async fn update_sync_pipeline(
        &self,
        pipeline: &SyncPipeline,
        actor_id: &str,
    ) -> Result<bool, ApiError> {
        let primary_key_json = encode_string_list(&pipeline.primary_key, "primary_key")?;
        let exclude_columns_json =
            encode_string_list(&pipeline.exclude_columns, "exclude_columns")?;

        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;

        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                 SELECT 1 FROM sync_runs
                 WHERE pipeline_id = ? AND status IN ('queued', 'running')
             )",
        )
        .bind(&pipeline.id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db_error)?;
        if active {
            return Err(ApiError::new(
                409,
                ErrorCode::SyncAlreadyRunning,
                format!("sync pipeline already has an active run: {}", pipeline.id),
            ));
        }

        let Some(before) = live_pipeline(&mut *tx, &pipeline.id).await? else {
            return Ok(false);
        };
        history::ensure_connector_live(&mut tx, &pipeline.source_connector_id).await?;
        history::ensure_connector_live(&mut tx, &pipeline.target_connector_id).await?;

        sqlx::query(
            "UPDATE sync_pipelines
             SET name = ?, source_connector_id = ?, source_schema = ?, source_table = ?,
                 target_connector_id = ?, target_database = ?, target_table = ?,
                 primary_key_json = ?, mode = ?, cursor_column = ?, cursor_type = ?,
                 last_cursor_value = ?, schema_policy = ?, target_schema_snapshot_json = ?,
                 batch_size = ?, cursor_lookback_seconds = ?, cursor_safety_lag_seconds = ?,
                 exclude_columns_json = ?, description = ?, owner_id = ?, updated_at = ?
             WHERE id = ? AND deleted_at IS NULL",
        )
        .bind(&pipeline.name)
        .bind(&pipeline.source_connector_id)
        .bind(&pipeline.source_schema)
        .bind(&pipeline.source_table)
        .bind(&pipeline.target_connector_id)
        .bind(&pipeline.target_database)
        .bind(&pipeline.target_table)
        .bind(primary_key_json)
        .bind(pipeline.mode.as_str())
        .bind(&pipeline.cursor_column)
        .bind(pipeline.cursor_type.map(|t| t.as_str()))
        .bind(&pipeline.last_cursor_value)
        .bind(pipeline.schema_policy.as_str())
        .bind(&pipeline.target_schema_snapshot_json)
        .bind(pipeline.batch_size)
        .bind(pipeline.cursor_lookback_seconds)
        .bind(pipeline.cursor_safety_lag_seconds)
        .bind(exclude_columns_json)
        .bind(&pipeline.description)
        .bind(&pipeline.owner_id)
        .bind(&pipeline.updated_at)
        .bind(&pipeline.id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        let old = history::pipeline_definition(&mut tx, &before).await?;
        let new = history::pipeline_definition(&mut tx, pipeline).await?;
        let changes = history::changes(&old, &new);
        if !changes.is_empty() {
            history::record(
                &mut tx,
                actor_id,
                "sync_pipeline.update",
                "sync_pipeline",
                &pipeline.id,
                json!({ "name": pipeline.name, "changes": changes, "passwordChanged": false }),
            )
            .await?;
        }
        tx.commit().await.map_err(db_error)?;
        Ok(true)
    }

    async fn delete_sync_pipeline(&self, id: &str, actor_id: &str) -> Result<bool, ApiError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;

        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                 SELECT 1 FROM sync_runs
                 WHERE pipeline_id = ? AND status IN ('queued', 'running')
             )",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db_error)?;
        if active {
            return Err(ApiError::new(
                409,
                ErrorCode::SyncAlreadyRunning,
                format!("sync pipeline already has an active run: {id}"),
            ));
        }

        let Some(pipeline) = live_pipeline(&mut *tx, id).await? else {
            return Ok(false);
        };
        schedule::ensure_unused(&mut tx, RunKind::Sync, id).await?;
        let definition = history::pipeline_definition(&mut tx, &pipeline).await?;
        history::mark_deleted(&mut tx, "sync_pipelines", id).await?;
        history::record(
            &mut tx,
            actor_id,
            "sync_pipeline.delete",
            "sync_pipeline",
            id,
            history::full(definition),
        )
        .await?;
        tx.commit().await.map_err(db_error)?;
        Ok(true)
    }

    async fn enqueue_sync_run(
        &self,
        pipeline_id: &str,
        triggered_by: &str,
        now: &str,
    ) -> Result<SyncRun, ApiError> {
        // Acquire the write lock up front so concurrent enqueues serialize on
        // busy_timeout rather than aborting during a deferred read->write upgrade.
        let mut tx = self.begin_write().await?;
        let run = insert_sync_run(&mut tx, pipeline_id, triggered_by, now, None).await?;
        tx.commit().await.map_err(db_error)?;
        Ok(run)
    }

    async fn claim_next_queued_run(
        &self,
        worker_id: &str,
        now: &str,
    ) -> Result<Option<SyncRun>, ApiError> {
        let row = sqlx::query(
            "UPDATE sync_runs
             SET status = 'running', worker_id = ?, heartbeat_at = ?, started_at = ?
             WHERE id = (
                 SELECT id FROM sync_runs
                 WHERE status = 'queued'
                 ORDER BY created_at ASC, run_seq ASC, id ASC
                 LIMIT 1
             )
             AND status = 'queued'
             RETURNING id, pipeline_id, run_seq, status, rows_read, rows_written,
                       bytes_written, rows_skipped_null_cursor, worker_id, heartbeat_at,
                       cursor_before, cursor_after, error_summary, triggered_by, started_at,
                       finished_at, created_at",
        )
        .bind(worker_id)
        .bind(now)
        .bind(now)
        .fetch_optional(&self.pool)
        .await
        .map_err(db_error)?;

        row.map(|row| sync_run_from_row(&row).map_err(db_error))
            .transpose()
    }

    async fn heartbeat_sync_run(
        &self,
        run_id: &str,
        worker_id: &str,
        now: &str,
    ) -> Result<bool, ApiError> {
        let result = sqlx::query(
            "UPDATE sync_runs
             SET heartbeat_at = ?
             WHERE id = ? AND worker_id = ? AND status = 'running'",
        )
        .bind(now)
        .bind(run_id)
        .bind(worker_id)
        .execute(&self.pool)
        .await
        .map_err(db_error)?;

        Ok(result.rows_affected() > 0)
    }

    async fn reap_stale_runs(
        &self,
        stale_before: &str,
        now: &str,
    ) -> Result<Vec<String>, ApiError> {
        // Parse RFC 3339 timestamps instead of comparing raw TEXT so mixed
        // fractional-second formats (e.g. `.500Z` vs `Z`, where '.' < 'Z')
        // never falsely reap a healthy run.
        sqlx::query_scalar::<_, String>(
            "UPDATE sync_runs
             SET status = 'failed', error_summary = 'WORKER_LOST', error_class = 'worker_lost',
                 finished_at = ?
             WHERE status = 'running'
               AND (
                   heartbeat_at IS NULL
                   OR unixepoch(heartbeat_at, 'subsec') < unixepoch(?, 'subsec')
               )
             RETURNING id",
        )
        .bind(now)
        .bind(stale_before)
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)
    }

    async fn complete_sync_run(&self, completion: &SyncRunCompletion) -> Result<(), ApiError> {
        if !completion.status.is_terminal() {
            return Err(ApiError::new(
                400,
                ErrorCode::ValidationError,
                format!(
                    "sync run completion status must be terminal, got {}",
                    completion.status.as_str()
                ),
            ));
        }

        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;

        let existing = sqlx::query("SELECT pipeline_id, status FROM sync_runs WHERE id = ?")
            .bind(&completion.run_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_error)?;
        let Some(existing) = existing else {
            return Err(ApiError::new(
                404,
                ErrorCode::NotFound,
                format!("sync run not found: {}", completion.run_id),
            ));
        };
        let pipeline_id: String = existing.try_get("pipeline_id").map_err(db_error)?;
        let status_raw: String = existing.try_get("status").map_err(db_error)?;
        let existing_status = status_raw
            .parse::<SyncRunStatus>()
            .map_err(decode_api_err)
            .map_err(db_error)?;
        if existing_status.is_terminal() {
            return Err(ApiError::new(
                409,
                ErrorCode::Conflict,
                format!(
                    "sync run {} is already in terminal state {}",
                    completion.run_id,
                    existing_status.as_str()
                ),
            ));
        }

        sqlx::query(
            "UPDATE sync_runs
             SET status = ?, rows_read = ?, rows_written = ?, bytes_written = ?,
                 rows_skipped_null_cursor = ?, cursor_after = ?, error_summary = ?,
                 error_class = ?, finished_at = ?
             WHERE id = ?",
        )
        .bind(completion.status.as_str())
        .bind(completion.rows_read)
        .bind(completion.rows_written)
        .bind(completion.bytes_written)
        .bind(completion.rows_skipped_null_cursor)
        .bind(&completion.cursor_after)
        .bind(&completion.error_summary)
        .bind(completion.error_class.map(|class| class.as_str()))
        .bind(&completion.finished_at)
        .bind(&completion.run_id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        if completion.status == SyncRunStatus::Success {
            sqlx::query(
                "UPDATE sync_pipelines
                 SET last_cursor_value = COALESCE(?, last_cursor_value),
                     target_schema_snapshot_json = COALESCE(?, target_schema_snapshot_json),
                     updated_at = ?
                 WHERE id = ? AND deleted_at IS NULL",
            )
            .bind(&completion.cursor_after)
            .bind(&completion.target_schema_snapshot_json)
            .bind(&completion.finished_at)
            .bind(&pipeline_id)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        }

        tx.commit().await.map_err(db_error)
    }

    async fn record_added_column(
        &self,
        run_id: &str,
        name: &str,
        column_type: &str,
    ) -> Result<(), ApiError> {
        sqlx::query(
            "UPDATE sync_runs
             SET added_columns_json =
                 json_insert(added_columns_json, '$[#]', json_object('name', ?, 'type', ?))
             WHERE id = ?",
        )
        .bind(name)
        .bind(column_type)
        .bind(run_id)
        .execute(&self.pool)
        .await
        .map_err(db_error)?;
        Ok(())
    }

    async fn get_sync_run(&self, run_id: &str) -> Result<Option<SyncRun>, ApiError> {
        let row = sqlx::query(
            "SELECT id, pipeline_id, run_seq, status, rows_read, rows_written,
                    bytes_written, rows_skipped_null_cursor, worker_id, heartbeat_at,
                    cursor_before, cursor_after, error_summary, triggered_by, started_at,
                    finished_at, created_at
             FROM sync_runs WHERE id = ?",
        )
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db_error)?;

        row.map(|row| sync_run_from_row(&row).map_err(db_error))
            .transpose()
    }

    async fn list_sync_runs(
        &self,
        pipeline_id: &str,
        limit: i64,
    ) -> Result<Vec<SyncRun>, ApiError> {
        let rows = sqlx::query(
            "SELECT id, pipeline_id, run_seq, status, rows_read, rows_written,
                    bytes_written, rows_skipped_null_cursor, worker_id, heartbeat_at,
                    cursor_before, cursor_after, error_summary, triggered_by, started_at,
                    finished_at, created_at
             FROM sync_runs
             WHERE pipeline_id = ?
             ORDER BY run_seq DESC
             LIMIT ?",
        )
        .bind(pipeline_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;

        rows.iter()
            .map(|row| sync_run_from_row(row).map_err(db_error))
            .collect()
    }

    async fn has_active_sync_run(&self, pipeline_id: &str) -> Result<bool, ApiError> {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(
                 SELECT 1 FROM sync_runs
                 WHERE pipeline_id = ? AND status IN ('queued', 'running')
             )",
        )
        .bind(pipeline_id)
        .fetch_one(&self.pool)
        .await
        .map_err(db_error)
    }
}

fn tree_entry_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<TreeEntry, sqlx::Error> {
    let asset_type_raw: String = row.try_get("asset_type")?;
    Ok(TreeEntry {
        asset_type: asset_type_raw
            .parse::<AssetKind>()
            .map_err(decode_api_err)?,
        asset_id: row.try_get("asset_id")?,
        blob_hash: row.try_get("blob_hash")?,
    })
}

fn materialized_asset_from_row(
    row: &sqlx::sqlite::SqliteRow,
) -> Result<MaterializedAssetRow, sqlx::Error> {
    let asset_type_raw: String = row.try_get("asset_type")?;
    Ok(MaterializedAssetRow {
        id: row.try_get("id")?,
        asset_type: asset_type_raw
            .parse::<AssetKind>()
            .map_err(decode_api_err)?,
        name: row.try_get("name")?,
        definition_json: row.try_get("definition_json")?,
        blob_hash: row.try_get("blob_hash")?,
        head_commit_id: row.try_get("head_commit_id")?,
        published_commit_id: row.try_get("published_commit_id")?,
        updated_by: row.try_get("updated_by")?,
        updated_at: row.try_get("updated_at")?,
    })
}

async fn fetch_change_summaries_for_commits(
    pool: &SqlitePool,
    commit_ids: &[String],
) -> Result<HashMap<String, Vec<AssetChangeSummary>>, ApiError> {
    if commit_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let mut builder = sqlx::query_builder::QueryBuilder::<Sqlite>::new(
        "SELECT commit_id, asset_type, asset_id, action
         FROM workspace_asset_changes
         WHERE commit_id IN (",
    );
    let mut separated = builder.separated(", ");
    for id in commit_ids {
        separated.push_bind(id);
    }
    separated.push_unseparated(") ORDER BY rowid ASC");

    let rows = builder.build().fetch_all(pool).await.map_err(db_error)?;
    let mut map: HashMap<String, Vec<AssetChangeSummary>> = HashMap::new();
    for row in rows {
        let commit_id: String = row.try_get("commit_id").map_err(db_error)?;
        let asset_type_raw: String = row.try_get("asset_type").map_err(db_error)?;
        let asset_id: String = row.try_get("asset_id").map_err(db_error)?;
        let action_raw: String = row.try_get("action").map_err(db_error)?;
        map.entry(commit_id).or_default().push(AssetChangeSummary {
            asset_type: asset_type_raw
                .parse::<AssetKind>()
                .map_err(decode_api_err)
                .map_err(db_error)?,
            asset_id,
            action: action_raw
                .parse::<ChangeAction>()
                .map_err(decode_api_err)
                .map_err(db_error)?,
        });
    }
    Ok(map)
}

#[async_trait]
impl WorkspaceRepo for SqliteStore {
    async fn get_branch_head(&self, branch: &str) -> Result<Option<String>, ApiError> {
        let row = sqlx::query("SELECT head_commit_id FROM workspace_branches WHERE name = ?")
            .bind(branch)
            .fetch_optional(&self.pool)
            .await
            .map_err(db_error)?;
        let Some(row) = row else {
            return Err(ApiError::new(
                404,
                ErrorCode::NotFound,
                format!("unknown branch: {branch}"),
            ));
        };
        row.try_get("head_commit_id").map_err(db_error)
    }

    async fn append_workspace_commit(
        &self,
        req: &NewWorkspaceCommit,
    ) -> Result<WorkspaceCommitRecord, ApiError> {
        // Validate mutation shape and uniqueness before touching SQLite.
        let mut seen_keys = BTreeSet::new();
        for change in &req.changes {
            if !seen_keys.insert((change.asset_type.as_str(), change.asset_id.as_str())) {
                return Err(ApiError::new(
                    400,
                    ErrorCode::ValidationError,
                    format!(
                        "duplicate mutation for {} '{}'",
                        change.asset_type.as_str(),
                        change.asset_id
                    ),
                ));
            }
            match change.action {
                ChangeAction::Create => {
                    if change.base_blob_hash.is_some() {
                        return Err(ApiError::new(
                            400,
                            ErrorCode::ValidationError,
                            format!(
                                "create mutation for '{}' must have base_blob_hash = null",
                                change.asset_id
                            ),
                        ));
                    }
                    let Some(blob) = &change.after_blob else {
                        return Err(ApiError::new(
                            400,
                            ErrorCode::ValidationError,
                            format!(
                                "create mutation for '{}' requires after_blob",
                                change.asset_id
                            ),
                        ));
                    };
                    if blob.asset_type != change.asset_type {
                        return Err(ApiError::new(
                            400,
                            ErrorCode::ValidationError,
                            format!("blob asset_type mismatch for '{}'", change.asset_id),
                        ));
                    }
                    if change.head_name.is_none() {
                        return Err(ApiError::new(
                            400,
                            ErrorCode::ValidationError,
                            format!(
                                "create mutation for '{}' requires head_name",
                                change.asset_id
                            ),
                        ));
                    }
                    if change.asset_type == AssetKind::Dataset && change.connector_id.is_none() {
                        return Err(ApiError::new(
                            400,
                            ErrorCode::ValidationError,
                            format!(
                                "create mutation for dataset '{}' requires connector_id",
                                change.asset_id
                            ),
                        ));
                    }
                }
                ChangeAction::Update => {
                    if change.base_blob_hash.is_none() {
                        return Err(ApiError::new(
                            400,
                            ErrorCode::ValidationError,
                            format!(
                                "update mutation for '{}' requires base_blob_hash",
                                change.asset_id
                            ),
                        ));
                    }
                    let Some(blob) = &change.after_blob else {
                        return Err(ApiError::new(
                            400,
                            ErrorCode::ValidationError,
                            format!(
                                "update mutation for '{}' requires after_blob",
                                change.asset_id
                            ),
                        ));
                    };
                    if blob.asset_type != change.asset_type {
                        return Err(ApiError::new(
                            400,
                            ErrorCode::ValidationError,
                            format!("blob asset_type mismatch for '{}'", change.asset_id),
                        ));
                    }
                    if change.head_name.is_none() {
                        return Err(ApiError::new(
                            400,
                            ErrorCode::ValidationError,
                            format!(
                                "update mutation for '{}' requires head_name",
                                change.asset_id
                            ),
                        ));
                    }
                    if change.asset_type == AssetKind::Dataset && change.connector_id.is_none() {
                        return Err(ApiError::new(
                            400,
                            ErrorCode::ValidationError,
                            format!(
                                "update mutation for dataset '{}' requires connector_id",
                                change.asset_id
                            ),
                        ));
                    }
                }
                ChangeAction::Delete => {
                    if change.base_blob_hash.is_none() {
                        return Err(ApiError::new(
                            400,
                            ErrorCode::ValidationError,
                            format!(
                                "delete mutation for '{}' requires base_blob_hash",
                                change.asset_id
                            ),
                        ));
                    }
                    if change.after_blob.is_some() {
                        return Err(ApiError::new(
                            400,
                            ErrorCode::ValidationError,
                            format!(
                                "delete mutation for '{}' must not include after_blob",
                                change.asset_id
                            ),
                        ));
                    }
                }
            }
        }

        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;

        let branch_row =
            sqlx::query("SELECT head_commit_id FROM workspace_branches WHERE name = ?")
                .bind(&req.branch)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db_error)?;
        let Some(branch_row) = branch_row else {
            return Err(ApiError::new(
                404,
                ErrorCode::NotFound,
                format!("unknown branch: {}", req.branch),
            ));
        };
        let head_commit_id: Option<String> =
            branch_row.try_get("head_commit_id").map_err(db_error)?;

        // Validate `expected_parent_commit_id` against branch history.
        match (&head_commit_id, &req.expected_parent_commit_id) {
            (None, None) => {}
            (None, Some(_)) => {
                return Err(ApiError::new(
                    400,
                    ErrorCode::ValidationError,
                    "expected_parent_commit_id must be null before the first commit",
                ));
            }
            (Some(_), None) => {
                return Err(ApiError::new(
                    400,
                    ErrorCode::ValidationError,
                    "expected_parent_commit_id is required once the branch has a commit",
                ));
            }
            (Some(_), Some(expected_parent)) => {
                let exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS(
                         SELECT 1 FROM workspace_commits WHERE id = ? AND branch = ?
                     )",
                )
                .bind(expected_parent)
                .bind(&req.branch)
                .fetch_one(&mut *tx)
                .await
                .map_err(db_error)?;
                if !exists {
                    return Err(ApiError::new(
                        400,
                        ErrorCode::ValidationError,
                        format!(
                            "expected_parent_commit_id '{expected_parent}' not found on branch '{}'",
                            req.branch
                        ),
                    ));
                }
            }
        }

        // Optimistic concurrency per mutated asset: disjoint edits fast-forward;
        // overlapping base_blob_hash mismatches return 409 HEAD_MOVED (`EC-3`).
        let mut conflicting_ids = BTreeSet::new();
        for change in &req.changes {
            let current_blob_hash: Option<String> = match &head_commit_id {
                Some(head_id) => sqlx::query_scalar(
                    "SELECT blob_hash FROM commit_tree_entries
                     WHERE commit_id = ? AND asset_type = ? AND asset_id = ?",
                )
                .bind(head_id)
                .bind(change.asset_type.as_str())
                .bind(&change.asset_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db_error)?,
                None => None,
            };
            if change.base_blob_hash.as_deref() != current_blob_hash.as_deref() {
                conflicting_ids.insert(change.asset_id.clone());
            }
        }
        if !conflicting_ids.is_empty() {
            let conflicts: Vec<String> = conflicting_ids.into_iter().collect();
            return Err(ApiError::new(
                409,
                ErrorCode::HeadMoved,
                "workspace HEAD moved with conflicting edits",
            )
            .with_details(serde_json::json!({
                "headCommitId": head_commit_id,
                "conflictingAssetIds": conflicts,
            })));
        }

        // Prevent deleting a published dashboard without unpublishing first (`FR-15`).
        for change in &req.changes {
            if change.asset_type == AssetKind::Dashboard && change.action == ChangeAction::Delete {
                let published_commit_id: Option<Option<String>> =
                    sqlx::query_scalar("SELECT published_commit_id FROM dashboards WHERE id = ?")
                        .bind(&change.asset_id)
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(db_error)?;
                if let Some(Some(pub_cid)) = published_commit_id {
                    return Err(ApiError::new(
                        409,
                        ErrorCode::Conflict,
                        format!(
                            "cannot delete published dashboard '{}'; unpublish first",
                            change.asset_id
                        ),
                    )
                    .with_details(serde_json::json!({
                        "blockingAssetIds": [change.asset_id],
                        "publishedCommitId": pub_cid,
                    })));
                }
            }
        }

        let author_email: String = sqlx::query_scalar("SELECT email FROM users WHERE id = ?")
            .bind(&req.author_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_error)?
            .ok_or_else(|| {
                ApiError::new(
                    409,
                    ErrorCode::Conflict,
                    format!("author user not found: {}", req.author_id),
                )
            })?;

        let next_seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM workspace_commits WHERE branch = ?",
        )
        .bind(&req.branch)
        .fetch_one(&mut *tx)
        .await
        .map_err(db_error)?;

        sqlx::query(
            "INSERT INTO workspace_commits
                 (id, seq, branch, parent_commit_id, author_id, message, content_hash, created_at)
             VALUES (?, ?, ?, ?, ?, ?, '', ?)",
        )
        .bind(&req.id)
        .bind(next_seq)
        .bind(&req.branch)
        .bind(&head_commit_id)
        .bind(&req.author_id)
        .bind(&req.message)
        .bind(&req.created_at)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        // Persist immutable content-addressed blobs for creates/updates.
        for change in &req.changes {
            if let Some(blob) = &change.after_blob {
                sqlx::query(
                    "INSERT OR IGNORE INTO asset_blobs (hash, asset_type, canonical_json)
                     VALUES (?, ?, ?)",
                )
                .bind(&blob.hash)
                .bind(blob.asset_type.as_str())
                .bind(&blob.canonical_json)
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
            }
        }

        // Copy unchanged parent tree entries in a single set-based INSERT...SELECT.
        if let Some(parent_id) = &head_commit_id {
            sqlx::query(
                "INSERT INTO commit_tree_entries (commit_id, asset_type, asset_id, blob_hash)
                 SELECT ?, asset_type, asset_id, blob_hash
                 FROM commit_tree_entries
                 WHERE commit_id = ?",
            )
            .bind(&req.id)
            .bind(parent_id)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        }

        // Apply tree mutations and record workspace_asset_changes.
        let mut changed_assets = Vec::with_capacity(req.changes.len());
        for change in &req.changes {
            let after_hash = change.after_blob.as_ref().map(|b| b.hash.as_str());
            match change.action {
                ChangeAction::Create | ChangeAction::Update => {
                    sqlx::query(
                        "INSERT OR REPLACE INTO commit_tree_entries
                             (commit_id, asset_type, asset_id, blob_hash)
                         VALUES (?, ?, ?, ?)",
                    )
                    .bind(&req.id)
                    .bind(change.asset_type.as_str())
                    .bind(&change.asset_id)
                    .bind(after_hash)
                    .execute(&mut *tx)
                    .await
                    .map_err(db_error)?;
                }
                ChangeAction::Delete => {
                    sqlx::query(
                        "DELETE FROM commit_tree_entries
                         WHERE commit_id = ? AND asset_type = ? AND asset_id = ?",
                    )
                    .bind(&req.id)
                    .bind(change.asset_type.as_str())
                    .bind(&change.asset_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(db_error)?;
                }
            }

            sqlx::query(
                "INSERT INTO workspace_asset_changes
                     (id, commit_id, asset_type, asset_id, action, before_blob_hash, after_blob_hash)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(&req.id)
            .bind(change.asset_type.as_str())
            .bind(&change.asset_id)
            .bind(change.action.as_str())
            .bind(&change.base_blob_hash)
            .bind(after_hash)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;

            changed_assets.push(AssetChangeSummary {
                asset_type: change.asset_type,
                asset_id: change.asset_id.clone(),
                action: change.action,
            });
        }

        // Compute deterministic content_hash over the resulting commit tree.
        let tree_rows = sqlx::query(
            "SELECT asset_type, asset_id, blob_hash
             FROM commit_tree_entries
             WHERE commit_id = ?
             ORDER BY asset_type ASC, asset_id ASC",
        )
        .bind(&req.id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_error)?;
        let tree_entries = tree_rows
            .iter()
            .map(|r| tree_entry_from_row(r).map_err(db_error))
            .collect::<Result<Vec<_>, _>>()?;
        let content_hash = compute_tree_content_hash(&tree_entries);

        sqlx::query("UPDATE workspace_commits SET content_hash = ? WHERE id = ?")
            .bind(&content_hash)
            .bind(&req.id)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;

        // Update HEAD materialization tables (`datasets`, `metrics`, `charts`, `dashboards`).
        for change in &req.changes {
            match (change.asset_type, change.action) {
                (AssetKind::Dataset, ChangeAction::Create | ChangeAction::Update) => {
                    let blob = change.after_blob.as_ref().ok_or_else(|| {
                        ApiError::new(500, ErrorCode::InternalError, "missing dataset blob")
                    })?;
                    let name = change.head_name.as_deref().ok_or_else(|| {
                        ApiError::new(500, ErrorCode::InternalError, "missing dataset name")
                    })?;
                    let connector_id = change.connector_id.as_deref().ok_or_else(|| {
                        ApiError::new(
                            500,
                            ErrorCode::InternalError,
                            "missing dataset connector_id",
                        )
                    })?;
                    sqlx::query(
                        "INSERT INTO datasets
                             (id, name, connector_id, definition_json, blob_hash, head_commit_id, updated_by, updated_at)
                         VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                         ON CONFLICT(id) DO UPDATE SET
                             name = excluded.name,
                             connector_id = excluded.connector_id,
                             definition_json = excluded.definition_json,
                             blob_hash = excluded.blob_hash,
                             head_commit_id = excluded.head_commit_id,
                             updated_by = excluded.updated_by,
                             updated_at = excluded.updated_at",
                    )
                    .bind(&change.asset_id)
                    .bind(name)
                    .bind(connector_id)
                    .bind(&blob.canonical_json)
                    .bind(&blob.hash)
                    .bind(&req.id)
                    .bind(&req.author_id)
                    .bind(&req.created_at)
                    .execute(&mut *tx)
                    .await
                    .map_err(db_error)?;
                }
                (AssetKind::Dataset, ChangeAction::Delete) => {
                    sqlx::query("DELETE FROM datasets WHERE id = ?")
                        .bind(&change.asset_id)
                        .execute(&mut *tx)
                        .await
                        .map_err(db_error)?;
                }
                (AssetKind::Metric, ChangeAction::Create | ChangeAction::Update) => {
                    let blob = change.after_blob.as_ref().ok_or_else(|| {
                        ApiError::new(500, ErrorCode::InternalError, "missing metric blob")
                    })?;
                    let name = change.head_name.as_deref().ok_or_else(|| {
                        ApiError::new(500, ErrorCode::InternalError, "missing metric name")
                    })?;
                    sqlx::query(
                        "INSERT INTO metrics
                             (id, name, definition_json, blob_hash, head_commit_id, updated_by, updated_at)
                         VALUES (?, ?, ?, ?, ?, ?, ?)
                         ON CONFLICT(id) DO UPDATE SET
                             name = excluded.name,
                             definition_json = excluded.definition_json,
                             blob_hash = excluded.blob_hash,
                             head_commit_id = excluded.head_commit_id,
                             updated_by = excluded.updated_by,
                             updated_at = excluded.updated_at",
                    )
                    .bind(&change.asset_id)
                    .bind(name)
                    .bind(&blob.canonical_json)
                    .bind(&blob.hash)
                    .bind(&req.id)
                    .bind(&req.author_id)
                    .bind(&req.created_at)
                    .execute(&mut *tx)
                    .await
                    .map_err(db_error)?;
                }
                (AssetKind::Metric, ChangeAction::Delete) => {
                    sqlx::query("DELETE FROM metrics WHERE id = ?")
                        .bind(&change.asset_id)
                        .execute(&mut *tx)
                        .await
                        .map_err(db_error)?;
                }
                (AssetKind::Chart, ChangeAction::Create | ChangeAction::Update) => {
                    let blob = change.after_blob.as_ref().ok_or_else(|| {
                        ApiError::new(500, ErrorCode::InternalError, "missing chart blob")
                    })?;
                    let name = change.head_name.as_deref().ok_or_else(|| {
                        ApiError::new(500, ErrorCode::InternalError, "missing chart name")
                    })?;
                    sqlx::query(
                        "INSERT INTO charts
                             (id, name, definition_json, blob_hash, head_commit_id, updated_by, updated_at)
                         VALUES (?, ?, ?, ?, ?, ?, ?)
                         ON CONFLICT(id) DO UPDATE SET
                             name = excluded.name,
                             definition_json = excluded.definition_json,
                             blob_hash = excluded.blob_hash,
                             head_commit_id = excluded.head_commit_id,
                             updated_by = excluded.updated_by,
                             updated_at = excluded.updated_at",
                    )
                    .bind(&change.asset_id)
                    .bind(name)
                    .bind(&blob.canonical_json)
                    .bind(&blob.hash)
                    .bind(&req.id)
                    .bind(&req.author_id)
                    .bind(&req.created_at)
                    .execute(&mut *tx)
                    .await
                    .map_err(db_error)?;
                }
                (AssetKind::Chart, ChangeAction::Delete) => {
                    sqlx::query("DELETE FROM charts WHERE id = ?")
                        .bind(&change.asset_id)
                        .execute(&mut *tx)
                        .await
                        .map_err(db_error)?;
                }
                (AssetKind::Dashboard, ChangeAction::Create | ChangeAction::Update) => {
                    let blob = change.after_blob.as_ref().ok_or_else(|| {
                        ApiError::new(500, ErrorCode::InternalError, "missing dashboard blob")
                    })?;
                    let name = change.head_name.as_deref().ok_or_else(|| {
                        ApiError::new(500, ErrorCode::InternalError, "missing dashboard name")
                    })?;
                    // Preserve `published_commit_id` on update so draft commits never alter the live viewer pin.
                    sqlx::query(
                        "INSERT INTO dashboards
                             (id, name, definition_json, blob_hash, head_commit_id, published_commit_id, updated_by, updated_at)
                         VALUES (?, ?, ?, ?, ?, NULL, ?, ?)
                         ON CONFLICT(id) DO UPDATE SET
                             name = excluded.name,
                             definition_json = excluded.definition_json,
                             blob_hash = excluded.blob_hash,
                             head_commit_id = excluded.head_commit_id,
                             updated_by = excluded.updated_by,
                             updated_at = excluded.updated_at",
                    )
                    .bind(&change.asset_id)
                    .bind(name)
                    .bind(&blob.canonical_json)
                    .bind(&blob.hash)
                    .bind(&req.id)
                    .bind(&req.author_id)
                    .bind(&req.created_at)
                    .execute(&mut *tx)
                    .await
                    .map_err(db_error)?;
                }
                (AssetKind::Dashboard, ChangeAction::Delete) => {
                    sqlx::query("DELETE FROM dashboards WHERE id = ?")
                        .bind(&change.asset_id)
                        .execute(&mut *tx)
                        .await
                        .map_err(db_error)?;
                }
            }
        }

        sqlx::query(
            "UPDATE workspace_branches SET head_commit_id = ?, updated_at = ? WHERE name = ?",
        )
        .bind(&req.id)
        .bind(&req.created_at)
        .bind(&req.branch)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        tx.commit().await.map_err(db_error)?;

        Ok(WorkspaceCommitRecord {
            id: req.id.clone(),
            branch: req.branch.clone(),
            parent_commit_id: head_commit_id,
            author_id: req.author_id.clone(),
            author_email,
            message: req.message.clone(),
            content_hash,
            changed_assets,
            created_at: req.created_at.clone(),
        })
    }

    async fn get_workspace_commit(
        &self,
        commit_id: &str,
    ) -> Result<Option<WorkspaceCommitRecord>, ApiError> {
        let row = sqlx::query(
            "SELECT wc.id, wc.branch, wc.parent_commit_id, wc.author_id, u.email AS author_email,
                    wc.message, wc.content_hash, wc.created_at
             FROM workspace_commits wc
             INNER JOIN users u ON u.id = wc.author_id
             WHERE wc.id = ?",
        )
        .bind(commit_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db_error)?;

        let Some(row) = row else {
            return Ok(None);
        };
        let id: String = row.try_get("id").map_err(db_error)?;
        let mut summaries =
            fetch_change_summaries_for_commits(&self.pool, std::slice::from_ref(&id)).await?;

        Ok(Some(WorkspaceCommitRecord {
            branch: row.try_get("branch").map_err(db_error)?,
            parent_commit_id: row.try_get("parent_commit_id").map_err(db_error)?,
            author_id: row.try_get("author_id").map_err(db_error)?,
            author_email: row.try_get("author_email").map_err(db_error)?,
            message: row.try_get("message").map_err(db_error)?,
            content_hash: row.try_get("content_hash").map_err(db_error)?,
            changed_assets: summaries.remove(&id).unwrap_or_default(),
            created_at: row.try_get("created_at").map_err(db_error)?,
            id,
        }))
    }

    async fn list_workspace_commits(
        &self,
        branch: &str,
        limit: i64,
        cursor_commit_id: Option<&str>,
    ) -> Result<Vec<WorkspaceCommitRecord>, ApiError> {
        if limit <= 0 {
            return Ok(Vec::new());
        }

        let cursor_seq: Option<i64> = match cursor_commit_id {
            Some(cid) => {
                let seq = sqlx::query_scalar::<_, i64>(
                    "SELECT seq FROM workspace_commits WHERE id = ? AND branch = ?",
                )
                .bind(cid)
                .bind(branch)
                .fetch_optional(&self.pool)
                .await
                .map_err(db_error)?;
                Some(seq.ok_or_else(|| {
                    ApiError::new(
                        400,
                        ErrorCode::ValidationError,
                        format!("unknown cursor commit '{cid}' on branch '{branch}'"),
                    )
                })?)
            }
            None => None,
        };

        let rows = match cursor_seq {
            Some(seq) => sqlx::query(
                "SELECT wc.id, wc.branch, wc.parent_commit_id, wc.author_id,
                            u.email AS author_email, wc.message, wc.content_hash, wc.created_at
                     FROM workspace_commits wc
                     INNER JOIN users u ON u.id = wc.author_id
                     WHERE wc.branch = ? AND wc.seq < ?
                     ORDER BY wc.seq DESC
                     LIMIT ?",
            )
            .bind(branch)
            .bind(seq)
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .map_err(db_error)?,
            None => sqlx::query(
                "SELECT wc.id, wc.branch, wc.parent_commit_id, wc.author_id,
                            u.email AS author_email, wc.message, wc.content_hash, wc.created_at
                     FROM workspace_commits wc
                     INNER JOIN users u ON u.id = wc.author_id
                     WHERE wc.branch = ?
                     ORDER BY wc.seq DESC
                     LIMIT ?",
            )
            .bind(branch)
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .map_err(db_error)?,
        };

        let commit_ids: Vec<String> = rows
            .iter()
            .map(|r| r.try_get("id").map_err(db_error))
            .collect::<Result<_, _>>()?;
        let mut summaries = fetch_change_summaries_for_commits(&self.pool, &commit_ids).await?;

        rows.iter()
            .map(|row| {
                let id: String = row.try_get("id").map_err(db_error)?;
                Ok(WorkspaceCommitRecord {
                    branch: row.try_get("branch").map_err(db_error)?,
                    parent_commit_id: row.try_get("parent_commit_id").map_err(db_error)?,
                    author_id: row.try_get("author_id").map_err(db_error)?,
                    author_email: row.try_get("author_email").map_err(db_error)?,
                    message: row.try_get("message").map_err(db_error)?,
                    content_hash: row.try_get("content_hash").map_err(db_error)?,
                    changed_assets: summaries.remove(&id).unwrap_or_default(),
                    created_at: row.try_get("created_at").map_err(db_error)?,
                    id,
                })
            })
            .collect()
    }

    async fn list_commit_tree(&self, commit_id: &str) -> Result<Vec<TreeEntry>, ApiError> {
        let rows = sqlx::query(
            "SELECT asset_type, asset_id, blob_hash
             FROM commit_tree_entries
             WHERE commit_id = ?
             ORDER BY asset_type ASC, asset_id ASC",
        )
        .bind(commit_id)
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;

        rows.iter()
            .map(|row| tree_entry_from_row(row).map_err(db_error))
            .collect()
    }

    async fn get_commit_blobs(
        &self,
        commit_id: &str,
    ) -> Result<Vec<(TreeEntry, String)>, ApiError> {
        let rows = sqlx::query(
            "SELECT cte.asset_type, cte.asset_id, cte.blob_hash, b.canonical_json
             FROM commit_tree_entries cte
             INNER JOIN asset_blobs b ON b.hash = cte.blob_hash
             WHERE cte.commit_id = ?
             ORDER BY cte.asset_type ASC, cte.asset_id ASC",
        )
        .bind(commit_id)
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;

        rows.iter()
            .map(|row| {
                let entry = tree_entry_from_row(row).map_err(db_error)?;
                let json: String = row.try_get("canonical_json").map_err(db_error)?;
                Ok((entry, json))
            })
            .collect()
    }

    async fn get_blobs_by_hashes(
        &self,
        hashes: &[String],
    ) -> Result<Vec<AssetBlobRecord>, ApiError> {
        if hashes.is_empty() {
            return Ok(Vec::new());
        }
        let mut builder = sqlx::query_builder::QueryBuilder::<Sqlite>::new(
            "SELECT hash, asset_type, canonical_json FROM asset_blobs WHERE hash IN (",
        );
        let mut separated = builder.separated(", ");
        for hash in hashes {
            separated.push_bind(hash);
        }
        separated.push_unseparated(")");

        let rows = builder
            .build()
            .fetch_all(&self.pool)
            .await
            .map_err(db_error)?;
        rows.iter()
            .map(|row| {
                let asset_type_raw: String = row.try_get("asset_type").map_err(db_error)?;
                Ok(AssetBlobRecord {
                    hash: row.try_get("hash").map_err(db_error)?,
                    asset_type: asset_type_raw
                        .parse::<AssetKind>()
                        .map_err(decode_api_err)
                        .map_err(db_error)?,
                    canonical_json: row.try_get("canonical_json").map_err(db_error)?,
                })
            })
            .collect()
    }

    async fn list_asset_change_history(
        &self,
        asset_type: AssetKind,
        asset_id: &str,
        up_to_commit_id: Option<&str>,
    ) -> Result<Vec<AssetChangeHistoryRow>, ApiError> {
        let rows = match up_to_commit_id {
            Some(cid) => {
                let anchor = sqlx::query("SELECT branch, seq FROM workspace_commits WHERE id = ?")
                    .bind(cid)
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(db_error)?;
                let Some(anchor) = anchor else {
                    return Err(ApiError::new(
                        404,
                        ErrorCode::NotFound,
                        format!("commit not found: {cid}"),
                    ));
                };
                let branch: String = anchor.try_get("branch").map_err(db_error)?;
                let max_seq: i64 = anchor.try_get("seq").map_err(db_error)?;

                sqlx::query(
                    "SELECT wac.commit_id, u.email AS author_email, wc.message, wc.created_at,
                            wac.action, before_b.canonical_json AS before_json,
                            after_b.canonical_json AS after_json
                     FROM workspace_asset_changes wac
                     INNER JOIN workspace_commits wc ON wc.id = wac.commit_id
                     INNER JOIN users u ON u.id = wc.author_id
                     LEFT JOIN asset_blobs before_b ON before_b.hash = wac.before_blob_hash
                     LEFT JOIN asset_blobs after_b ON after_b.hash = wac.after_blob_hash
                     WHERE wac.asset_type = ? AND wac.asset_id = ?
                       AND wc.branch = ? AND wc.seq <= ?
                     ORDER BY wc.seq DESC",
                )
                .bind(asset_type.as_str())
                .bind(asset_id)
                .bind(branch)
                .bind(max_seq)
                .fetch_all(&self.pool)
                .await
                .map_err(db_error)?
            }
            None => sqlx::query(
                "SELECT wac.commit_id, u.email AS author_email, wc.message, wc.created_at,
                            wac.action, before_b.canonical_json AS before_json,
                            after_b.canonical_json AS after_json
                     FROM workspace_asset_changes wac
                     INNER JOIN workspace_commits wc ON wc.id = wac.commit_id
                     INNER JOIN users u ON u.id = wc.author_id
                     LEFT JOIN asset_blobs before_b ON before_b.hash = wac.before_blob_hash
                     LEFT JOIN asset_blobs after_b ON after_b.hash = wac.after_blob_hash
                     WHERE wac.asset_type = ? AND wac.asset_id = ?
                     ORDER BY wc.seq DESC",
            )
            .bind(asset_type.as_str())
            .bind(asset_id)
            .fetch_all(&self.pool)
            .await
            .map_err(db_error)?,
        };

        rows.iter()
            .map(|row| {
                let action_raw: String = row.try_get("action").map_err(db_error)?;
                Ok(AssetChangeHistoryRow {
                    commit_id: row.try_get("commit_id").map_err(db_error)?,
                    author_email: row.try_get("author_email").map_err(db_error)?,
                    message: row.try_get("message").map_err(db_error)?,
                    created_at: row.try_get("created_at").map_err(db_error)?,
                    action: action_raw
                        .parse::<ChangeAction>()
                        .map_err(decode_api_err)
                        .map_err(db_error)?,
                    before_canonical_json: row.try_get("before_json").map_err(db_error)?,
                    after_canonical_json: row.try_get("after_json").map_err(db_error)?,
                })
            })
            .collect()
    }

    async fn list_head_assets(&self) -> Result<Vec<MaterializedAssetRow>, ApiError> {
        let rows = sqlx::query(
            "SELECT id, 'dataset' AS asset_type, name, definition_json, blob_hash,
                    head_commit_id, NULL AS published_commit_id, updated_by, updated_at
             FROM datasets
             UNION ALL
             SELECT id, 'metric' AS asset_type, name, definition_json, blob_hash,
                    head_commit_id, NULL AS published_commit_id, updated_by, updated_at
             FROM metrics
             UNION ALL
             SELECT id, 'chart' AS asset_type, name, definition_json, blob_hash,
                    head_commit_id, NULL AS published_commit_id, updated_by, updated_at
             FROM charts
             UNION ALL
             SELECT id, 'dashboard' AS asset_type, name, definition_json, blob_hash,
                    head_commit_id, published_commit_id, updated_by, updated_at
             FROM dashboards
             ORDER BY asset_type ASC, name ASC, id ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;

        rows.iter()
            .map(|row| materialized_asset_from_row(row).map_err(db_error))
            .collect()
    }

    async fn get_head_asset(
        &self,
        asset_type: AssetKind,
        id: &str,
    ) -> Result<Option<MaterializedAssetRow>, ApiError> {
        let query = match asset_type {
            AssetKind::Dataset => {
                "SELECT id, 'dataset' AS asset_type, name, definition_json, blob_hash,
                        head_commit_id, NULL AS published_commit_id, updated_by, updated_at
                 FROM datasets WHERE id = ?"
            }
            AssetKind::Metric => {
                "SELECT id, 'metric' AS asset_type, name, definition_json, blob_hash,
                        head_commit_id, NULL AS published_commit_id, updated_by, updated_at
                 FROM metrics WHERE id = ?"
            }
            AssetKind::Chart => {
                "SELECT id, 'chart' AS asset_type, name, definition_json, blob_hash,
                        head_commit_id, NULL AS published_commit_id, updated_by, updated_at
                 FROM charts WHERE id = ?"
            }
            AssetKind::Dashboard => {
                "SELECT id, 'dashboard' AS asset_type, name, definition_json, blob_hash,
                        head_commit_id, published_commit_id, updated_by, updated_at
                 FROM dashboards WHERE id = ?"
            }
        };

        let row = sqlx::query(query)
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(db_error)?;

        row.map(|r| materialized_asset_from_row(&r).map_err(db_error))
            .transpose()
    }

    async fn set_dashboard_published_commit(
        &self,
        dashboard_id: &str,
        commit_id: Option<&str>,
        updated_at: &str,
    ) -> Result<Option<MaterializedAssetRow>, ApiError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;

        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM dashboards WHERE id = ?)")
                .bind(dashboard_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(db_error)?;
        if !exists {
            return Ok(None);
        }

        if let Some(cid) = commit_id {
            let commit_exists: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workspace_commits WHERE id = ?)")
                    .bind(cid)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(db_error)?;
            if !commit_exists {
                return Err(ApiError::new(
                    404,
                    ErrorCode::NotFound,
                    format!("commit not found: {cid}"),
                ));
            }
            let in_tree: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                     SELECT 1 FROM commit_tree_entries
                     WHERE commit_id = ? AND asset_type = 'dashboard' AND asset_id = ?
                 )",
            )
            .bind(cid)
            .bind(dashboard_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db_error)?;
            if !in_tree {
                return Err(ApiError::new(
                    400,
                    ErrorCode::ValidationError,
                    format!("dashboard '{dashboard_id}' does not exist in commit '{cid}'"),
                ));
            }
        }

        sqlx::query(
            "UPDATE dashboards
             SET published_commit_id = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(commit_id)
        .bind(updated_at)
        .bind(dashboard_id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        let row = sqlx::query(
            "SELECT id, 'dashboard' AS asset_type, name, definition_json, blob_hash,
                    head_commit_id, published_commit_id, updated_by, updated_at
             FROM dashboards WHERE id = ?",
        )
        .bind(dashboard_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_error)?;

        tx.commit().await.map_err(db_error)?;
        row.map(|r| materialized_asset_from_row(&r).map_err(db_error))
            .transpose()
    }

    async fn list_published_dashboard_rows(&self) -> Result<Vec<MaterializedAssetRow>, ApiError> {
        let rows = sqlx::query(
            "SELECT d.id,
                    'dashboard' AS asset_type,
                    COALESCE(json_extract(b.canonical_json, '$.title'), d.name) AS name,
                    COALESCE(b.canonical_json, d.definition_json) AS definition_json,
                    COALESCE(b.hash, d.blob_hash) AS blob_hash,
                    d.head_commit_id,
                    d.published_commit_id,
                    d.updated_by,
                    d.updated_at
             FROM dashboards d
             LEFT JOIN commit_tree_entries cte
               ON cte.commit_id = d.published_commit_id
              AND cte.asset_type = 'dashboard'
              AND cte.asset_id = d.id
             LEFT JOIN asset_blobs b
               ON b.hash = cte.blob_hash
             WHERE d.published_commit_id IS NOT NULL
             ORDER BY d.updated_at DESC, d.id DESC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;

        rows.iter()
            .map(|row| materialized_asset_from_row(row).map_err(db_error))
            .collect()
    }

    async fn list_datasets_referencing_connector(
        &self,
        connector_id: &str,
    ) -> Result<Vec<String>, ApiError> {
        sqlx::query_scalar::<_, String>(
            "SELECT id FROM (
                 SELECT id FROM datasets WHERE connector_id = ?
                 UNION
                 SELECT cte.asset_id AS id
                 FROM dashboards d
                 INNER JOIN commit_tree_entries cte
                   ON cte.commit_id = d.published_commit_id
                  AND cte.asset_type = 'dataset'
                 INNER JOIN asset_blobs b
                   ON b.hash = cte.blob_hash
                 WHERE d.published_commit_id IS NOT NULL
                   AND json_extract(b.canonical_json, '$.connectorId') = ?
             )
             ORDER BY id ASC",
        )
        .bind(connector_id)
        .bind(connector_id)
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)
    }
}

// ---------------------------------------------------------------------------
// Spec 02 — `DbtRepo` and `ContractRepo` implementations.
// ---------------------------------------------------------------------------

fn dbt_project_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<DbtProjectRecord, ApiError> {
    let source_mode_str: String = row.try_get("source_mode").map_err(db_error)?;
    let allow_net: i64 = row.try_get("allow_network_packages").map_err(db_error)?;
    Ok(DbtProjectRecord {
        id: row.try_get("id").map_err(db_error)?,
        name: row.try_get("name").map_err(db_error)?,
        source_mode: source_mode_str.parse::<DbtSourceMode>()?,
        local_path: row.try_get("local_path").map_err(db_error)?,
        bundle_hash: row.try_get("bundle_hash").map_err(db_error)?,
        dbt_project_name: row.try_get("dbt_project_name").map_err(db_error)?,
        target_connector_id: row.try_get("target_connector_id").map_err(db_error)?,
        target_schema: row.try_get("target_schema").map_err(db_error)?,
        threads: row.try_get("threads").map_err(db_error)?,
        timeout_secs: row.try_get("timeout_secs").map_err(db_error)?,
        allow_network_packages: allow_net != 0,
        last_manifest_hash: row.try_get("last_manifest_hash").map_err(db_error)?,
        last_manifest_at: row.try_get("last_manifest_at").map_err(db_error)?,
        description: row.try_get("description").map_err(db_error)?,
        owner_id: row.try_get("owner_id").map_err(db_error)?,
        created_by: row.try_get("created_by").map_err(db_error)?,
        created_at: row.try_get("created_at").map_err(db_error)?,
        updated_at: row.try_get("updated_at").map_err(db_error)?,
    })
}

fn dbt_run_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<DbtRunRecord, ApiError> {
    let cmd_str: String = row.try_get("command").map_err(db_error)?;
    let status_str: String = row.try_get("status").map_err(db_error)?;
    let full_refresh: i64 = row.try_get("full_refresh").map_err(db_error)?;
    let cancel_req: i64 = row.try_get("cancel_requested").map_err(db_error)?;
    Ok(DbtRunRecord {
        id: row.try_get("id").map_err(db_error)?,
        project_id: row.try_get("project_id").map_err(db_error)?,
        run_seq: row.try_get("run_seq").map_err(db_error)?,
        command: cmd_str.parse::<DbtCommand>()?,
        select_expr: row.try_get("select_expr").map_err(db_error)?,
        exclude_expr: row.try_get("exclude_expr").map_err(db_error)?,
        full_refresh: full_refresh != 0,
        timeout_secs: row.try_get("timeout_secs").map_err(db_error)?,
        status: status_str.parse::<DbtRunStatus>()?,
        cancel_requested: cancel_req != 0,
        worker_id: row.try_get("worker_id").map_err(db_error)?,
        heartbeat_at: row.try_get("heartbeat_at").map_err(db_error)?,
        models_succeeded: row.try_get("models_succeeded").map_err(db_error)?,
        models_failed: row.try_get("models_failed").map_err(db_error)?,
        tests_passed: row.try_get("tests_passed").map_err(db_error)?,
        tests_failed: row.try_get("tests_failed").map_err(db_error)?,
        log_tail: row.try_get("log_tail").map_err(db_error)?,
        error_summary: row.try_get("error_summary").map_err(db_error)?,
        triggered_by: row.try_get("triggered_by").map_err(db_error)?,
        started_at: row.try_get("started_at").map_err(db_error)?,
        finished_at: row.try_get("finished_at").map_err(db_error)?,
        created_at: row.try_get("created_at").map_err(db_error)?,
    })
}

fn dbt_node_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<DbtNodeRecord, ApiError> {
    let rt_str: String = row.try_get("resource_type").map_err(db_error)?;
    let tags_json: String = row.try_get("tags_json").map_err(db_error)?;
    let depends_json: String = row.try_get("depends_on_json").map_err(db_error)?;
    let contract_enforced: i64 = row.try_get("contract_enforced").map_err(db_error)?;
    let tags: Vec<String> = serde_json::from_str(&tags_json).map_err(|e| {
        ApiError::new(
            500,
            ErrorCode::InternalError,
            format!("corrupt dbt_nodes.tags_json: {e}"),
        )
    })?;
    let depends_on: Vec<String> = serde_json::from_str(&depends_json).map_err(|e| {
        ApiError::new(
            500,
            ErrorCode::InternalError,
            format!("corrupt dbt_nodes.depends_on_json: {e}"),
        )
    })?;
    Ok(DbtNodeRecord {
        project_id: row.try_get("project_id").map_err(db_error)?,
        unique_id: row.try_get("unique_id").map_err(db_error)?,
        resource_type: rt_str.parse::<DbtResourceType>()?,
        package_name: row.try_get("package_name").map_err(db_error)?,
        name: row.try_get("name").map_err(db_error)?,
        database_name: row.try_get("database_name").map_err(db_error)?,
        schema_name: row.try_get("schema_name").map_err(db_error)?,
        relation_name: row.try_get("relation_name").map_err(db_error)?,
        materialization: row.try_get("materialization").map_err(db_error)?,
        description: row.try_get("description").map_err(db_error)?,
        tags,
        contract_enforced: contract_enforced != 0,
        raw_sql: row.try_get("raw_sql").map_err(db_error)?,
        compiled_sql: row.try_get("compiled_sql").map_err(db_error)?,
        depends_on,
        updated_at: row.try_get("updated_at").map_err(db_error)?,
    })
}

fn dbt_node_column_from_row(
    row: &sqlx::sqlite::SqliteRow,
) -> Result<DbtNodeColumnRecord, ApiError> {
    let not_null: i64 = row.try_get("not_null").map_err(db_error)?;
    let is_unique: i64 = row.try_get("is_unique").map_err(db_error)?;
    let accepted_json: Option<String> = row.try_get("accepted_values_json").map_err(db_error)?;
    let accepted_values = accepted_json
        .map(|s| {
            serde_json::from_str::<Vec<String>>(&s).map_err(|e| {
                ApiError::new(
                    500,
                    ErrorCode::InternalError,
                    format!("corrupt dbt_node_columns.accepted_values_json: {e}"),
                )
            })
        })
        .transpose()?;
    Ok(DbtNodeColumnRecord {
        project_id: row.try_get("project_id").map_err(db_error)?,
        unique_id: row.try_get("unique_id").map_err(db_error)?,
        column_name: row.try_get("column_name").map_err(db_error)?,
        ordinal: row.try_get("ordinal").map_err(db_error)?,
        data_type: row.try_get("data_type").map_err(db_error)?,
        description: row.try_get("description").map_err(db_error)?,
        not_null: not_null != 0,
        is_unique: is_unique != 0,
        accepted_values,
    })
}

fn dbt_run_node_result_from_row(
    row: &sqlx::sqlite::SqliteRow,
) -> Result<DbtRunNodeResultRecord, ApiError> {
    Ok(DbtRunNodeResultRecord {
        run_id: row.try_get("run_id").map_err(db_error)?,
        unique_id: row.try_get("unique_id").map_err(db_error)?,
        resource_type: row.try_get("resource_type").map_err(db_error)?,
        status: row.try_get("status").map_err(db_error)?,
        execution_time_ms: row.try_get("execution_time_ms").map_err(db_error)?,
        rows_affected: row.try_get("rows_affected").map_err(db_error)?,
        failures: row.try_get("failures").map_err(db_error)?,
        message: row.try_get("message").map_err(db_error)?,
    })
}

async fn project_run_definition(
    tx: &mut Tx<'_>,
    project: &DbtProjectRecord,
) -> Result<String, ApiError> {
    let settings = history::project_definition(tx, project).await?;
    history::run_definition(tx, None, &project.target_connector_id, settings).await
}

async fn ensure_no_active_dbt_run(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    project_id: &str,
) -> Result<(), ApiError> {
    let active: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM dbt_runs WHERE project_id = ? AND status IN ('queued', 'running')",
    )
    .bind(project_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(db_error)?;
    if active > 0 {
        return Err(ApiError::new(
            409,
            ErrorCode::DbtAlreadyRunning,
            "a dbt run is already queued or running for this project",
        ));
    }
    Ok(())
}

/// Queues a `dbt` run. `fire` is the schedule fire and the attempt that ask for it.
pub(crate) async fn insert_dbt_run(
    tx: &mut Tx<'_>,
    req: &NewDbtRun,
    fire: Option<(&str, i64)>,
) -> Result<DbtRunRecord, ApiError> {
    let Some(project) = live_project(&mut **tx, &req.project_id).await? else {
        return Err(ApiError::new(
            404,
            ErrorCode::NotFound,
            "dbt project not found",
        ));
    };
    let definition_json = project_run_definition(tx, &project).await?;

    ensure_no_active_dbt_run(tx, &req.project_id).await?;

    let next_seq: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(run_seq), 0) + 1 FROM dbt_runs WHERE project_id = ?",
    )
    .bind(&req.project_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(db_error)?;

    let run = DbtRunRecord {
        id: req.id.clone(),
        project_id: req.project_id.clone(),
        run_seq: next_seq,
        command: req.command,
        select_expr: req.select_expr.clone(),
        exclude_expr: req.exclude_expr.clone(),
        full_refresh: req.full_refresh,
        timeout_secs: req.timeout_secs,
        status: DbtRunStatus::Queued,
        cancel_requested: false,
        worker_id: None,
        heartbeat_at: None,
        models_succeeded: 0,
        models_failed: 0,
        tests_passed: 0,
        tests_failed: 0,
        log_tail: String::new(),
        error_summary: None,
        triggered_by: req.triggered_by.clone(),
        started_at: None,
        finished_at: None,
        created_at: req.created_at.clone(),
    };

    let insert_res = sqlx::query(
        "INSERT INTO dbt_runs (
            id, project_id, run_seq, command, select_expr, exclude_expr,
            full_refresh, timeout_secs, status, cancel_requested,
            worker_id, heartbeat_at, models_succeeded, models_failed,
            tests_passed, tests_failed, log_tail, error_summary,
            triggered_by, started_at, finished_at, created_at, definition_json,
            schedule_fire_id, schedule_attempt
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&run.id)
    .bind(&run.project_id)
    .bind(run.run_seq)
    .bind(run.command.as_str())
    .bind(&run.select_expr)
    .bind(&run.exclude_expr)
    .bind(i64::from(run.full_refresh))
    .bind(run.timeout_secs)
    .bind(run.status.as_str())
    .bind(0i64)
    .bind(&run.worker_id)
    .bind(&run.heartbeat_at)
    .bind(0i64)
    .bind(0i64)
    .bind(0i64)
    .bind(0i64)
    .bind(&run.log_tail)
    .bind(&run.error_summary)
    .bind(&run.triggered_by)
    .bind(&run.started_at)
    .bind(&run.finished_at)
    .bind(&run.created_at)
    .bind(definition_json)
    .bind(fire.map(|(id, _)| id))
    .bind(fire.map(|(_, attempt)| attempt))
    .execute(&mut **tx)
    .await;

    if let Err(err) = insert_res {
        let msg = err.to_string();
        if msg.contains("idx_dbt_runs_one_active") || msg.contains("UNIQUE constraint") {
            return Err(ApiError::new(
                409,
                ErrorCode::DbtAlreadyRunning,
                "a dbt run is already queued or running for this project",
            ));
        }
        return Err(db_error(err));
    }

    Ok(run)
}

#[async_trait]
impl DbtRepo for SqliteStore {
    async fn create_dbt_project(&self, project: &DbtProjectRecord) -> Result<(), ApiError> {
        let mut tx = self.begin_write().await?;
        history::ensure_connector_live(&mut tx, &project.target_connector_id).await?;
        sqlx::query(
            "INSERT INTO dbt_projects (
                id, name, source_mode, local_path, bundle_hash, dbt_project_name,
                target_connector_id, target_schema, threads, timeout_secs,
                allow_network_packages, last_manifest_hash, last_manifest_at,
                created_by, created_at, updated_at, description, owner_id
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&project.id)
        .bind(&project.name)
        .bind(project.source_mode.as_str())
        .bind(&project.local_path)
        .bind(&project.bundle_hash)
        .bind(&project.dbt_project_name)
        .bind(&project.target_connector_id)
        .bind(&project.target_schema)
        .bind(project.threads)
        .bind(project.timeout_secs)
        .bind(i64::from(project.allow_network_packages))
        .bind(&project.last_manifest_hash)
        .bind(&project.last_manifest_at)
        .bind(&project.created_by)
        .bind(&project.created_at)
        .bind(&project.updated_at)
        .bind(&project.description)
        .bind(&project.owner_id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        let definition = history::project_definition(&mut tx, project).await?;
        history::record(
            &mut tx,
            &project.created_by,
            "dbt_project.create",
            "dbt_project",
            &project.id,
            history::full(definition),
        )
        .await?;
        tx.commit().await.map_err(db_error)
    }

    async fn get_dbt_project(&self, id: &str) -> Result<Option<DbtProjectRecord>, ApiError> {
        live_project(&self.pool, id).await
    }

    async fn list_dbt_projects(&self) -> Result<Vec<DbtProjectRecord>, ApiError> {
        let rows = sqlx::query(
            "SELECT * FROM dbt_projects WHERE deleted_at IS NULL ORDER BY created_at ASC, id ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;
        rows.iter().map(dbt_project_from_row).collect()
    }

    async fn list_dbt_project_summaries(&self) -> Result<Vec<DbtProjectSummary>, ApiError> {
        let rows = sqlx::query(
            "SELECT
                p.*,
                COALESCE(c.type, 'unknown') AS target_connector_type,
                (SELECT COUNT(*) FROM dbt_nodes n WHERE n.project_id = p.id) AS node_count,
                (SELECT r.status FROM dbt_runs r
                 WHERE r.project_id = p.id
                 ORDER BY r.run_seq DESC
                 LIMIT 1) AS last_run_status
             FROM dbt_projects p
             LEFT JOIN connectors c ON c.id = p.target_connector_id AND c.deleted_at IS NULL
             WHERE p.deleted_at IS NULL
             ORDER BY p.created_at ASC, p.id ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;

        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(DbtProjectSummary {
                project: dbt_project_from_row(row)?,
                target_connector_type: row.try_get("target_connector_type").map_err(db_error)?,
                node_count: row.try_get("node_count").map_err(db_error)?,
                last_run_status: row.try_get("last_run_status").map_err(db_error)?,
            });
        }
        Ok(out)
    }

    async fn update_dbt_project(
        &self,
        project: &DbtProjectRecord,
        actor_id: &str,
    ) -> Result<bool, ApiError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;
        ensure_no_active_dbt_run(&mut tx, &project.id).await?;
        let Some(before) = live_project(&mut *tx, &project.id).await? else {
            return Ok(false);
        };
        history::ensure_connector_live(&mut tx, &project.target_connector_id).await?;

        sqlx::query(
            "UPDATE dbt_projects
             SET name = ?, source_mode = ?, local_path = ?, bundle_hash = ?,
                 dbt_project_name = ?, target_connector_id = ?, target_schema = ?,
                 threads = ?, timeout_secs = ?, allow_network_packages = ?,
                 last_manifest_hash = ?, last_manifest_at = ?, description = ?, owner_id = ?,
                 updated_at = ?
             WHERE id = ? AND deleted_at IS NULL",
        )
        .bind(&project.name)
        .bind(project.source_mode.as_str())
        .bind(&project.local_path)
        .bind(&project.bundle_hash)
        .bind(&project.dbt_project_name)
        .bind(&project.target_connector_id)
        .bind(&project.target_schema)
        .bind(project.threads)
        .bind(project.timeout_secs)
        .bind(i64::from(project.allow_network_packages))
        .bind(&project.last_manifest_hash)
        .bind(&project.last_manifest_at)
        .bind(&project.description)
        .bind(&project.owner_id)
        .bind(&project.updated_at)
        .bind(&project.id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        let old = history::project_definition(&mut tx, &before).await?;
        let new = history::project_definition(&mut tx, project).await?;
        let changes = history::changes(&old, &new);
        if !changes.is_empty() {
            history::record(
                &mut tx,
                actor_id,
                "dbt_project.update",
                "dbt_project",
                &project.id,
                json!({ "name": project.name, "changes": changes, "passwordChanged": false }),
            )
            .await?;
        }
        tx.commit().await.map_err(db_error)?;
        Ok(true)
    }

    async fn record_dbt_bundle_upload(
        &self,
        project_id: &str,
        bundle_hash: &str,
        dbt_project_name: &str,
        mut details: serde_json::Value,
        actor_id: &str,
        replace_files: Box<dyn FnOnce() -> Result<(), ApiError> + Send>,
    ) -> Result<bool, ApiError> {
        let mut tx = self.begin_write().await?;
        ensure_no_active_dbt_run(&mut tx, project_id).await?;
        let Some(before) = live_project(&mut *tx, project_id).await? else {
            return Ok(false);
        };
        sqlx::query(
            "UPDATE dbt_projects
             SET bundle_hash = ?, dbt_project_name = ?,
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ? AND deleted_at IS NULL",
        )
        .bind(bundle_hash)
        .bind(dbt_project_name)
        .bind(project_id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        // The hash is listed even if it is the same: the upload itself is the event.
        let mut changes = vec![history::change(
            "bundleHash",
            json!(before.bundle_hash),
            json!(bundle_hash),
        )];
        if before.dbt_project_name.as_deref() != Some(dbt_project_name) {
            changes.push(history::change(
                "dbtProjectName",
                json!(before.dbt_project_name),
                json!(dbt_project_name),
            ));
        }
        details["name"] = json!(before.name);
        details["bundleHash"] = json!(bundle_hash);
        details["changes"] = json!(changes);
        history::record(
            &mut tx,
            actor_id,
            "dbt_project.upload_bundle",
            "dbt_project",
            project_id,
            details,
        )
        .await?;
        // Last, so that every failure before it leaves the files unchanged.
        replace_files()?;
        tx.commit().await.map_err(db_error)?;
        Ok(true)
    }

    async fn delete_dbt_project(&self, id: &str, actor_id: &str) -> Result<bool, ApiError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;
        ensure_no_active_dbt_run(&mut tx, id).await?;

        let Some(project) = live_project(&mut *tx, id).await? else {
            return Ok(false);
        };
        schedule::ensure_unused(&mut tx, RunKind::Dbt, id).await?;
        let definition = history::project_definition(&mut tx, &project).await?;
        sqlx::query("DELETE FROM dbt_nodes WHERE project_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        history::mark_deleted(&mut tx, "dbt_projects", id).await?;
        history::record(
            &mut tx,
            actor_id,
            "dbt_project.delete",
            "dbt_project",
            id,
            history::full(definition),
        )
        .await?;
        tx.commit().await.map_err(db_error)?;
        Ok(true)
    }

    async fn list_dbt_projects_for_connector(
        &self,
        connector_id: &str,
    ) -> Result<Vec<String>, ApiError> {
        sqlx::query_scalar::<_, String>(
            "SELECT id FROM dbt_projects
             WHERE target_connector_id = ? AND deleted_at IS NULL ORDER BY id ASC",
        )
        .bind(connector_id)
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)
    }

    async fn count_dbt_nodes(&self, project_id: &str) -> Result<i64, ApiError> {
        sqlx::query_scalar("SELECT COUNT(*) FROM dbt_nodes WHERE project_id = ?")
            .bind(project_id)
            .fetch_one(&self.pool)
            .await
            .map_err(db_error)
    }

    async fn has_active_dbt_run(&self, project_id: &str) -> Result<bool, ApiError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM dbt_runs WHERE project_id = ? AND status IN ('queued', 'running')",
        )
        .bind(project_id)
        .fetch_one(&self.pool)
        .await
        .map_err(db_error)?;
        Ok(count > 0)
    }

    async fn record_artifact_import_snapshot(
        &self,
        project_id: &str,
        manifest_hash: &str,
        schema_version: &str,
        imported_at: &str,
        triggered_by: &str,
        nodes: &[DbtNodeRecord],
        columns: &[DbtNodeColumnRecord],
        run_results: &[DbtRunNodeResultRecord],
    ) -> Result<DbtRunRecord, ApiError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;

        let Some(project) = live_project(&mut *tx, project_id).await? else {
            return Err(ApiError::new(
                404,
                ErrorCode::NotFound,
                "dbt project not found",
            ));
        };
        let definition_json = project_run_definition(&mut tx, &project).await?;
        let old_node_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM dbt_nodes WHERE project_id = ?")
                .bind(project_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(db_error)?;

        ensure_no_active_dbt_run(&mut tx, project_id).await?;

        let next_seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(run_seq), 0) + 1 FROM dbt_runs WHERE project_id = ?",
        )
        .bind(project_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db_error)?;

        let (models_succeeded, models_failed, tests_passed, tests_failed) =
            tally_run_node_results(run_results);

        let run_id = uuid::Uuid::new_v4().to_string();
        let run = DbtRunRecord {
            id: run_id.clone(),
            project_id: project_id.to_string(),
            run_seq: next_seq,
            command: DbtCommand::ArtifactImport,
            select_expr: None,
            exclude_expr: None,
            full_refresh: false,
            timeout_secs: project.timeout_secs,
            status: DbtRunStatus::Success,
            cancel_requested: false,
            worker_id: None,
            heartbeat_at: None,
            models_succeeded,
            models_failed,
            tests_passed,
            tests_failed,
            log_tail: String::new(),
            error_summary: None,
            triggered_by: triggered_by.to_string(),
            started_at: Some(imported_at.to_string()),
            finished_at: Some(imported_at.to_string()),
            created_at: imported_at.to_string(),
        };

        sqlx::query(
            "INSERT INTO dbt_runs (
                id, project_id, run_seq, command, select_expr, exclude_expr,
                full_refresh, timeout_secs, status, cancel_requested,
                worker_id, heartbeat_at, models_succeeded, models_failed,
                tests_passed, tests_failed, log_tail, error_summary,
                triggered_by, started_at, finished_at, created_at, definition_json
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&run.id)
        .bind(&run.project_id)
        .bind(run.run_seq)
        .bind(run.command.as_str())
        .bind(&run.select_expr)
        .bind(&run.exclude_expr)
        .bind(i64::from(run.full_refresh))
        .bind(run.timeout_secs)
        .bind(run.status.as_str())
        .bind(i64::from(run.cancel_requested))
        .bind(&run.worker_id)
        .bind(&run.heartbeat_at)
        .bind(run.models_succeeded)
        .bind(run.models_failed)
        .bind(run.tests_passed)
        .bind(run.tests_failed)
        .bind(&run.log_tail)
        .bind(&run.error_summary)
        .bind(&run.triggered_by)
        .bind(&run.started_at)
        .bind(&run.finished_at)
        .bind(&run.created_at)
        .bind(definition_json)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        sqlx::query("DELETE FROM dbt_nodes WHERE project_id = ?")
            .bind(project_id)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;

        for node in nodes {
            let tags_json = serde_json::to_string(&node.tags).map_err(|e| {
                ApiError::new(
                    500,
                    ErrorCode::InternalError,
                    format!("failed to serialize dbt node tags: {e}"),
                )
            })?;
            let depends_json = serde_json::to_string(&node.depends_on).map_err(|e| {
                ApiError::new(
                    500,
                    ErrorCode::InternalError,
                    format!("failed to serialize dbt node depends_on: {e}"),
                )
            })?;
            sqlx::query(
                "INSERT INTO dbt_nodes (
                    project_id, unique_id, resource_type, package_name, name,
                    database_name, schema_name, relation_name, materialization,
                    description, tags_json, contract_enforced, raw_sql, compiled_sql,
                    depends_on_json, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(project_id)
            .bind(&node.unique_id)
            .bind(node.resource_type.as_str())
            .bind(&node.package_name)
            .bind(&node.name)
            .bind(&node.database_name)
            .bind(&node.schema_name)
            .bind(&node.relation_name)
            .bind(&node.materialization)
            .bind(&node.description)
            .bind(&tags_json)
            .bind(i64::from(node.contract_enforced))
            .bind(&node.raw_sql)
            .bind(&node.compiled_sql)
            .bind(&depends_json)
            .bind(&node.updated_at)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        }

        for col in columns {
            let accepted_json = col
                .accepted_values
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|e| {
                    ApiError::new(
                        500,
                        ErrorCode::InternalError,
                        format!("failed to serialize accepted_values: {e}"),
                    )
                })?;
            sqlx::query(
                "INSERT INTO dbt_node_columns (
                    project_id, unique_id, column_name, ordinal, data_type,
                    description, not_null, is_unique, accepted_values_json
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(project_id)
            .bind(&col.unique_id)
            .bind(&col.column_name)
            .bind(col.ordinal)
            .bind(&col.data_type)
            .bind(&col.description)
            .bind(i64::from(col.not_null))
            .bind(i64::from(col.is_unique))
            .bind(&accepted_json)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        }

        for res in run_results {
            sqlx::query(
                "INSERT INTO dbt_run_node_results (
                    run_id, unique_id, resource_type, status,
                    execution_time_ms, rows_affected, failures, message
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&run_id)
            .bind(&res.unique_id)
            .bind(&res.resource_type)
            .bind(&res.status)
            .bind(res.execution_time_ms)
            .bind(res.rows_affected)
            .bind(res.failures)
            .bind(&res.message)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        }

        sqlx::query(
            "UPDATE dbt_projects
             SET last_manifest_hash = ?, last_manifest_at = ?, updated_at = ?
             WHERE id = ? AND deleted_at IS NULL",
        )
        .bind(manifest_hash)
        .bind(imported_at)
        .bind(imported_at)
        .bind(project_id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        history::record(
            &mut tx,
            triggered_by,
            "dbt_project.import_artifacts",
            "dbt_project",
            project_id,
            json!({
                "name": project.name,
                "runId": run_id,
                "schemaVersion": schema_version,
                "nodeCount": nodes.len(),
                "changes": [history::change(
                    "nodeCount",
                    json!(old_node_count),
                    json!(nodes.len()),
                )],
            }),
        )
        .await?;

        tx.commit().await.map_err(db_error)?;
        Ok(run)
    }

    async fn list_dbt_nodes(
        &self,
        project_id: &str,
    ) -> Result<
        Vec<(
            DbtNodeRecord,
            Vec<DbtNodeColumnRecord>,
            Option<DbtRunNodeResultRecord>,
        )>,
        ApiError,
    > {
        let node_rows = sqlx::query(
            "SELECT * FROM dbt_nodes WHERE project_id = ? ORDER BY resource_type ASC, unique_id ASC",
        )
        .bind(project_id)
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;

        let col_rows = sqlx::query(
            "SELECT * FROM dbt_node_columns WHERE project_id = ? ORDER BY unique_id ASC, ordinal ASC, column_name ASC",
        )
        .bind(project_id)
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;

        let mut cols_by_node: HashMap<String, Vec<DbtNodeColumnRecord>> = HashMap::new();
        for row in &col_rows {
            let col = dbt_node_column_from_row(row)?;
            cols_by_node
                .entry(col.unique_id.clone())
                .or_default()
                .push(col);
        }

        let latest_run_id: Option<String> = sqlx::query_scalar(
            "SELECT r.id FROM dbt_runs r
             WHERE r.project_id = ?
               AND EXISTS (SELECT 1 FROM dbt_run_node_results nr WHERE nr.run_id = r.id)
             ORDER BY r.run_seq DESC
             LIMIT 1",
        )
        .bind(project_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db_error)?;

        let mut results_by_node: HashMap<String, DbtRunNodeResultRecord> = HashMap::new();
        if let Some(run_id) = latest_run_id {
            let res_rows = sqlx::query("SELECT * FROM dbt_run_node_results WHERE run_id = ?")
                .bind(&run_id)
                .fetch_all(&self.pool)
                .await
                .map_err(db_error)?;
            for row in &res_rows {
                let r = dbt_run_node_result_from_row(row)?;
                results_by_node.insert(r.unique_id.clone(), r);
            }
        }

        let mut out = Vec::with_capacity(node_rows.len());
        for row in &node_rows {
            let node = dbt_node_from_row(row)?;
            let cols = cols_by_node.remove(&node.unique_id).unwrap_or_default();
            let last_res = results_by_node.remove(&node.unique_id);
            out.push((node, cols, last_res));
        }
        Ok(out)
    }

    async fn get_dbt_node(
        &self,
        project_id: &str,
        unique_id: &str,
    ) -> Result<Option<(DbtNodeRecord, Vec<DbtNodeColumnRecord>)>, ApiError> {
        let row = sqlx::query("SELECT * FROM dbt_nodes WHERE project_id = ? AND unique_id = ?")
            .bind(project_id)
            .bind(unique_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(db_error)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let node = dbt_node_from_row(&row)?;
        let col_rows = sqlx::query(
            "SELECT * FROM dbt_node_columns
             WHERE project_id = ? AND unique_id = ?
             ORDER BY ordinal ASC, column_name ASC",
        )
        .bind(project_id)
        .bind(unique_id)
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;
        let cols = col_rows
            .iter()
            .map(dbt_node_column_from_row)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Some((node, cols)))
    }

    async fn list_dbt_runs(
        &self,
        project_id: &str,
        limit: i64,
    ) -> Result<Vec<DbtRunRecord>, ApiError> {
        let rows = sqlx::query(
            "SELECT * FROM dbt_runs WHERE project_id = ? ORDER BY run_seq DESC LIMIT ?",
        )
        .bind(project_id)
        .bind(limit.max(1))
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;
        rows.iter().map(dbt_run_from_row).collect()
    }

    async fn get_dbt_run(
        &self,
        run_id: &str,
    ) -> Result<Option<(DbtRunRecord, Vec<DbtRunNodeResultRecord>)>, ApiError> {
        let row = sqlx::query(
            "SELECT * FROM dbt_runs WHERE id = ? AND project_id IN
                 (SELECT id FROM dbt_projects WHERE deleted_at IS NULL)",
        )
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db_error)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let run = dbt_run_from_row(&row)?;
        let res_rows = sqlx::query(
            "SELECT * FROM dbt_run_node_results WHERE run_id = ? ORDER BY unique_id ASC",
        )
        .bind(run_id)
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;
        let results = res_rows
            .iter()
            .map(dbt_run_node_result_from_row)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Some((run, results)))
    }

    async fn enqueue_dbt_run(&self, req: &NewDbtRun) -> Result<DbtRunRecord, ApiError> {
        let mut tx = self.begin_write().await?;
        let run = insert_dbt_run(&mut tx, req, None).await?;
        tx.commit().await.map_err(db_error)?;
        Ok(run)
    }

    async fn claim_next_dbt_run(
        &self,
        worker_id: &str,
        now: &str,
    ) -> Result<Option<DbtRunRecord>, ApiError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;

        let next_id: Option<String> = sqlx::query_scalar(
            "SELECT id FROM dbt_runs
             WHERE status = 'queued' AND cancel_requested = 0
             ORDER BY created_at ASC, run_seq ASC
             LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_error)?;

        let Some(run_id) = next_id else {
            tx.commit().await.map_err(db_error)?;
            return Ok(None);
        };

        let updated = sqlx::query(
            "UPDATE dbt_runs
             SET status = 'running', worker_id = ?, heartbeat_at = ?, started_at = ?
             WHERE id = ? AND status = 'queued'",
        )
        .bind(worker_id)
        .bind(now)
        .bind(now)
        .bind(&run_id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        if updated.rows_affected() == 0 {
            tx.commit().await.map_err(db_error)?;
            return Ok(None);
        }

        let row = sqlx::query("SELECT * FROM dbt_runs WHERE id = ?")
            .bind(&run_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db_error)?;
        let run = dbt_run_from_row(&row)?;
        tx.commit().await.map_err(db_error)?;
        Ok(Some(run))
    }

    async fn heartbeat_dbt_run(
        &self,
        run_id: &str,
        worker_id: &str,
        now: &str,
    ) -> Result<bool, ApiError> {
        let res = sqlx::query(
            "UPDATE dbt_runs
             SET heartbeat_at = ?
             WHERE id = ? AND status = 'running' AND worker_id = ?",
        )
        .bind(now)
        .bind(run_id)
        .bind(worker_id)
        .execute(&self.pool)
        .await
        .map_err(db_error)?;
        Ok(res.rows_affected() > 0)
    }

    async fn is_dbt_run_cancel_requested(&self, run_id: &str) -> Result<bool, ApiError> {
        let flag: Option<i64> =
            sqlx::query_scalar("SELECT cancel_requested FROM dbt_runs WHERE id = ?")
                .bind(run_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(db_error)?;
        Ok(flag.unwrap_or(0) != 0)
    }

    async fn request_cancel_dbt_run(
        &self,
        run_id: &str,
        now: &str,
    ) -> Result<DbtRunRecord, ApiError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;

        let row = sqlx::query(
            "SELECT * FROM dbt_runs WHERE id = ? AND project_id IN
                 (SELECT id FROM dbt_projects WHERE deleted_at IS NULL)",
        )
        .bind(run_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_error)?;
        let Some(row) = row else {
            return Err(ApiError::new(404, ErrorCode::NotFound, "dbt run not found"));
        };
        let existing = dbt_run_from_row(&row)?;

        match existing.status {
            DbtRunStatus::Queued => {
                sqlx::query(
                    "UPDATE dbt_runs
                     SET status = 'cancelled', cancel_requested = 1, finished_at = ?
                     WHERE id = ? AND status = 'queued'",
                )
                .bind(now)
                .bind(run_id)
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
            }
            DbtRunStatus::Running => {
                sqlx::query(
                    "UPDATE dbt_runs
                     SET cancel_requested = 1
                     WHERE id = ? AND status = 'running'",
                )
                .bind(run_id)
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
            }
            DbtRunStatus::Success | DbtRunStatus::Failed | DbtRunStatus::Cancelled => {
                return Err(ApiError::new(
                    409,
                    ErrorCode::Conflict,
                    format!(
                        "dbt run '{}' is already in terminal status '{}'",
                        run_id,
                        existing.status.as_str()
                    ),
                ));
            }
        }

        let updated_row = sqlx::query("SELECT * FROM dbt_runs WHERE id = ?")
            .bind(run_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db_error)?;
        let updated = dbt_run_from_row(&updated_row)?;
        tx.commit().await.map_err(db_error)?;
        Ok(updated)
    }

    async fn complete_dbt_run(&self, completion: &DbtRunCompletion) -> Result<(), ApiError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;

        let (models_succeeded, models_failed, tests_passed, tests_failed) =
            tally_run_node_results(&completion.node_results);

        // Fence against stale/reaped workers (Critical #3) and ensure
        // cancel_requested + non-zero exit records Cancelled rather than Failed
        // (Important #7, preserving SERVER_SHUTDOWN as Failed per EC-6).
        let existing_status: Option<(String, i64)> =
            sqlx::query_as("SELECT status, cancel_requested FROM dbt_runs WHERE id = ?")
                .bind(&completion.run_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db_error)?;
        let Some((existing_st, cancel_req)) = existing_status else {
            return Err(ApiError::new(
                404,
                ErrorCode::NotFound,
                format!("dbt run '{}' not found", completion.run_id),
            ));
        };
        if existing_st != "running" {
            return Err(ApiError::new(
                409,
                ErrorCode::Conflict,
                format!(
                    "dbt run '{}' is no longer running (status='{existing_st}')",
                    completion.run_id
                ),
            ));
        }
        let final_status =
            if cancel_req != 0 && completion.error_summary.as_deref() != Some("SERVER_SHUTDOWN") {
                DbtRunStatus::Cancelled
            } else {
                completion.status
            };

        sqlx::query(
            "UPDATE dbt_runs
             SET status = ?, models_succeeded = ?, models_failed = ?,
                 tests_passed = ?, tests_failed = ?, log_tail = ?,
                 error_summary = ?, finished_at = ?
             WHERE id = ?",
        )
        .bind(final_status.as_str())
        .bind(models_succeeded)
        .bind(models_failed)
        .bind(tests_passed)
        .bind(tests_failed)
        .bind(&completion.log_tail)
        .bind(&completion.error_summary)
        .bind(&completion.finished_at)
        .bind(&completion.run_id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        sqlx::query("DELETE FROM dbt_run_node_results WHERE run_id = ?")
            .bind(&completion.run_id)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;

        for res in &completion.node_results {
            sqlx::query(
                "INSERT INTO dbt_run_node_results (
                    run_id, unique_id, resource_type, status,
                    execution_time_ms, rows_affected, failures, message
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&completion.run_id)
            .bind(&res.unique_id)
            .bind(&res.resource_type)
            .bind(&res.status)
            .bind(res.execution_time_ms)
            .bind(res.rows_affected)
            .bind(res.failures)
            .bind(&res.message)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        }

        if let Some(snapshot) = &completion.manifest_snapshot {
            sqlx::query("DELETE FROM dbt_nodes WHERE project_id = ?")
                .bind(&completion.project_id)
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;

            for node in &snapshot.nodes {
                let tags_json = serde_json::to_string(&node.tags).map_err(|e| {
                    ApiError::new(
                        500,
                        ErrorCode::InternalError,
                        format!("failed to serialize dbt node tags: {e}"),
                    )
                })?;
                let depends_json = serde_json::to_string(&node.depends_on).map_err(|e| {
                    ApiError::new(
                        500,
                        ErrorCode::InternalError,
                        format!("failed to serialize dbt node depends_on: {e}"),
                    )
                })?;
                sqlx::query(
                    "INSERT INTO dbt_nodes (
                        project_id, unique_id, resource_type, package_name, name,
                        database_name, schema_name, relation_name, materialization,
                        description, tags_json, contract_enforced, raw_sql, compiled_sql,
                        depends_on_json, updated_at
                    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(&completion.project_id)
                .bind(&node.unique_id)
                .bind(node.resource_type.as_str())
                .bind(&node.package_name)
                .bind(&node.name)
                .bind(&node.database_name)
                .bind(&node.schema_name)
                .bind(&node.relation_name)
                .bind(&node.materialization)
                .bind(&node.description)
                .bind(&tags_json)
                .bind(i64::from(node.contract_enforced))
                .bind(&node.raw_sql)
                .bind(&node.compiled_sql)
                .bind(&depends_json)
                .bind(&node.updated_at)
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
            }

            for col in &snapshot.columns {
                let accepted_json = col
                    .accepted_values
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()
                    .map_err(|e| {
                        ApiError::new(
                            500,
                            ErrorCode::InternalError,
                            format!("failed to serialize accepted_values: {e}"),
                        )
                    })?;
                sqlx::query(
                    "INSERT INTO dbt_node_columns (
                        project_id, unique_id, column_name, ordinal, data_type,
                        description, not_null, is_unique, accepted_values_json
                    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(&completion.project_id)
                .bind(&col.unique_id)
                .bind(&col.column_name)
                .bind(col.ordinal)
                .bind(&col.data_type)
                .bind(&col.description)
                .bind(i64::from(col.not_null))
                .bind(i64::from(col.is_unique))
                .bind(&accepted_json)
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
            }

            sqlx::query(
                "UPDATE dbt_projects
                 SET last_manifest_hash = ?, last_manifest_at = ?, updated_at = ?
                 WHERE id = ? AND deleted_at IS NULL",
            )
            .bind(&snapshot.manifest_hash)
            .bind(&snapshot.updated_at)
            .bind(&snapshot.updated_at)
            .bind(&completion.project_id)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        }

        tx.commit().await.map_err(db_error)?;
        Ok(())
    }

    async fn reap_stale_dbt_runs(
        &self,
        stale_before: &str,
        now: &str,
    ) -> Result<Vec<String>, ApiError> {
        // Parse RFC 3339 timestamps with unixepoch(..., 'subsec') instead of raw
        // TEXT comparison so mixed fractional-second formats (`.500Z` vs `Z`)
        // never falsely reap a healthy run (Important #6).
        sqlx::query_scalar::<_, String>(
            "UPDATE dbt_runs
             SET status = 'failed', error_summary = 'WORKER_LOST', finished_at = ?
             WHERE status = 'running'
               AND (
                   heartbeat_at IS NULL
                   OR unixepoch(heartbeat_at, 'subsec') < unixepoch(?, 'subsec')
               )
             RETURNING id",
        )
        .bind(now)
        .bind(stale_before)
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)
    }
}

fn contract_check_run_from_row(
    row: &sqlx::sqlite::SqliteRow,
) -> Result<ContractCheckRunRecord, ApiError> {
    let target_type_str: String = row.try_get("target_type").map_err(db_error)?;
    let passed: i64 = row.try_get("passed").map_err(db_error)?;
    let violations_json: String = row.try_get("violations_json").map_err(db_error)?;
    let violations: Vec<ContractViolationRecord> =
        serde_json::from_str(&violations_json).map_err(|e| {
            ApiError::new(
                500,
                ErrorCode::InternalError,
                format!("corrupt contract_check_runs.violations_json: {e}"),
            )
        })?;
    Ok(ContractCheckRunRecord {
        id: row.try_get("id").map_err(db_error)?,
        target_type: target_type_str.parse::<ContractTargetType>()?,
        target_id: row.try_get("target_id").map_err(db_error)?,
        commit_id: row.try_get("commit_id").map_err(db_error)?,
        dbt_run_id: row.try_get("dbt_run_id").map_err(db_error)?,
        passed: passed != 0,
        row_count_checked: row.try_get("row_count_checked").map_err(db_error)?,
        violations,
        elapsed_ms: row.try_get("elapsed_ms").map_err(db_error)?,
        checked_by: row.try_get("checked_by").map_err(db_error)?,
        checked_at: row.try_get("checked_at").map_err(db_error)?,
    })
}

#[async_trait]
impl ContractRepo for SqliteStore {
    async fn insert_contract_check_run(
        &self,
        run: &ContractCheckRunRecord,
    ) -> Result<(), ApiError> {
        let violations_json = serde_json::to_string(&run.violations).map_err(|e| {
            ApiError::new(
                500,
                ErrorCode::InternalError,
                format!("failed to serialize contract violations: {e}"),
            )
        })?;
        sqlx::query(
            "INSERT INTO contract_check_runs (
                id, target_type, target_id, commit_id, dbt_run_id,
                passed, row_count_checked, violations_json, elapsed_ms,
                checked_by, checked_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&run.id)
        .bind(run.target_type.as_str())
        .bind(&run.target_id)
        .bind(&run.commit_id)
        .bind(&run.dbt_run_id)
        .bind(i64::from(run.passed))
        .bind(run.row_count_checked)
        .bind(&violations_json)
        .bind(run.elapsed_ms)
        .bind(&run.checked_by)
        .bind(&run.checked_at)
        .execute(&self.pool)
        .await
        .map_err(db_error)?;
        Ok(())
    }

    async fn list_contract_check_runs(
        &self,
        target_type: ContractTargetType,
        target_id: &str,
        limit: i64,
    ) -> Result<Vec<ContractCheckRunRecord>, ApiError> {
        let rows = sqlx::query(
            "SELECT * FROM contract_check_runs
             WHERE target_type = ? AND target_id = ?
             ORDER BY checked_at DESC, id DESC
             LIMIT ?",
        )
        .bind(target_type.as_str())
        .bind(target_id)
        .bind(limit.max(1))
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;
        rows.iter().map(contract_check_run_from_row).collect()
    }

    async fn latest_contract_checks(&self) -> Result<Vec<ContractCheckRunRecord>, ApiError> {
        let rows = sqlx::query(
            "SELECT c.* FROM contract_check_runs c
             WHERE NOT EXISTS (
                 SELECT 1 FROM contract_check_runs n
                 WHERE n.target_type = c.target_type AND n.target_id = c.target_id
                   AND (n.checked_at, n.id) > (c.checked_at, c.id))",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;
        rows.iter().map(contract_check_run_from_row).collect()
    }
}
