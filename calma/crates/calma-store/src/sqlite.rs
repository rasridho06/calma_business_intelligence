//! SQLite (WAL) implementation of the repository traits.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use calma_core::{ApiError, ErrorCode};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, Sqlite, SqlitePool};

use crate::models::{
    compute_tree_content_hash, AssetBlobRecord, AssetChangeHistoryRow, AssetChangeSummary,
    AssetKind, AuditEvent, ChangeAction, ConnectorRecord, CursorType, DiscoveredColumn,
    DiscoveredTable, MaterializedAssetRow, NewWorkspaceCommit, PublishedDashboardSummary,
    SchemaPolicy, Session, SyncMode, SyncPipeline, SyncRun, SyncRunCompletion, SyncRunStatus,
    TreeEntry, User, UserRole, WorkspaceCommitRecord,
};
use crate::traits::{
    AuditRepo, ConnectorRepo, DashboardReadRepo, SessionRepo, SyncRepo, UserRepo, WorkspaceRepo,
};

/// Busy timeout applied to every connection (`FR-2`, `EC-8`).
const BUSY_TIMEOUT: Duration = Duration::from_millis(5000);

/// Maximum number of pooled connections.
const MAX_CONNECTIONS: u32 = 5;

/// Maps a `sqlx` error onto the Calma error envelope.
fn db_error(err: sqlx::Error) -> ApiError {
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
        .execute(&self.pool)
        .await
        .map_err(db_error)?;

        Ok(())
    }

    async fn get_connector(&self, id: &str) -> Result<Option<ConnectorRecord>, ApiError> {
        let row = sqlx::query(
            "SELECT id, name, type, host, port, database_name, schema_name, username,
                    password_ciphertext, password_nonce, key_id, tls, status, last_error,
                    last_tested_at, created_by, created_at, updated_at
             FROM connectors WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db_error)?;

        row.map(|row| connector_from_row(&row).map_err(db_error))
            .transpose()
    }

    async fn list_connectors(&self) -> Result<Vec<ConnectorRecord>, ApiError> {
        let rows = sqlx::query(
            "SELECT id, name, type, host, port, database_name, schema_name, username,
                    password_ciphertext, password_nonce, key_id, tls, status, last_error,
                    last_tested_at, created_by, created_at, updated_at
             FROM connectors ORDER BY created_at, id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)?;

        rows.iter()
            .map(|row| connector_from_row(row).map_err(db_error))
            .collect()
    }

    async fn update_connector(&self, connector: &ConnectorRecord) -> Result<(), ApiError> {
        let result = sqlx::query(
            "UPDATE connectors
             SET name = ?, type = ?, host = ?, port = ?, database_name = ?, schema_name = ?,
                 username = ?, password_ciphertext = ?, password_nonce = ?, key_id = ?, tls = ?,
                 status = ?, last_error = ?, last_tested_at = ?, updated_at = ?
             WHERE id = ?",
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
        .bind(&connector.status)
        .bind(&connector.last_error)
        .bind(&connector.last_tested_at)
        .bind(&connector.updated_at)
        .bind(&connector.id)
        .execute(&self.pool)
        .await
        .map_err(db_error)?;

        if result.rows_affected() == 0 {
            return Err(ApiError::new(
                404,
                ErrorCode::NotFound,
                format!("connector not found: {}", connector.id),
            ));
        }

        Ok(())
    }

    async fn delete_connector(&self, id: &str) -> Result<bool, ApiError> {
        let result = sqlx::query("DELETE FROM connectors WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(db_error)?;

        Ok(result.rows_affected() > 0)
    }

    async fn replace_discovered_tables(
        &self,
        connector_id: &str,
        tables: &[DiscoveredTable],
    ) -> Result<(), ApiError> {
        let mut transaction = self.pool.begin().await.map_err(db_error)?;

        sqlx::query("DELETE FROM data_source_tables WHERE connector_id = ?")
            .bind(connector_id)
            .execute(&mut *transaction)
            .await
            .map_err(db_error)?;

        for table in tables {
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
            .execute(&mut *transaction)
            .await
            .map_err(db_error)?;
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
        table_id: &str,
        is_queryable: bool,
    ) -> Result<bool, ApiError> {
        let result = sqlx::query("UPDATE data_source_tables SET is_queryable = ? WHERE id = ?")
            .bind(is_queryable)
            .bind(table_id)
            .execute(&self.pool)
            .await
            .map_err(db_error)?;

        Ok(result.rows_affected() > 0)
    }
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

#[async_trait]
impl SyncRepo for SqliteStore {
    async fn create_sync_pipeline(&self, pipeline: &SyncPipeline) -> Result<(), ApiError> {
        let primary_key_json = encode_string_list(&pipeline.primary_key, "primary_key")?;
        let exclude_columns_json =
            encode_string_list(&pipeline.exclude_columns, "exclude_columns")?;

        sqlx::query(
            "INSERT INTO sync_pipelines (
                 id, name, source_connector_id, source_schema, source_table,
                 target_connector_id, target_database, target_table, primary_key_json, mode,
                 cursor_column, cursor_type, last_cursor_value, schema_policy,
                 target_schema_snapshot_json, batch_size, cursor_lookback_seconds,
                 cursor_safety_lag_seconds, exclude_columns_json, created_by, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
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
        .execute(&self.pool)
        .await
        .map_err(db_error)?;

        Ok(())
    }

    async fn get_sync_pipeline(&self, id: &str) -> Result<Option<SyncPipeline>, ApiError> {
        let row = sqlx::query(
            "SELECT id, name, source_connector_id, source_schema, source_table,
                    target_connector_id, target_database, target_table, primary_key_json, mode,
                    cursor_column, cursor_type, last_cursor_value, schema_policy,
                    target_schema_snapshot_json, batch_size, cursor_lookback_seconds,
                    cursor_safety_lag_seconds, exclude_columns_json, created_by, created_at,
                    updated_at
             FROM sync_pipelines WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db_error)?;

        row.map(|row| sync_pipeline_from_row(&row).map_err(db_error))
            .transpose()
    }

    async fn list_sync_pipelines(&self) -> Result<Vec<SyncPipeline>, ApiError> {
        let rows = sqlx::query(
            "SELECT id, name, source_connector_id, source_schema, source_table,
                    target_connector_id, target_database, target_table, primary_key_json, mode,
                    cursor_column, cursor_type, last_cursor_value, schema_policy,
                    target_schema_snapshot_json, batch_size, cursor_lookback_seconds,
                    cursor_safety_lag_seconds, exclude_columns_json, created_by, created_at,
                    updated_at
             FROM sync_pipelines ORDER BY created_at, id",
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
             WHERE source_connector_id = ? OR target_connector_id = ?
             ORDER BY created_at, id",
        )
        .bind(connector_id)
        .bind(connector_id)
        .fetch_all(&self.pool)
        .await
        .map_err(db_error)
    }

    async fn update_sync_pipeline(&self, pipeline: &SyncPipeline) -> Result<bool, ApiError> {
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

        let result = sqlx::query(
            "UPDATE sync_pipelines
             SET name = ?, source_connector_id = ?, source_schema = ?, source_table = ?,
                 target_connector_id = ?, target_database = ?, target_table = ?,
                 primary_key_json = ?, mode = ?, cursor_column = ?, cursor_type = ?,
                 last_cursor_value = ?, schema_policy = ?, target_schema_snapshot_json = ?,
                 batch_size = ?, cursor_lookback_seconds = ?, cursor_safety_lag_seconds = ?,
                 exclude_columns_json = ?, updated_at = ?
             WHERE id = ?",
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
        .bind(&pipeline.updated_at)
        .bind(&pipeline.id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        tx.commit().await.map_err(db_error)?;
        Ok(result.rows_affected() > 0)
    }

    async fn delete_sync_pipeline(&self, id: &str) -> Result<bool, ApiError> {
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

        let result = sqlx::query("DELETE FROM sync_pipelines WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;

        tx.commit().await.map_err(db_error)?;
        Ok(result.rows_affected() > 0)
    }

    async fn enqueue_sync_run(
        &self,
        pipeline_id: &str,
        triggered_by: &str,
        now: &str,
    ) -> Result<SyncRun, ApiError> {
        // Acquire the write lock up front so concurrent enqueues serialize on
        // busy_timeout rather than aborting during a deferred read->write upgrade.
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;

        let cursor_row = sqlx::query("SELECT last_cursor_value FROM sync_pipelines WHERE id = ?")
            .bind(pipeline_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_error)?;
        let Some(cursor_row) = cursor_row else {
            return Err(ApiError::new(
                404,
                ErrorCode::NotFound,
                format!("sync pipeline not found: {pipeline_id}"),
            ));
        };
        let cursor_before: Option<String> =
            cursor_row.try_get("last_cursor_value").map_err(db_error)?;

        let next_seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(run_seq), 0) + 1 FROM sync_runs WHERE pipeline_id = ?",
        )
        .bind(pipeline_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db_error)?;

        let run_id = uuid::Uuid::new_v4().to_string();
        let row = sqlx::query(
            "INSERT INTO sync_runs (
                 id, pipeline_id, run_seq, status, rows_read, rows_written, bytes_written,
                 rows_skipped_null_cursor, worker_id, heartbeat_at, cursor_before, cursor_after,
                 error_summary, triggered_by, started_at, finished_at, created_at)
             VALUES (?, ?, ?, 'queued', 0, 0, 0, 0, NULL, NULL, ?, NULL, NULL, ?, NULL, NULL, ?)
             RETURNING id, pipeline_id, run_seq, status, rows_read, rows_written,
                       bytes_written, rows_skipped_null_cursor, worker_id, heartbeat_at,
                       cursor_before, cursor_after, error_summary, triggered_by, started_at,
                       finished_at, created_at",
        )
        .bind(&run_id)
        .bind(pipeline_id)
        .bind(next_seq)
        .bind(cursor_before)
        .bind(triggered_by)
        .bind(now)
        .fetch_one(&mut *tx)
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

        let run = sync_run_from_row(&row).map_err(db_error)?;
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
                 finished_at = ?
             WHERE id = ?",
        )
        .bind(completion.status.as_str())
        .bind(completion.rows_read)
        .bind(completion.rows_written)
        .bind(completion.bytes_written)
        .bind(completion.rows_skipped_null_cursor)
        .bind(&completion.cursor_after)
        .bind(&completion.error_summary)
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
                 WHERE id = ?",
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
