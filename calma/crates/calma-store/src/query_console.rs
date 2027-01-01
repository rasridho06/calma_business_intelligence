//! Query history and saved queries (`Spec 04 QC-2`, `FR-13`–`FR-19`, `OD-2`–`OD-5`).

use async_trait::async_trait;
use calma_core::{ApiError, ErrorCode};
use serde_json::json;
use sqlx::{QueryBuilder, Sqlite};

use crate::history;
use crate::models::{QueryHistoryEntry, QueryHistoryFilter, SavedQuery, SavedQueryUpdate};
use crate::sqlite::{db_error, SqliteStore};
use crate::traits::QueryConsoleRepo;

/// Maximum history entries kept per user (`OD-2`).
pub const MAX_HISTORY_PER_USER: i64 = 1_000;

async fn prune_user_overflow(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    user_id: &str,
) -> Result<(), ApiError> {
    sqlx::query(
        "DELETE FROM query_history
         WHERE user_id = ?1
           AND id NOT IN (
               SELECT id FROM query_history
               WHERE user_id = ?1
               ORDER BY started_at DESC, id DESC
               LIMIT ?2
           )",
    )
    .bind(user_id)
    .bind(MAX_HISTORY_PER_USER)
    .execute(&mut **tx)
    .await
    .map_err(db_error)?;
    Ok(())
}

fn saved_query_db_error(err: sqlx::Error) -> ApiError {
    match &err {
        sqlx::Error::Database(db) if db.is_unique_violation() => ApiError::new(
            409,
            ErrorCode::Conflict,
            "a saved query with this name already exists",
        ),
        _ => db_error(err),
    }
}

fn ensure_owner_or_admin(owner_id: &str, actor_id: &str, is_admin: bool) -> Result<(), ApiError> {
    if is_admin || owner_id == actor_id {
        Ok(())
    } else {
        Err(ApiError::new(
            403,
            ErrorCode::Forbidden,
            "only the owner or an admin may modify this saved query",
        ))
    }
}

/// Audit metadata for a saved query — deliberately omits SQL text (`FR-19`, `NFR-6`).
fn audit_details(name: &str, connector_id: Option<&str>, version: i64) -> serde_json::Value {
    json!({
        "name": name,
        "connectorId": connector_id,
        "version": version,
    })
}

#[async_trait]
impl QueryConsoleRepo for SqliteStore {
    async fn record_query_history(&self, entry: &QueryHistoryEntry) -> Result<(), ApiError> {
        let mut tx = self.begin_write().await?;
        sqlx::query(
            "INSERT INTO query_history
                 (id, user_id, connector_id, sql, status, error_code, elapsed_ms, row_count, truncated, started_at)
             VALUES (
                 ?1,
                 ?2,
                 CASE
                     WHEN ?3 IS NOT NULL AND EXISTS(
                         SELECT 1 FROM connectors WHERE id = ?3 AND deleted_at IS NULL
                     ) THEN ?3
                     ELSE NULL
                 END,
                 ?4, ?5, ?6, ?7, ?8, ?9, ?10
             )",
        )
        .bind(&entry.id)
        .bind(&entry.user_id)
        .bind(&entry.connector_id)
        .bind(&entry.sql)
        .bind(&entry.status)
        .bind(&entry.error_code)
        .bind(entry.elapsed_ms)
        .bind(entry.row_count)
        .bind(entry.truncated)
        .bind(&entry.started_at)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        // Retention (`OD-2`): drop rows older than 90 days and keep newest 1,000 for this user.
        sqlx::query(
            "DELETE FROM query_history
             WHERE started_at < strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-90 days')",
        )
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        prune_user_overflow(&mut tx, &entry.user_id).await?;

        tx.commit().await.map_err(db_error)?;
        Ok(())
    }

    async fn list_query_history(
        &self,
        filter: &QueryHistoryFilter,
    ) -> Result<(Vec<QueryHistoryEntry>, Option<String>), ApiError> {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "SELECT id, user_id, connector_id, sql, status, error_code,
                    elapsed_ms, row_count, truncated, started_at
             FROM query_history
             WHERE started_at >= strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-90 days')",
        );
        if let Some(user_id) = &filter.user_id {
            qb.push(" AND user_id = ").push_bind(user_id.clone());
        }
        if let Some(connector_id) = &filter.connector_id {
            qb.push(" AND connector_id = ")
                .push_bind(connector_id.clone());
        }
        if let Some(status) = &filter.status {
            qb.push(" AND status = ").push_bind(status.clone());
        }
        if let Some((started_at, id)) = &filter.cursor {
            qb.push(" AND (started_at < ")
                .push_bind(started_at.clone())
                .push(" OR (started_at = ")
                .push_bind(started_at.clone())
                .push(" AND id < ")
                .push_bind(id.clone())
                .push("))");
        }
        let fetch_limit = filter.limit.saturating_add(1);
        qb.push(" ORDER BY started_at DESC, id DESC LIMIT ")
            .push_bind(fetch_limit);

        let mut rows: Vec<QueryHistoryEntry> = qb
            .build_query_as()
            .fetch_all(self.pool())
            .await
            .map_err(db_error)?;

        let next_cursor = if rows.len() as i64 > filter.limit {
            rows.truncate(filter.limit as usize);
            rows.last()
                .map(|last| format!("{}|{}", last.started_at, last.id))
        } else {
            None
        };
        Ok((rows, next_cursor))
    }

    async fn prune_query_history(&self, now: &str) -> Result<(), ApiError> {
        let has_old: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                 SELECT 1 FROM query_history
                 WHERE started_at < strftime('%Y-%m-%dT%H:%M:%fZ', ?1, '-90 days')
             )",
        )
        .bind(now)
        .fetch_one(self.pool())
        .await
        .map_err(db_error)?;
        let users: Vec<String> = sqlx::query_scalar(
            "SELECT user_id FROM query_history GROUP BY user_id HAVING COUNT(*) > ?1",
        )
        .bind(MAX_HISTORY_PER_USER)
        .fetch_all(self.pool())
        .await
        .map_err(db_error)?;
        if !has_old && users.is_empty() {
            return Ok(());
        }

        let mut tx = self.begin_write().await?;
        if has_old {
            sqlx::query(
                "DELETE FROM query_history
                 WHERE started_at < strftime('%Y-%m-%dT%H:%M:%fZ', ?1, '-90 days')",
            )
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        }
        for user_id in users {
            prune_user_overflow(&mut tx, &user_id).await?;
        }
        tx.commit().await.map_err(db_error)?;
        Ok(())
    }

    async fn list_saved_queries(&self) -> Result<Vec<SavedQuery>, ApiError> {
        sqlx::query_as(
            "SELECT id, name, description, connector_id, sql, owner_id, version, created_at, updated_at
             FROM saved_queries
             ORDER BY updated_at DESC, name ASC",
        )
        .fetch_all(self.pool())
        .await
        .map_err(db_error)
    }

    async fn create_saved_query(&self, query: &SavedQuery) -> Result<(), ApiError> {
        let mut tx = self.begin_write().await?;
        if let Some(connector_id) = query.connector_id.as_deref() {
            history::ensure_connector_live(&mut tx, connector_id).await?;
        }
        sqlx::query(
            "INSERT INTO saved_queries
                 (id, name, description, connector_id, sql, owner_id, version, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )
        .bind(&query.id)
        .bind(&query.name)
        .bind(&query.description)
        .bind(&query.connector_id)
        .bind(&query.sql)
        .bind(&query.owner_id)
        .bind(query.version)
        .bind(&query.created_at)
        .bind(&query.updated_at)
        .execute(&mut *tx)
        .await
        .map_err(saved_query_db_error)?;

        history::record(
            &mut tx,
            &query.owner_id,
            "saved_query.create",
            "saved_query",
            &query.id,
            audit_details(&query.name, query.connector_id.as_deref(), query.version),
        )
        .await?;

        tx.commit().await.map_err(db_error)?;
        Ok(())
    }

    async fn update_saved_query(
        &self,
        id: &str,
        update: &SavedQueryUpdate,
        actor_id: &str,
        is_admin: bool,
    ) -> Result<SavedQuery, ApiError> {
        let mut tx = self.begin_write().await?;
        let current: SavedQuery = sqlx::query_as(
            "SELECT id, name, description, connector_id, sql, owner_id, version, created_at, updated_at
             FROM saved_queries
             WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_error)?
        .ok_or_else(|| ApiError::new(404, ErrorCode::NotFound, "saved query not found"))?;

        ensure_owner_or_admin(&current.owner_id, actor_id, is_admin)?;

        if current.version != update.version {
            return Err(ApiError::new(
                409,
                ErrorCode::Conflict,
                "saved query was modified by someone else; reload and try again",
            ));
        }
        if let Some(connector_id) = update.connector_id.as_deref() {
            history::ensure_connector_live(&mut tx, connector_id).await?;
        }

        let new_version = current.version + 1;
        let result = sqlx::query(
            "UPDATE saved_queries
             SET name = ?1, description = ?2, connector_id = ?3, sql = ?4,
                 version = ?5, updated_at = ?6
             WHERE id = ?7 AND version = ?8",
        )
        .bind(&update.name)
        .bind(&update.description)
        .bind(&update.connector_id)
        .bind(&update.sql)
        .bind(new_version)
        .bind(&update.updated_at)
        .bind(id)
        .bind(update.version)
        .execute(&mut *tx)
        .await
        .map_err(saved_query_db_error)?;

        if result.rows_affected() == 0 {
            return Err(ApiError::new(
                409,
                ErrorCode::Conflict,
                "saved query was modified by someone else; reload and try again",
            ));
        }

        history::record(
            &mut tx,
            actor_id,
            "saved_query.update",
            "saved_query",
            id,
            audit_details(&update.name, update.connector_id.as_deref(), new_version),
        )
        .await?;

        tx.commit().await.map_err(db_error)?;
        Ok(SavedQuery {
            id: current.id,
            name: update.name.clone(),
            description: update.description.clone(),
            connector_id: update.connector_id.clone(),
            sql: update.sql.clone(),
            owner_id: current.owner_id,
            version: new_version,
            created_at: current.created_at,
            updated_at: update.updated_at.clone(),
        })
    }

    async fn delete_saved_query(
        &self,
        id: &str,
        actor_id: &str,
        is_admin: bool,
    ) -> Result<(), ApiError> {
        let mut tx = self.begin_write().await?;
        let current: SavedQuery = sqlx::query_as(
            "SELECT id, name, description, connector_id, sql, owner_id, version, created_at, updated_at
             FROM saved_queries
             WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_error)?
        .ok_or_else(|| ApiError::new(404, ErrorCode::NotFound, "saved query not found"))?;

        ensure_owner_or_admin(&current.owner_id, actor_id, is_admin)?;

        sqlx::query("DELETE FROM saved_queries WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;

        history::record(
            &mut tx,
            actor_id,
            "saved_query.delete",
            "saved_query",
            id,
            audit_details(
                &current.name,
                current.connector_id.as_deref(),
                current.version,
            ),
        )
        .await?;

        tx.commit().await.map_err(db_error)?;
        Ok(())
    }
}
