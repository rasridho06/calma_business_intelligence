//! SQLite (WAL) implementation of the repository traits.

use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use calma_core::{ApiError, ErrorCode};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, Sqlite, SqlitePool};

use crate::models::{
    AuditEvent, ConnectorRecord, DiscoveredColumn, DiscoveredTable, PublishedDashboardSummary,
    Session, User, UserRole,
};
use crate::traits::{AuditRepo, ConnectorRepo, DashboardReadRepo, SessionRepo, UserRepo};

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
            "SELECT id, name, published_commit_id, updated_at
             FROM dashboards
             WHERE published_commit_id IS NOT NULL
             ORDER BY updated_at DESC, id DESC",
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
